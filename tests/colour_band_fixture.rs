//! Lane r58-band: the live band's attributes go through the colour ladder, and this
//! file is what fails if someone bypasses it again.
//!
//! ## Why this file is structural, and where the bytes are
//!
//! `Cargo.toml` declares a `[[bin]]` with no `[lib]`, so an integration test cannot
//! `use codeness::tty::…` to drive a band — the same structural fact
//! `tests/collapse_wiring_fixture.rs:6` records for its own subject. So the split:
//!
//! ```text
//!   the band EMITS plain bytes at level 0 and SGR above it   (rust/tty.rs in-module:
//!                                                            `a_monochrome_terminal_…`,
//!                                                            `the_band_paints_plain_…`,
//!                                                            `the_colour_gate_changes_…`,
//!                                                            which paint through
//!                                                            `repaint_at`/`commit_rows_at`
//!                                                            into a `Vec<u8>` and
//!                                                            compare bytes)
//!   the production paint path is the one that asks           (this file)
//! ```
//!
//! The second half is what only a `tests/` file can do. Every in-module byte test
//! above calls the `_at` seam with an explicit level, so all of them stay green if the
//! wrapper that production actually runs stops passing `colour::level()` — precisely
//! the "wiring credited but never used" failure wave 56 produced, and the reason
//! `colour.rs`'s own `wiring_tests` needed a `draw` vs `draw_at` comparison. The
//! assertions here fail when the call site goes away, and say which one in the message.
//!
//! ## What is NOT proven here, stated plainly
//!
//! This fixture checks only that the production painters pass the detected level to
//! their shared writer. The exact SGR bytes are covered by the in-module tests;
//! `tui_pty_acceptance` drives the assembled binary through Windows ConPTY.

use std::path::PathBuf;

/// Read ONE function's text out of `rust/tty.rs`: from `anchor` through its
/// balanced-brace body, with whole-line comments dropped.
///
/// Same shape `tests/collapse_wiring_fixture.rs:57` uses, for the same two reasons:
/// a region as loose as "everything after the anchor" is satisfied by the very helper
/// a mutation deletes (the anchor name still appears at its own `fn` definition), and
/// the doc comment above the colour gate NAMES every function it describes, so
/// comments must go or a deleted call is answered for by prose about it.
fn production_region(src: &str, anchor: &str) -> String {
    let from = src.find(anchor).unwrap_or_else(|| {
        panic!(
            "`{anchor}` is gone from rust/tty.rs — if the band's colour call site was \
             renamed or moved, this fixture's anchor is stale and the wiring needs \
             re-establishing, not this string updating"
        )
    });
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

fn tty_source() -> String {
    let path = tty_path();
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn tty_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("rust")
        .join("tty.rs")
}

#[test]
fn both_band_paint_sites_ask_the_ladder_instead_of_emitting_attributes() {
    // The defect r56 reported (ROSTER item 1) was exactly two `queue!(out,
    // SetAttribute(*attribute))` loops that consulted nothing. So the anchor is each
    // painter, and the assertion is that the attribute list it loops over is
    // level-derived. `self.kind.attributes()` — the raw, level-blind form — must not
    // come back at either site, because that is the bypass itself.
    let src = tty_source();
    for (painter, anchor) in [
        ("repaint_at", "fn repaint_at<W: Write>"),
        (
            "commit_activity_lines",
            "fn commit_activity_lines<W: Write>",
        ),
    ] {
        let region = production_region(&src, anchor);
        assert!(
            region.contains("attributes_at(level)"),
            "WIRING DELETED: `LiveBand::{painter}` no longer derives its attributes \
             from the level, so `{anchor}` is back to emitting crossterm SGR whatever \
             the colour ladder says. That is r56-lanes/ROSTER.md item 1, on the site \
             that was never in colour.rs's region."
        );
        assert!(
            !region.contains("kind.attributes()"),
            "REGRESSION: `LiveBand::{painter}` reads the level-blind \
             `BandKind::attributes()` again, which is the bypass — the gated form is \
             `attributes_at(level)`."
        );
    }
    // `commit_rows_at` may delegate to the helper above, but the delegation must
    // keep passing the level. Without this an empty `commit_rows_at` body would
    // satisfy the two painter regions while dropping the commit path's gate.
    assert!(
        production_region(&src, "fn commit_rows_at<W: Write>")
            .contains("commit_activity_lines(out, &extra, level)"),
        "`commit_rows_at` no longer routes through `commit_activity_lines` with the \
         detected level"
    );
}

#[test]
fn the_production_band_wrappers_hand_the_painters_the_ladder_s_level() {
    // The half the byte tests cannot see: they pass a level explicitly, so a wrapper
    // that hard-coded one stays green through all of them. `colour::level()` is the
    // single seam, cached per process, and these two wrappers are the only thing the
    // live turn calls.
    let src = tty_source();
    for (wrapper, seam, anchor) in [
        (
            "repaint",
            "repaint_at",
            // The one-line form, because `fn repaint<W: Write>` alone matches the
            // approval dialog's multi-line `repaint` first — and that one DOES name
            // `colour::level()`, so a loose anchor would pass this test on a function
            // that has nothing to do with the band.
            "fn repaint<W: Write>(&mut self, out: &mut W) -> io::Result<()>",
        ),
        ("commit_rows", "commit_rows_at", "fn commit_rows<W: Write>("),
    ] {
        let region = production_region(&src, anchor);
        assert!(
            region.contains("colour::level()"),
            "WIRING DELETED: `LiveBand::{wrapper}` no longer asks `colour::level()`, so \
             the live band paints through `{seam}` at some level nobody decided — the \
             ladder becomes decoration again and the in-module byte tests keep passing \
             while it does."
        );
        assert!(
            region.contains(seam),
            "`LiveBand::{wrapper}` no longer delegates to `{seam}`: the level is passed \
             to something nothing tests."
        );
        // A constant in the wrapper is the mutation this exists to catch, and it is
        // the one `colour.rs:draw_uses_the_ladders_own_level_not_the_deepest_palette`
        // caught for the viewport.
        assert!(
            !region.contains("LEVEL_TRUECOLOR") && !region.contains("LEVEL_NONE"),
            "REGRESSION: `LiveBand::{wrapper}` hard-codes a colour level instead of \
             reading the ladder."
        );
    }
}

#[test]
fn the_gate_delegates_the_threshold_to_the_ladder_rather_than_restating_it() {
    // The brief's constraint, and the reason this is a gate and not a second policy:
    // `attributes_at` must ask `colour::encode` (the encoder both wired sites reach
    // through `ui::lines_at` / `InlineRenderer::draw_at`) instead of writing its own
    // `level > 0`. A local copy of the threshold is what drifts — `encode`'s gate is
    // `level_allows_colour`, and `colour.rs` is read-only to this lane, so the only
    // way the two can agree is for the band to ask.
    let src = tty_source();
    let region = production_region(&src, "fn attributes_at(self, level: i8)");
    assert!(
        region.contains("colour::encode"),
        "WIRING WEAKENED: `BandKind::attributes_at` no longer asks the ladder's own \
         encoder for the threshold, so it is carrying a private copy of the rule — \
         which is the second-policy failure the brief rules out."
    );
    assert!(
        !region.contains("level > 0") && !region.contains("level <= 0"),
        "REGRESSION: `attributes_at` compares the level itself. `colour.rs` is the one \
         place that decides whether a terminal gets SGR."
    );
    // And the level-blind form it gates must still exist and stay reachable from it,
    // so the mutation that deletes the gate is visible rather than silently renaming
    // its way past this file.
    let gated = production_region(&src, "fn attributes(self) -> &'static [Attribute]");
    assert!(
        gated.contains("Attribute::Dim") && gated.contains("Attribute::Italic"),
        "`BandKind::attributes` lost the `Dim`/`Italic` pair the Reasoning rows are \
         meant to carry — levels 1-3 are no longer pinned to the shape legacy has."
    );
    assert!(
        region.contains("self.attributes()"),
        "`attributes_at` no longer returns the ungated attributes above the threshold, \
         so the gate changed behaviour at levels 1-3 instead of only at level 0."
    );
}

#[test]
fn the_colour_gate_reaches_the_terminal_only_through_the_band_painters() {
    let src = tty_source();
    let emitter = "queue!(out, SetAttribute(*attribute))";
    let writer = production_region(&src, "fn write_band_line<W: Write>");
    assert!(writer.contains(emitter));
    assert!(writer.contains("write_styled_line(row, level, out)"));
    assert_eq!(src.matches(emitter).count(), 1, "ungated attribute writer");
    assert_eq!(
        src.matches("write_band_line(").count(),
        3,
        "unexpected band writer caller (two styled rows + the extra/transcript row)"
    );
    for anchor in [
        "fn repaint_at<W: Write>",
        "fn commit_activity_lines<W: Write>",
    ] {
        let region = production_region(&src, anchor);
        assert!(
            region.contains("self.kind.attributes_at(level)"),
            "{anchor}"
        );
        assert!(
            region.contains("write_band_line(row, level, attributes, out)"),
            "{anchor}"
        );
    }
}
