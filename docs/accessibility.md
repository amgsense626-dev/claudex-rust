# Accessibility in the CodeNess TUI

This file describes what the terminal UI actually ships today. It used to
document a set of modules (`keyboard_navigation.rs`, `screen_reader.rs`,
`responsive_layout.rs`, `ui_accessibility.rs`, `accessibility.rs`,
`themes/accessible_palettes.rs`) with usage examples. None of those files was
ever declared with `mod`, so they were never compiled and nothing called them;
they have been deleted rather than left as documentation for code that could
not run. If you are looking for that design, this is its honest summary.

## What exists

**Keyboard-first operation.** Every surface is reachable from the keyboard:
the prompt, the transcript view (`Ctrl+O`), the help pane (`?`), the model
picker (`/model`), session resume (`/resume`), rewind (`/rewind`), and every
modal listed by `/help`. Modals take the keyboard while open and hand it back on
`Esc`. Bindings come from `rust/tty/keybindings.rs` and can be rebound
(`/keybindings`).

**Not colour alone.** Status and state use a leading symbol as well as colour:
tool rows use their own glyphs, diff rows use `+`/`-`, the effort chip uses
`● ◐ ○ ◉`, and permission modes carry a word (`plan`, `accept edits`, …). A
monochrome terminal still distinguishes state.

**Colour depth negotiation.** `rust/tty/colour.rs` detects the terminal's
colour level (truecolor / 256 / 16 / none) and encodes every style for that
level, so a basic terminal gets legible output rather than unreadable escape
codes.

**Narrow terminals.** `rust/tty/ui/design.rs` classifies the viewport as
`Compact` (≤ 47 columns), `Standard` and `Wide` (≥ 100), and drops chrome rather
than wrapping it. The effort chip degrades to `● high` and then to `●` before it
is dropped, so the active thinking strength stays visible on a narrow status
row. Dialogs shrink their inset before they lose content.

**Themes.** `/theme` selects a palette from `rust/tty/theme.rs`; the theme
picker previews the focused palette on a syntax-highlighted demo patch and shows
the syntax-highlighting toggle. Themes are colour palettes, not contrast
ceilings — if a palette is hard to read on your terminal, that is a bug in the
palette, not a missing feature.

**Localized text.** Embedded translations fall back to English key-by-key, and
an optional `CODENESS_LOCALES_DIR` can supply validated `<locale>.json` packs.
Packs are size/nesting bounded, NFC-normalized, and stripped of terminal control
and explicit bidi-override characters before rendering. Translation helpers
offer width-aware truncation so a long or wide localized label cannot overflow
its pane.

**Focused contrast checks.** Theme tests verify that selection surfaces remain
distinct from the page and that text painted on a selection has a WCAG-AA
fallback. The theme picker also keeps text markers (`❯` for focus, `✔` for the
committed setting) so state is not carried by colour alone.

## What does not exist

- Native screen-reader integration (NVDA/JAWS). The TUI writes to a terminal;
  it does not expose an accessibility tree.
- Text scaling / zoom. The terminal font size is the scaling control.
- Colour-blind simulation modes and WCAG contrast validation at runtime.
- A full automated accessibility audit; only the focused checks named above
  run in the test suite.

Do not re-add a document that claims otherwise without a compiled module and a
test behind each claim.
