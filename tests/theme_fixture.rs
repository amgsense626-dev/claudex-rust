//! Lane r63-themewire: the palette table merged at `e4fd558` gets its first caller, and
//! this file is what fails if that caller is removed again.
//!
//! # Why this file is structural, and where the bytes are
//!
//! `Cargo.toml` declares a `[[bin]]` with no `[lib]`, so an integration test cannot
//! `use claudex::tty::…` — the same structural fact `tests/colour_band_fixture.rs:6` and
//! `tests/collapse_wiring_fixture.rs:6` record for their own subjects. So the split is the
//! one those files use:
//!
//! ```text
//!   what a theme changes about the bytes   (rust/tty.rs in-module: the six-palette walk,
//!                                          the level-independence pin, each role's colour)
//!   that production asks the theme at all  (this file)
//! ```
//!
//! The in-module tests could all stay green while the wiring is deleted, because each of
//! them builds a `Theme` and asks it a question. Nothing in that set fails if no renderer
//! ever calls a `Theme`. That is precisely the wave-62 shape — 1,220 lines of palette plus
//! corpus, oracle-pinned to the byte, with **zero callers** — so the anchor here is the
//! call site, never the table.
//!
//! # The failure this guards
//!
//! A symbol that exists is not an arm that is reachable. Every assertion below reads the
//! source of the function that DECIDES a style and requires it to resolve a role through
//! `theme.rs`, so replacing a lookup with the literal it displaced is a red here and not a
//! silent regression. Two of the anchors had to be made specific because `rust/tty.rs`
//! contains a second `pub fn open` (`HistoryStore::open`, line 727) — a loose anchor would
//! have read the wrong function and passed for the wrong reason, which is the shape of
//! every false-green this repo has recorded.

use std::path::PathBuf;

fn manifest_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    let path = manifest_root().join(rel);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .replace("\r\n", "\n")
}

/// The same text with every whitespace run removed.
///
/// A structural check that greps the source for `theme.style("suggestion")` reports a
/// false red the moment the source reads
/// ```text
///     theme
///         .style("suggestion")
/// ```
/// which is how `rust/tty.rs` writes several of those calls. A fixture that breaks on
/// formatting is one people learn to distrust, so every needle that can legally span a
/// line is compared through here. Absence checks go through here too, for the mirror
/// reason: a banned literal split across two lines would otherwise pass.
fn squashed(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Read ONE function's text out of a source file: from `anchor` through its balanced-brace
/// body, with whole-line comments dropped.
///
/// Same shape `tests/colour_band_fixture.rs:52` uses, for the same two reasons: a region as
/// loose as "everything after the anchor" is satisfied by the very helper a mutation deletes,
/// and the doc comments above these functions NAME the roles they resolve — so comments must
/// come out, or a deleted lookup is answered for by prose about it.
///
/// Panics when `anchor` is not unique, because a second function of the same name would
/// otherwise let this file read the wrong body and report green about the wrong code.
fn production_region(src: &str, anchor: &str) -> String {
    let hits: Vec<usize> = src.match_indices(anchor).map(|(at, _)| at).collect();
    assert_eq!(
        hits.len(),
        1,
        "anchor `{anchor}` matched {} times — this fixture would read an arbitrary one. \
         Make the anchor specific (it is usually a full signature), do not widen the region.",
        hits.len()
    );
    let from = hits[0];
    let open = src[from..]
        .find('{')
        .unwrap_or_else(|| panic!("`{anchor}` has no body to read"));
    let mut depth = 0usize;
    let mut end = from + open;
    for (offset, character) in src[from + open..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = from + open + offset + 1;
                    break;
                }
            }
            _ => {}
        }
    }
    src[from..end]
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every role→token pair the theme axis was wired into, as `(what, anchor, required)`,
/// where `required` is a string the deciding function must contain to be considered wired.
///
/// Counts and anchors were MEASURED in this lane (`.lane-verify.py`), not remembered.
const WIRED_SITES: &[(&str, &str, &str)] = &[
    (
        "legacy `dimColor` == the palette's `inactive`",
        "    fn dim_style(state: &InteractiveState) -> Style {",
        "state.theme.style(\"inactive\")",
    ),
    (
        "the transcript gutter / user role",
        "    fn style(self, theme: &crate::tty::theme::Theme) -> ratatui::style::Style {",
        "theme.style(\"inactive\")",
    ),
    (
        "the user row's `suggestion`",
        "    fn style(self, theme: &crate::tty::theme::Theme) -> ratatui::style::Style {",
        "theme.style(\"suggestion\")",
    ),
    (
        "the errored tool bullet",
        "    fn marker_style(&self, theme: &crate::tty::theme::Theme) -> ratatui::style::Style {",
        "theme.style(\"error\")",
    ),
    (
        "the errored tool body",
        "    fn body_style(&self, theme: &crate::tty::theme::Theme) -> ratatui::style::Style {",
        "theme.style(\"error\")",
    ),
    (
        "the plan-mode segment",
        "    fn permission_mode_segment(state: &InteractiveState) -> Option<Line<'static>> {",
        "\"planMode\"",
    ),
    (
        "the accept-edits segment",
        "    fn permission_mode_segment(state: &InteractiveState) -> Option<Line<'static>> {",
        "\"autoAccept\"",
    ),
    (
        "bash-mode input",
        "    pub fn render(state: &InteractiveState, width: u16, now: Instant) -> Rendered {",
        ".style(\"bashBorder\")",
    ),
    (
        "the approval dialog headline",
        "pub(super) fn headline_style(theme: &crate::tty::theme::Theme) -> Style {",
        "theme.style(\"permission\")",
    ),
    (
        "the dialog's focused choice",
        "pub(super) fn choice_style(theme: &crate::tty::theme::Theme, focused: bool) -> Style {",
        "theme.style(\"suggestion\")",
    ),
    (
        "the dialog resolves the palette once per render and threads it",
        "fn lines(&self, width: u16, bindings: &[keybindings::Binding]) -> Vec<Line<'static>> {",
        "let theme = crate::tty::theme::current();",
    ),
];

#[test]
fn every_wired_paint_site_resolves_a_role_through_the_theme() {
    let src = read("rust/tty.rs");
    for (what, anchor, required) in WIRED_SITES {
        let region = production_region(&src, anchor);
        assert!(
            squashed(&region).contains(&squashed(required)),
            "{what}: `{anchor}` no longer contains `{required}`. A paint site that carries a \
             literal instead of a role lookup is the wave-62 shape returning — a palette table \
             with zero callers."
        );
    }
}

#[test]
fn the_dim_cluster_resolves_through_the_helper_rather_than_a_literal_grey() {
    // The legacy anchor: `src/ink.ts:37` re-exports every `<Text>` in the app as
    // `ThemedText`, and `ThemedText.tsx:104` resolves `dimColor` to
    // `theme.inactive as Color` — a colour, never SGR 2 (`:26-29`: "compatible with bold
    // (unlike ANSI dim)"). So every dim row legacy paints follows the theme, and ten rows
    // in this port did not. Pinning `dim_style` alone would not catch a painter that went
    // back to its own literal, so the assertion is on the PAINTERS.
    let src = read("rust/tty.rs");
    for (painter, expected_uses) in [
        (
            // 7 -> 8 with wave 65's ctrl+T hint row. The count is a CLAIM, so the
            // new use is justified rather than absorbed:
            // `src/components/PromptInput/PromptInputFooterLeftSide.tsx:510`
            // wraps the toggle hint in `<Text dimColor key="toggle-tasks">`,
            // i.e. legacy paints it with the same dim colour as the esc and
            // kill-agents hints beside it — and this fixture's whole point is
            // that a dim row must follow the theme instead of a literal grey.
            // The other assertions in this test (no `Color::DarkGray` literal)
            // are what keep it from degrading into a counter.
            "    fn status_line(state: &InteractiveState) -> Line<'static> {",
            8usize,
        ),
        (
            "    pub fn help_menu_lines(state: &InteractiveState, rows_above: usize) -> Vec<Line<'static>> {",
            1,
        ),
        (
            "    fn render_transcript(state: &InteractiveState, width: u16) -> Rendered {",
            2,
        ),
    ] {
        let region = production_region(&src, painter);
        let uses = region.matches("dim_style(state)").count();
        assert_eq!(
            uses, expected_uses,
            "{painter} routes {uses} dim rows through `dim_style`, expected {expected_uses}"
        );
        assert!(
            !region.contains("Style::default().fg(Color::DarkGray)"),
            "{painter} paints a `Color::DarkGray` literal again: a dim row that ignores the \
             theme is a per-palette divergence, which is what this lane removed"
        );
    }
    // The ghost row is the eleventh: it keeps legacy's ITALIC and takes the palette.
    let render = production_region(
        &src,
        "    pub fn render(state: &InteractiveState, width: u16, now: Instant) -> Rendered {",
    );
    assert!(
        render.contains("dim_style(state).add_modifier(Modifier::ITALIC)"),
        "the prompt-suggestion ghost row no longer pairs `inactive` with ITALIC"
    );
}

#[test]
fn the_state_carries_the_palette_and_the_production_constructor_resolves_it() {
    // "Resolved once, at renderer construction" is the entire contract behind `/theme`'s
    // message. Both halves have to hold: a field on the state (so `ui::render`, a pure
    // function of state, can see it) and a read in the PRODUCTION constructor (so it is the
    // persisted setting and not a fixture default).
    let src = read("rust/tty.rs");
    assert!(
        src.contains("pub theme: crate::tty::theme::Theme,"),
        "InteractiveState no longer carries a `theme` field, so the renderer cannot reach the \
         palette without re-reading config per frame"
    );
    // `size: (u16, u16)` is what separates this from `HistoryStore::open` two functions
    // above it — without it the anchor matches the wrong body and this test proves nothing.
    let open = production_region(
        &src,
        "    pub fn open(project: impl Into<String>, session_id: Option<String>, size: (u16, u16)) -> Self {",
    );
    assert!(
        open.contains("state.theme = crate::tty::theme::current()"),
        "`InteractiveState::open` no longer resolves the persisted theme; a `/theme` value \
         would be written and never read — the exact defect this lane was sent to fix"
    );
    // And the hermetic constructor must NOT read the disk, or every fixture in the suite
    // becomes dependent on whoever last ran `/theme` on this machine.
    let hermetic = production_region(
        &src,
        "    pub fn with_history(history: HistoryStore, size: (u16, u16)) -> Self {",
    );
    assert!(
        hermetic.contains("theme::Theme::from_name(crate::tty::theme::DEFAULT_THEME)"),
        "`with_history` no longer pins an explicit palette, so fixture pixels can depend on \
         `$COLORFGBG` or on a developer's `~/.claudex`"
    );
}

#[test]
fn the_setter_message_claims_only_what_the_read_path_does() {
    // The named failure this pins: a prose message that goes false while its test stays
    // green (an r57 lesson, restated in this wave's brief). The sentence must promise the
    // next session and MUST NOT promise this one — `theme::current()` is a `OnceLock`, so
    // claiming a live repaint would be the mirror image of the old lie.
    let src = read("rust/commands.rs");
    let from = src
        .find("pub fn theme_text(")
        .expect("`theme_text` is gone from commands.rs");
    let body = src[from..src[from..]
        .find("\n}\n")
        .expect("unterminated `theme_text`")
        + from
        + 3]
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for claim in [
        "the theme is resolved once when a session's renderer is built",
        "so it takes effect on the next session",
    ] {
        assert!(
            body.contains(claim),
            "the /theme setter message no longer says {claim:?} while this fixture asserts \
             the read path does exactly that — change both or neither"
        );
    }
    for lie in [
        "does not re-read the theme yet",
        "takes effect immediately",
        "this session",
    ] {
        assert!(
            !body.contains(lie),
            "the /theme setter message is back to claiming {lie:?}: the TUI DOES read the \
             theme (once, per session) and does NOT repaint the running one"
        );
    }
}

#[test]
fn the_theme_axis_is_not_wired_into_the_support_level_encoder() {
    // The other half of the brief's warning, and the reason this file reads `colour.rs` at
    // all. That module answers "what bytes does this colour print as"; `named_code` is the
    // ENCODER's own colour→SGR table. If it ever becomes a theme lookup the two axes merge
    // and a light-terminal user gets a dark palette with nothing to debug.
    //
    // Direction matters: `theme.rs` may call the encoder (that is how a theme's colour
    // reaches a terminal), but the encoder must never call `theme`.
    let colour = read("rust/tty/colour.rs");
    let code: String = colour
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for forbidden in ["theme::", "tty::theme", "theme_corpus"] {
        assert!(
            !code.contains(forbidden),
            "`colour.rs` now names `{forbidden}` — the support-LEVEL axis has become a theme \
             lookup, which is the axis collapse this project has been fooled by twice"
        );
    }
    let theme_src = read("rust/tty/theme.rs");
    assert!(
        theme_src.contains("colour::encode"),
        "`theme.rs` no longer routes through the encoder, so theme colours may be bypassing \
         the ladder — which would make them immune to a monochrome terminal"
    );
}

#[test]
fn no_wired_site_kept_a_colour_the_theme_was_supposed_to_answer() {
    // `Color::Red` for the `error` role and `Color::Magenta` for `autoAccept` matched NO
    // palette at all — `dark.error` is `rgb(255,107,128)`, `dark-ansi.error` is
    // `ansi:redBright`, `dark.autoAccept` is `rgb(175,135,255)` — so those two literals are
    // the highest-value pins here. `unwrap_or` fallbacks are exempt by construction: the
    // regions below carry them on purpose, which is why this asserts on the role-carrying
    // forms and not on colour names generally.
    let src = read("rust/tty.rs");
    for (anchor, banned) in [
        (
            "    fn marker_style(&self, theme: &crate::tty::theme::Theme) -> ratatui::style::Style {",
            ".fg(ratatui::style::Color::Red)",
        ),
        (
            "    fn body_style(&self, theme: &crate::tty::theme::Theme) -> ratatui::style::Style {",
            ".fg(ratatui::style::Color::Red)",
        ),
        (
            "    fn permission_mode_segment(state: &InteractiveState) -> Option<Line<'static>> {",
            "Color::Magenta",
        ),
        (
            "    fn permission_mode_segment(state: &InteractiveState) -> Option<Line<'static>> {",
            "Mode::AcceptEdits => Color::",
        ),
    ] {
        // Same whitespace-insensitivity as the presence checks above, for the mirror
        // reason: a banned literal split across two lines must not slip through.
        let region = squashed(&production_region(&src, anchor));
        assert!(
            !region.contains(&squashed(banned)),
            "`{anchor}` paints {banned} again — legacy's key resolves per palette, and that \
             literal was the divergence this lane removed"
        );
    }
}
