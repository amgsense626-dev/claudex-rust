//! Lane r58-collapse2: `rust/collapse_read_search.rs` is wired into the shipped
//! renderer, and this file is what fails if someone unwires it.
//!
//! ## Why the assertions here are structural, and where the behaviour lives
//!
//! `Cargo.toml` declares a `[[bin]]` with no `[lib]`, so an integration test in
//! `tests/` cannot `use codeness::collapse_read_search::…` to drive the renderer
//! — the same structural fact `tests/memory_file_wiring_fixture.rs:6` records
//! for its own subject. Two consequences, each tested where it is testable:
//!
//! ```text
//!   the renderer PRODUCES a one-row badge for a run of reads   (rust/tty.rs,
//!                                                            in-module: the four
//!                                                            `*_collapse_*` /
//!                                                            `a_run_*` tests, which
//!                                                            call the real
//!                                                            `note_collapse_entry_with`
//!                                                            and compare bytes)
//!   the renderer is the one on the production path              (this file)
//! ```
//!
//! The second half is what a `tests/` file can uniquely do and an in-module test
//! cannot: an in-module test calls the collapse helpers directly, so it stays
//! green even if the call site that reaches them is deleted. Wave 56 produced a
//! lane credited with "wiring" that had none, and the discriminator was exactly
//! which test fails — a pure-function test passing while no production code calls
//! the function. So every assertion below fails ONLY when the wiring goes away,
//! and says so in its message.
//!
//! ## What is NOT proven here, stated plainly
//!
//! No test in this file runs the TUI. The band is armed only when
//! `interactive_terminal_available()` holds — a terminal on BOTH stdin and
//! stdout (`rust/tty.rs`, `interactive_terminal_available_with`) — and `cargo
//! test` gives a spawned child pipes, so a process-level test cannot reach the
//! collapse path at all. There is no PTY crate in `Cargo.toml`'s dev-dependencies
//! either. What that means: the byte-level equivalence of a real interactive run
//! is UNVERIFIED end-to-end here; it is verified one layer down, against
//! legacy-captured goldens, by `collapse_read_search`'s own corpus tests.

use std::path::{Path, PathBuf};

/// Read ONE function's text out of `rust/tty.rs`: from `anchor` through its
/// balanced-brace body, with whole-line comments dropped.
///
/// Two independent reasons this is the shape:
///
/// * Braces, not "to the next `#[cfg(test)]`". The whole-file alternative is
///   satisfied by the very helper a mutation deletes — `note_collapse_entry`
///   still appears at its own `fn` definition further down the file, so a
///   region as loose as "everything after the anchor" stays green after the call
///   site is removed and this file's mutation property is a lie. A single
///   function body contains only what that function runs.
/// * Comments dropped, and the test module excluded by the brace slice. The doc
///   comment above the collapse code names every function it describes, and the
///   in-module tests call the same helpers; either would answer for real code.
fn production_region(src: &str, anchor: &str) -> String {
    let from = src.find(anchor).unwrap_or_else(|| {
        panic!(
            "`{anchor}` is gone from rust/tty.rs — if the collapse call site was \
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
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("rust")
        .join("tty.rs");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn rust_tree() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("rust")
}

/// Every `.rs` file under `rust/`, recursing into subdirectories.
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).expect("rust/ must be readable") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    out
}

#[test]
fn collapse_read_search_has_a_caller_outside_its_own_file() {
    // r55 measured ZERO external callers; the only `CollapseEnv` implementation
    // sat at `collapse_read_search.rs:1445` inside `#[cfg(test)]`. A 1,747-line
    // port with no production caller is dead code that reads like a feature,
    // which is the failure this whole lane exists to close.
    let tree = rust_tree();
    let own_file = tree.join("collapse_read_search.rs");
    let mut callers = Vec::new();
    for path in rust_sources(&tree) {
        if path == own_file {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        for (number, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            // `mod collapse_read_search;` is the declaration, not a call site.
            if trimmed.starts_with("mod collapse_read_search") || trimmed.starts_with("//") {
                continue;
            }
            if trimmed.contains("collapse_read_search::") || trimmed == "collapse_read_search," {
                callers.push(format!("{}:{}", path.display(), number + 1));
            }
        }
    }
    assert!(
        !callers.is_empty(),
        "WIRING DELETED: rust/collapse_read_search.rs has zero callers outside \
         itself again. The renderer used to route every tool entry through \
         `collapse_read_search::collapse_read_search_groups` from \
         `tty::commit_tool_entry_to_band`; restore that call site rather than \
         re-adding a test-only fake. (An `impl CollapseEnv` inside this module's \
         `#[cfg(test)]` does not count and never did.)"
    );
    // The caller has to be the RENDERER, not some doc reference in another port.
    let tty = tree.join("tty.rs");
    let tty_prefix = tty.display().to_string();
    assert!(
        callers.iter().any(|site| site.starts_with(&tty_prefix)),
        "WIRING MOVED OUT OF THE RENDERER: collapse_read_search is called from {} \
         but not from rust/tty.rs. Legacy calls it in the message-list renderer \
         (`Messages.tsx:25`, called at `:520`), so a consumer anywhere else is a \
         second, non-parity path — see the brief's note on parallel loaders.",
        callers[0]
    );
}

#[test]
fn the_band_entry_point_for_tool_entries_routes_through_the_collapse_layer() {
    // Not the same assertion as above: a `collapse_read_search::` reference can
    // survive in `tty.rs` (a type on a field, an import) while the call site that
    // DECIDES what to print is gone. So check the one production function the
    // host feeds tool entries to.
    let src = tty_source();
    let region = production_region(&src, "fn commit_tool_entry_to_band");
    assert!(
        region.contains("note_collapse_entry("),
        "WIRING DELETED: `commit_tool_entry_to_band` no longer folds entries into \
         the collapsed run. That function is what `record_transcript` calls for \
         every `ToolUse`/`ToolResult`, so with the call gone the main view prints \
         one row per read/search call again — the behaviour gap this lane closed."
    );
    assert!(
        region.contains("commit_collapse_rows"),
        "WIRING HALF-DELETED: the run is being accumulated but never committed, so \
         collapsed rows are held and no badge is printed. A held run that nothing \
         flushes is a dropped row."
    );
}

#[test]
fn every_collapse_decision_the_layer_can_return_is_acted_on() {
    // The handoff's defect 2 was exactly this shape: `CollapseStep::FlushAndPass`
    // existed and was returned, but the production match had no arm for it — and
    // because the enum is private to `tty.rs`, the compile error was the only
    // thing that made the dropped row visible. A silently-swallowing `_ =>` arm
    // would reintroduce the bug with a green build, so assert the arms by name.
    let src = tty_source();
    let region = production_region(&src, "fn commit_tool_entry_to_band");
    for step in ["Hold", "Flush", "FlushAndPass", "Pass"] {
        let arm = format!("CollapseStep::{step}");
        assert!(
            region.contains(&arm),
            "WIRING REGRESSED: the production handler no longer has an arm for \
             `{arm}`. Either that decision is dropped (a lost row in scrollback) or \
             a wildcard swallowed it; both are the defect this lane was handed to fix."
        );
    }
    assert!(
        !region.contains("_ =>") || region.contains("CollapseStep::FlushAndPass"),
        "WIRING REGRESSED: a wildcard arm in `commit_tool_entry_to_band` can hide a \
         missing `CollapseStep` handler."
    );
}

#[test]
fn a_turn_that_ends_with_an_open_run_still_prints_its_badge() {
    // The other edge of the same bug class: `note_collapse_entry` holds a run
    // whose last output is still a group, because the next call may join it. If
    // the turn ends first, the release path is the only thing that can print the
    // badge, so it must commit rather than drop the band.
    let src = tty_source();
    let region = production_region(&src, "fn release_stream_band_to_with");
    assert!(
        region.contains("collapse_pending"),
        "WIRING DELETED: `release_stream_band` no longer checks for a pending \
         collapsed run, so a turn ending on a held group loses the badge row and \
         every tool call it summarised."
    );
    assert!(
        region.contains("commit_collapse_rows_with"),
        "WIRING HALF-DELETED: the pending run is detected but not committed."
    );
}

#[test]
fn the_collapse_env_used_by_the_renderer_is_a_production_type_not_a_test_fake() {
    // The premise r55 measured: `CollapseEnv` existed, and its ONLY implementation
    // was `OracleEnv` at `collapse_read_search.rs:1445`, inside the `#[cfg(test)]`
    // module opened at `:1323`. A trait whose only impl is a fake is not a seam,
    // it is an unused abstraction.
    let tree = rust_tree();
    let module = std::fs::read_to_string(tree.join("collapse_read_search.rs")).expect("module");
    let (impl_line, _) = module
        .lines()
        .enumerate()
        .find(|(_, line)| line.starts_with("impl CollapseEnv for"))
        .expect("no `impl CollapseEnv for …` at line start: the port's seam is gone");
    // Is that impl inside a `#[cfg(test)]` module? A line-start attribute and a
    // brace walk, because the module's own header comment MENTIONS
    // `#[cfg(test)]` (it names the fake this lane replaced) — a plain substring
    // search finds that comment and reports the production impl as test-only.
    let mut open_test_mod: Option<usize> = None;
    let mut depth = 0i32;
    for (number, line) in module.lines().enumerate() {
        if number == impl_line {
            break;
        }
        if line.starts_with("#[cfg(test)]") {
            open_test_mod = Some(number);
            depth = 0;
        }
        if let Some(start) = open_test_mod {
            depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
            if depth <= 0 && number > start {
                open_test_mod = None;
            }
        }
    }
    assert!(
        open_test_mod.is_none(),
        "`impl CollapseEnv for …` at line {} sits inside a `#[cfg(test)]` block \
         opened at line {} — the last production implementor was removed, so the \
         renderer's env is gone and the collapse layer is test-only again (the r55 \
         premise this lane was briefed to close).",
        impl_line + 1,
        open_test_mod.map_or(0, |n| n + 1)
    );
    // And the renderer must construct that production type.
    let tty = std::fs::read_to_string(tree.join("tty.rs")).expect("tty.rs");
    let region = production_region(&tty, "fn collapse_frame_env");
    assert!(
        region.contains("FrameCollapseEnv"),
        "WIRING DELETED: the renderer no longer builds `FrameCollapseEnv`, so \
         `collapse_read_search_groups` has no production env to classify with."
    );
    // The fullscreen gate must be read ONCE and shared by the env and the call.
    // `FrameCollapseEnv::default()` hard-codes `Fullscreen(false)`; combining the
    // default env with a separately-read live gate makes Bash classification and
    // grouping disagree inside one frame.
    assert!(
        region.contains("fullscreen") && region.contains("collapse_fullscreen_enabled()"),
        "REGRESSION: `collapse_frame_env` no longer carries the live fullscreen gate \
         into the env, so `FrameCollapseEnv::classify` falls back to `default()`'s \
         hard-coded `Fullscreen(false)` while the call still passes a live gate — \
         one frame, two answers for a Bash call (`collapseReadSearch.ts:222`)."
    );
}

#[test]
fn the_wiring_does_not_leak_onto_the_non_tty_paths() {
    // The band is armed only inside a live turn, so a `-p` run, piped stdout and
    // the line frontend must write zero collapse bytes. This is the invariant
    // that keeps 4,000-odd existing stdout-parity tests meaningful: if the
    // collapse path ever ran outside the band, `-p` output would change shape.
    let src = tty_source();
    let region = production_region(&src, "fn commit_tool_entry_to_band");
    assert!(
        region.contains("band_slot()"),
        "`commit_tool_entry_to_band` no longer gates on the armed-band slot, so a \
         collapse decision could be made on a path that has no band — which means \
         `-p` and piped runs would start printing badge rows."
    );
    assert!(
        region.contains("Ok(false)"),
        "the unarmed case must return without writing; that early return is the \
         whole non-TTY guarantee"
    );
}
