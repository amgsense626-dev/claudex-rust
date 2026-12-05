//! The colour-support decision: does this terminal get SGR at all, and how deep a
//! palette.
//!
//! This ports the ladder legacy ACTUALLY ran on, which is NOT the `NO_COLOR`
//! standard. That distinction is load-bearing and was settled by running the vendored
//! detector, not by reading a comment:
//!
//! * `src/ink/colorize.ts` colour cells through chalk 5.6.2, whose `imports` map
//!   resolves `#supports-color` to the copy vendored at
//!   `node_modules/chalk/source/vendor/supports-color/index.js`. That file reads
//!   `FORCE_COLOR`, four argv colour flags, `isTTY`, `TERM`, the win32 OS build, CI
//!   vendor vars, `TEAMCITY_VERSION`, `COLORTERM` and `TERM_PROGRAM` — and greps of
//!   the whole chalk package show `NO_COLOR` zero times.
//! * `src/ink/colorize.ts:13` claims the opposite about NO_COLOR ("those yield level
//!   0"). Measured false: with `NO_COLOR=1` the detector still returns 2 on a
//!   `TERM=xterm-256color` TTY and `colorize()` still emits
//!   `\u{1b}[38;5;174m`. So honouring NO_COLOR would be a Rust-side enhancement
//!   legacy does not have, and `src/` is the specification. Not implemented; recorded
//!   as a candidate in `.loop/r55c-lanes/COLOUR-FINDINGS.md`.
//!
//! Every expectation in the test module below comes from a measurement, not from my
//! reading of the JavaScript. Three files, all re-runnable:
//!
//! * `tests/golden/colour_ladder_oracle.txt` — this lane's rows, one FRESH `node` process per
//!   case, against the real vendored detector plus `colorize.ts`'s boost/clamp.
//! * `tests/golden/colour_bytes_oracle.txt` — what chalk/`ansi-styles` actually emit for each
//!   colour kind at each level (the palette/downgrade claims in [`encode`]).
//! * the salvage's `.loop/r55c-lanes/probe/oracle.tsv` in the r55c-color tree — 93 rows
//!   from the dead lane, which I re-derived independently rather than trusted; it
//!   agreed on every overlapping row and caught one expectation the salvage tests got
//!   wrong (`FORCE_COLOR=-1`, see `negative_force_color_...` below).
//!
//! Two probe hazards were found on the way and are worth repeating for whoever edits
//! this next:
//!
//! * the detector's win32 branch RETURNS before the CI/TERM/COLORTERM branches, so on
//!   this box (build 26100) every env below it is masked. POSIX-path expectations
//!   therefore need `process.platform` overridden to be measured at all.
//! * `hasFlag` sniffs `globalThis.Deno ? Deno.args : process.argv`, and bun defines a
//!   `Deno` global. argv-flag cases measured under bun silently read the wrong argv;
//!   they have to run under node.
//!
//! ## Test-count reconciliation
//!
//! 389 tests existed under `tty::` on base `deced44` (counted from
//! `.lane/preflight.log`, the `cargo test --bin codeness -- --list` captured BEFORE my
//! first edit). This file adds 32 (`level_for`/`encode` rows in `mod tests`, plus the
//! reachability rows in `mod wiring_tests`). `cargo test --bin codeness -- tty::` now
//! reports 421, and 389 + 32 = 421 exactly — so no pre-existing tty test was removed,
//! renamed out of the filter, or weakened. The process-level `tests/colour_support_-
//! Fixture.rs` adds 4 more in its own target.
//!
//! ## Where the level is applied
//!
//! `InlineRenderer` passes the terminal level to `ink::style_codes` when it builds the
//! viewport's cell styles. Ink and the line-oriented `ui::ansi_at` encoder use the same
//! RGB downgrade and named-colour tables here. At level zero both suppress colour and
//! still paint the cells' text. `colour::encode` additionally keeps the two visibility
//! attributes (underline/reverse) so selection, find hits and focused dialog rows stay
//! discernible on a monochrome terminal; see [`MONOCHROME_VISIBILITY`]. `ink::style_codes`
//! has its own early level-0 return and does not yet carry that overlay.
//!
//! This is NOT the whole story about colour in the binary, and an earlier draft of this
//! comment claimed it was. An earlier measurement found two bypasses: `StreamingBand::
//! repaint`/`commit_rows` queued crossterm `SetAttribute(Dim|Italic)` directly to stdout
//! around `ui::ansi`. Those sites are NOW GATED: r58-band (merged `3efb353`) routes them
//! through `BandKind::attributes_at(level)` via `colour::encode`, so level 0 emits plain
//! bytes there too — the sites had moved from `tty.rs:8105/:8169` to `:8191/:8281` by
//! then, which is why citing line numbers for mutable code rots (see the age-sweep
//! handoff). `tty.rs:6532/6542/6544` also emit a literal `\u{1b}[0m` unconditionally,
//! but at level 0 no `style` is ever `Some`, so `current` stays `None` and those
//! branches do not fire. One raw-escape writer remains outside this ladder by design:
//! `commands.rs`'s OSC-52 clipboard `print!` — the ladder says nothing about OSC-52, so
//! it is not a colour gap, but it is why "the ladder covers all colour bytes" is false.

use std::collections::BTreeMap;

use ratatui::style::{Color, Modifier, Style};

/// chalk's `supports-color` stdout level.
pub(crate) const LEVEL_NONE: i8 = 0;
/// Basic 16-colour support. chalk's `levelMapping` calls this `ansi`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) const LEVEL_BASIC: i8 = 1;
/// 256 colours.
pub(crate) const LEVEL_256: i8 = 2;
/// 24-bit truecolor. chalk's `levelMapping` calls this `ansi16m`.
pub(crate) const LEVEL_TRUECOLOR: i8 = 3;

/// The env the ladder reads, in the shape `process.env` has: a present-but-empty
/// variable is `Some("")` and an unset one is `None`, and the two behave differently.
/// A map so the live wrapper and a test supply the identical shape, and so
/// `.contains()` models `'X' in env` rather than a value check.
pub(crate) type Env = BTreeMap<String, String>;

/// The detector's env keys, as a const so the live reader and the tests agree.
const ENV_KEYS: &[&str] = &[
    "TERM",
    "COLORTERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "FORCE_COLOR",
    "TF_BUILD",
    "AGENT_NAME",
    "CI",
    "CI_NAME",
    "GITHUB_ACTIONS",
    "GITEA_ACTIONS",
    "CIRCLECI",
    "TRAVIS",
    "APPVEYOR",
    "GITLAB_CI",
    "BUILDKITE",
    "DRONE",
    "TEAMCITY_VERSION",
    "TMUX",
    "CLAUDE_CODE_TMUX_TRUECOLOR",
];

/// The colour level for this process, computed once.
///
/// Cached because that is what legacy did and says it did: chalk's detector computes
/// at module scope, and `src/ink/colorize.ts:58` records "Computed once at module
/// load — terminal/tmux environment doesn't change mid-session." `OnceLock` is this
/// tree's existing precedent for a load-once env sample (`tty.rs`, `spinner_frames`).
///
/// Body extracted as [`level_from_live_inputs`] so a test can assert this function is
/// the ladder over the live inputs rather than a constant. Without that, replacing the
/// body with `return LEVEL_TRUECOLOR` keeps every renderer test green, because they
/// compare against `level()` itself.
pub(crate) fn level() -> i8 {
    static LEVEL: std::sync::OnceLock<i8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(level_from_live_inputs)
}

/// One application of the pure ladder to the process's own env, argv and stdout.
fn level_from_live_inputs() -> i8 {
    level_for(
        &sample_env(),
        &live_argv(),
        io_stdout_is_terminal(),
        platform(),
        &os_release(),
    )
}

/// The detector's view of `process.env`: only its keys, and only those present.
fn sample_env() -> Env {
    let mut env = Env::new();
    for key in ENV_KEYS {
        if let Ok(value) = std::env::var(key) {
            env.insert((*key).to_owned(), value);
        }
    }
    env
}

/// `process.argv.slice(1)` — argv[0] is the executable and can never be a flag.
fn live_argv() -> Vec<String> {
    std::env::args().skip(1).collect()
}

/// `process.platform`, matching the spelling the detector compares against.
/// This Windows-only port always reports `"win32"`; the legacy darwin/linux
/// fallbacks are not ported.
fn platform() -> &'static str {
    "win32"
}

/// `os.release()` as `major.minor.build`.
///
/// Only the win32 branch consumes it, and it is read once because it is a syscall
/// pair (`RtlGetVersion` plus a registry value) — the same reason `level()` caches.
/// `prompt_environment.rs` already reads both for the OS description it reports, so
/// this reuses that exact shape rather than inventing a second one; a `0.0.0`
/// fallback stands in for `None` in the detector's optional-chaining reads.
fn os_release() -> String {
    static RELEASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RELEASE
        .get_or_init(|| {
            windows_build()
                .map(|(major, minor, build)| format!("{major}.{minor}.{build}"))
                .unwrap_or_else(|| String::from("0.0.0"))
        })
        .clone()
}

fn windows_build() -> Option<(u32, u32, u32)> {
    use std::mem;

    #[repr(C)]
    struct VersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut VersionInfo) -> i32;
    }

    let mut info = VersionInfo {
        size: mem::size_of::<VersionInfo>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    // SAFETY: `info` is a correctly sized, initialized OSVERSIONINFOW-layout buffer
    // and RtlGetVersion writes only within the length it reads from `size`.
    if unsafe { RtlGetVersion(&mut info) } < 0 {
        return None;
    }
    Some((info.major, info.minor, info.build))
}

/// `stdout.isTTY` for the detector's pipe rule. Kept behind a function so the
/// process-global read appears exactly once and every decision stays injectable.
fn io_stdout_is_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

/// `hasFlag` from the vendored detector: exact whole-element match, with the first
/// `--` as terminator.
fn has_flag(flag: &str, argv: &[String]) -> bool {
    let needle = if flag.starts_with('-') {
        flag.to_owned()
    } else if flag.chars().count() == 1 {
        format!("-{flag}")
    } else {
        format!("--{flag}")
    };
    let Some(position) = argv.iter().position(|arg| *arg == needle) else {
        return false;
    };
    match argv.iter().position(|arg| arg == "--") {
        Some(terminator) => position < terminator,
        None => true,
    }
}

/// `envForceColor()`. `None` is JS `undefined` — "no opinion" — which matters because
/// the pipe rule fires only when the value is undefined.
///
/// The detector does NOT validate the parsed number (unlike standalone
/// supports-color 10.x, which checks `![0,1,2,3].includes(level)`): `FORCE_COLOR=abc`
/// yields NaN and is returned as-is, `FORCE_COLOR=-1` yields -1, `FORCE_COLOR=0.5`
/// yields 0. Both measured; see `ladder-oracle.txt`.
fn env_force_color(env: &Env) -> Option<f64> {
    let raw = env.get("FORCE_COLOR")?;
    if raw == "true" {
        return Some(1.0);
    }
    if raw == "false" {
        return Some(0.0);
    }
    if raw.is_empty() {
        return Some(1.0);
    }
    Some(js_min_3(js_parse_int_10(raw)))
}

/// `Math.min(x, 3)` — which is NOT `f64::min`, and this is load-bearing rather than
/// pedantic. JS `Math.min(NaN, 3)` is `NaN`; Rust's `f64::min` is documented to ignore
/// NaN and return the other operand, i.e. `3.0`. So with `FORCE_COLOR=abc` (which
/// parses to NaN) the two disagree, and the disagreement changes behaviour: the
/// detector's `forceColor === 0` test must stay false for NaN so the value counts as
/// "spoke" and defeats the pipe rule, while a spurious 3 makes the terminal branch set
/// `min = 3` and then RETURN 3 from `TERM=dumb` and the unknown-CI branches.
///
/// Measured, not derived — `tests/golden/colour_ladder_oracle.txt`:
///   FORCE_COLOR=abc on a TTY, no TERM      → 0   (a Rust `f64::min` gives 3)
///   TERM=dumb FORCE_COLOR=abc on a TTY     → 0   (a Rust `f64::min` gives 3)
///   CI= FORCE_COLOR=abc on a TTY           → 0   (a Rust `f64::min` gives 3)
fn js_min_3(value: f64) -> f64 {
    if value.is_nan() {
        value
    } else {
        value.min(3.0)
    }
}

/// `Number.parseInt(s, 10)`: skip leading ECMAScript whitespace, accept an optional
/// sign, and scan the leading integer. `"2abc"` is 2 and `"0.5"` is 0, which
/// `str::parse` would reject outright.
fn js_parse_int_10(raw: &str) -> f64 {
    let trimmed =
        raw.trim_start_matches(|c: char| c == '\u{feff}' || (c != '\u{0085}' && c.is_whitespace()));
    let digits = trimmed
        .strip_prefix('+')
        .or_else(|| trimmed.strip_prefix('-'))
        .unwrap_or(trimmed);
    let tail = digits.trim_start_matches(|c: char| c.is_ascii_digit());
    trimmed[..trimmed.len() - tail.len()]
        .parse()
        .unwrap_or(f64::NAN)
}

/// The detector plus the two adjustments `src/ink/colorize.ts` layers on top. Pure
/// over `env`/`argv`/`is_tty`/`platform`/`os_release`, so it is testable with no
/// terminal and without mutating the process environment.
pub(crate) fn level_for(
    env: &Env,
    argv: &[String],
    is_tty: bool,
    platform: &str,
    os_release: &str,
) -> i8 {
    let raw = detector_level(env, argv, is_tty, platform, os_release);

    // boostChalkLevelForXtermJs(): code-server/Coder containers run xterm.js without
    // setting COLORTERM, so the detector's -256color regex lands on 2 and chalk
    // downgrades the brand orange to salmon. Gated on === 2, so a 0 from NO_COLOR-ish
    // environments is never raised. (`src/ink/colorize.ts:20`.)
    let mut level = raw;
    if env.get("TERM_PROGRAM").map(String::as_str) == Some("vscode") && level == LEVEL_256 {
        level = LEVEL_TRUECOLOR;
    }
    // clampChalkLevelForTmux(): tmux re-emits 256-colour SGR but drops truecolor
    // unless the user set terminal-overrides, so clamp to 2. Both gates are TRUTHY,
    // not presence — an EMPTY value fails them. Measured: `TMUX= TERM=xterm-kitty`
    // → 3 (no clamp), while `TMUX=/tmp/t.1 TERM=xterm-kitty` → 2
    // (`tests/golden/colour_ladder_oracle.txt`). The escape hatch is truthy the same way
    // (`if (process.env.CLAUDE_CODE_TMUX_TRUECOLOR) return false`), so an empty
    // CLAUDE_CODE_TMUX_TRUECOLOR does NOT skip the clamp. (`src/ink/colorize.ts:47`.)
    if env
        .get("CLAUDE_CODE_TMUX_TRUECOLOR")
        .is_some_and(|value| !value.is_empty())
    {
        return level;
    }
    if env.get("TMUX").is_some_and(|value| !value.is_empty()) && level > LEVEL_256 {
        level = LEVEL_256;
    }
    level
}

/// `createSupportsColor(stdout, {streamIsTTY})`, transcribed branch for branch in
/// source order. Every early `return` here is the reason the colorize.ts adjustments
/// are applied by the caller: they modify the RESULT, and must not be skipped by an
/// early return.
fn detector_level(
    env: &Env,
    argv: &[String],
    is_tty: bool,
    platform: &str,
    os_release: &str,
) -> i8 {
    let get = |name: &str| env.get(name).map(String::as_str);
    let present = |name: &str| env.contains_key(name);

    // JS `flagForceColor` is `undefined` until a flag or FORCE_COLOR speaks, and
    // `undefined` is NOT the same thing as `NaN` — so it is an `Option`, not a NaN
    // sentinel. The distinction decides the pipe rule: `FORCE_COLOR=abc` parses to
    // NaN, which is a DEFINED value, so it defeats `forceColor === undefined` and the
    // pipe still gets colour. Measured: `FORCE_COLOR=abc` on a pipe → 2. Collapsing
    // the two states (as the salvaged draft did) makes an unparseable FORCE_COLOR look
    // like "nobody spoke" and wrongly yields 0.
    let mut flag_force: Option<f64> = if ["no-color", "no-colors", "color=false", "color=never"]
        .iter()
        .any(|flag| has_flag(flag, argv))
    {
        Some(0.0)
    } else if ["color", "colors", "color=true", "color=always"]
        .iter()
        .any(|flag| has_flag(flag, argv))
    {
        Some(1.0)
    } else {
        None
    };

    // `if (noFlagForceColor !== undefined) flagForceColor = noFlagForceColor` — so
    // FORCE_COLOR OVERRIDES an argv `--no-color`. Measured: `FORCE_COLOR=3 --no-color`
    // → 2 (the TERM regex result, not 0).
    if let Some(from_env) = env_force_color(env) {
        flag_force = Some(from_env);
    }
    // `sniffFlags` is true for chalk's singleton, so the resolved flag value is used.
    let force = flag_force;

    // `forceColor === 0` — NaN fails this (as does undefined), which is what lets
    // FORCE_COLOR=abc reach the pipe rule and beat it.
    if force == Some(0.0) {
        return LEVEL_NONE;
    }

    if ["color=16m", "color=full", "color=truecolor"]
        .iter()
        .any(|flag| has_flag(flag, argv))
    {
        return LEVEL_TRUECOLOR;
    }
    if has_flag("color=256", argv) {
        return LEVEL_256;
    }

    // Azure DevOps pipelines, above the !isTTY check.
    if present("TF_BUILD") && present("AGENT_NAME") {
        return 1;
    }

    // `haveStream && !streamIsTTY && forceColor === undefined`. `haveStream` is the
    // stream object, always truthy for the stdout singleton; `forceColor ===
    // undefined` is exactly "neither FORCE_COLOR nor an argv colour-flag spoke",
    // which `Option::is_none()` models — so `--color=256` on a pipe (which has already
    // returned by this point) and `FORCE_COLOR=abc` (NaN, a value) both defeat it.
    if !is_tty && force.is_none() {
        return LEVEL_NONE;
    }

    // `const min = forceColor || 0`: `undefined`, 0 and NaN are all falsy in JS and
    // collapse to 0, but a NEGATIVE value survives (`-1 || 0` is -1), so it is kept
    // rather than clamped. `encode` gates on `<= 0`, so a negative still renders plain.
    let min = match force {
        None | Some(0.0) => LEVEL_NONE,
        Some(value) if value.is_nan() => LEVEL_NONE,
        Some(value) => value as i8,
    };

    if get("TERM") == Some("dumb") {
        return min;
    }

    if platform == "win32" {
        // Number(osRelease[0]) >= 10 && Number(osRelease[2]) >= 10586, then
        // >= 14931 picks truecolor. Missing/NaN components fail `>=`, which is the
        // source's `undefined >= 10586 === false` path → return 1.
        let parts: Vec<&str> = os_release.split('.').collect();
        let major = parts.first().and_then(|p| p.parse::<f64>().ok());
        let build = parts.get(2).and_then(|p| p.parse::<f64>().ok());
        if let (Some(major), Some(build)) = (major, build) {
            if major >= 10.0 && build >= 10_586.0 {
                return if build >= 14_931.0 {
                    LEVEL_TRUECOLOR
                } else {
                    LEVEL_256
                };
            }
        }
        return 1;
    }

    if present("CI") {
        if ["GITHUB_ACTIONS", "GITEA_ACTIONS", "CIRCLECI"]
            .iter()
            .any(|key| present(key))
        {
            return LEVEL_TRUECOLOR;
        }
        if ["TRAVIS", "APPVEYOR", "GITLAB_CI", "BUILDKITE", "DRONE"]
            .iter()
            .any(|sign| present(sign))
            || get("CI_NAME") == Some("codeship")
        {
            return 1;
        }
        // Returns min, so a CI with no known vendor gets NO colour even on a
        // TERM=xterm-256color TTY. Measured: CI= TERM=xterm-256color → 0.
        return min;
    }

    if let Some(version) = get("TEAMCITY_VERSION") {
        // /^(9\.(0*[1-9]\d*)\.|\d{2,}\.)/
        return if teamcity_reports_color(version) {
            1
        } else {
            LEVEL_NONE
        };
    }

    if get("COLORTERM") == Some("truecolor") {
        return LEVEL_TRUECOLOR;
    }
    if matches!(
        get("TERM"),
        Some("xterm-kitty") | Some("xterm-ghostty") | Some("wezterm")
    ) {
        return LEVEL_TRUECOLOR;
    }

    if present("TERM_PROGRAM") {
        // Number.parseInt((env.TERM_PROGRAM_VERSION || '').split('.')[0], 10)
        let head = get("TERM_PROGRAM_VERSION")
            .unwrap_or("")
            .split('.')
            .next()
            .unwrap_or("");
        let version = js_parse_int_10(head);
        match get("TERM_PROGRAM") {
            // `version >= 3` is false for NaN, so an unset version means 2.
            Some("iTerm.app") => {
                return if version >= 3.0 {
                    LEVEL_TRUECOLOR
                } else {
                    LEVEL_256
                };
            }
            Some("Apple_Terminal") => return LEVEL_256,
            _ => {}
        }
    }

    // /-256(color)?$/i — bare `-256` matches too (measured TERM=xterm-256 → 2).
    if let Some(term) = get("TERM") {
        if term_matches_256(term) {
            return LEVEL_256;
        }
        // /^screen|^xterm|^vt100|^vt220|^rxvt|color|ansi|cygwin|linux/i — five
        // anchored alternatives, four unanchored.
        if term_matches_basic(term) {
            return 1;
        }
    }

    if present("COLORTERM") {
        return 1;
    }

    min
}

/// `/-256(color)?$/i` — the bare `-256` suffix is part of the pattern, so `xterm-256`
/// matches too (measured → 2).
fn term_matches_256(term: &str) -> bool {
    let lower = term.to_ascii_lowercase();
    lower.ends_with("-256color") || lower.ends_with("-256")
}

fn term_matches_basic(term: &str) -> bool {
    let lower = term.to_ascii_lowercase();
    ["screen", "xterm", "vt100", "vt220", "rxvt"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || ["color", "ansi", "cygwin", "linux"]
            .iter()
            .any(|needle| lower.contains(needle))
}

/// `/^(9\.(0*[1-9]\d*)\.|\d{2,}\.)/` without pulling in a regex engine for one call
/// site. Checked case by case against the JS in `ladder-oracle.txt` (11 TEAMCITY rows).
fn teamcity_reports_color(version: &str) -> bool {
    // alt 1: "9." then 0*[1-9]\d* then "."
    if let Some(rest) = version.strip_prefix("9.") {
        let zeros = rest.len() - rest.trim_start_matches('0').len();
        let after_zeros = &rest[zeros..];
        let run: String = after_zeros
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if run.len() >= 1 && run.starts_with(|c: char| c.is_ascii_digit() && c != '0') {
            // \d* is greedy over digits, so the next char must be the literal dot.
            if rest[zeros + run.len()..].starts_with('.') {
                return true;
            }
        }
    }
    // alt 2: \d{2,} then "."
    let leading: String = version.chars().take_while(|c| c.is_ascii_digit()).collect();
    leading.len() >= 2 && version[leading.len()..].starts_with('.')
}

/// Does a terminal at `level` get any SGR at all? `<= 0`, not `== 0`, because chalk
/// gates on `self.level <= 0` and the detector can return a negative from
/// `FORCE_COLOR=-1`.
fn level_allows_colour(level: i8) -> bool {
    level > 0
}

/// Modifiers that still mean something when the terminal takes no colour at all.
///
/// A monochrome terminal cannot paint `selectionBg`, a find-hit background or a
/// dialog's focus colour, but it can still reverse a cell or underline a match
/// (`SGR 7`/`4`). These two are therefore emitted at level 0; every other
/// attribute stays suppressed so the chalk ladder's measured level-0 bytes
/// (bold/dim → no escape, see `tests/golden/colour_bytes_oracle.txt`) are
/// unchanged. This is a Rust-side accessibility overlay, not a palette level:
/// the ladder still decides every colour.
const MONOCHROME_VISIBILITY: Modifier = Modifier::UNDERLINED.union(Modifier::REVERSED);

/// Encode a ratatui `Style` as the SGR prefix a terminal at `level` should receive,
/// mirroring chalk's `getModelAnsi` (`level` → `['ansi','ansi','ansi256','ansi16m']`)
/// and the byte shapes the vendored `ansi-styles` produces.
///
/// `None` means emit nothing for this style: the level refuses colour, or the style
/// carries neither colour nor modifier.
///
/// The three colour kinds behave differently, and that asymmetry is chalk's, not a
/// Rust-side choice:
/// * `Rgb` DOWNGRADES with the level — truecolor `38;2;r;g;b`, 256-color
///   `38;5;<rgbToAnsi256>`, basic `<rgbToAnsi>` as a bare code.
/// * `Indexed` PASSES THROUGH at every level ≥ 1, because chalk's `usedModels` is
///   `['rgb','hex','ansi256']` and the `ansi256` model emits `38;5;N` unchanged;
///   measured at level 1, `colorize('X','ansi256(174)',…)` → `\u{1b}[38;5;174m`.
/// * A named ANSI colour is already basic, so it never changes.
///
/// At level 0 every colour is dropped, but [`MONOCHROME_VISIBILITY`] attributes
/// are still emitted so selection, find hits and dialog focus remain visible on
/// a monochrome terminal. Bold/dim/italic/strike stay silent there, exactly as
/// the captured chalk bytes require.
pub(crate) fn encode(level: i8, style: Style) -> Option<String> {
    let monochrome = !level_allows_colour(level);
    let mut codes: Vec<String> = Vec::new();
    let modifier = style.add_modifier;
    for (flag, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::REVERSED, "7"),
        (Modifier::CROSSED_OUT, "9"),
    ] {
        if modifier.contains(flag) {
            if monochrome && !MONOCHROME_VISIBILITY.contains(flag) {
                continue;
            }
            codes.push(code.to_owned());
        }
    }
    if monochrome {
        // The selection overlay's solid background cannot be painted without
        // colour, so its `sub_modifier` marker stands in for inverse.
        if !modifier.contains(Modifier::REVERSED) && style.sub_modifier.contains(Modifier::REVERSED)
        {
            codes.push("7".to_owned());
        }
    } else {
        codes.extend(colour_code(level, style.fg, false));
        codes.extend(colour_code(level, style.bg, true));
    }
    if codes.is_empty() {
        None
    } else {
        Some(format!("\u{1b}[{}m", codes.join(";")))
    }
}

pub(super) fn colour_code(level: i8, colour: Option<Color>, background: bool) -> Option<String> {
    if !level_allows_colour(level) {
        return None;
    }
    let prefix = if background { 48 } else { 38 };
    let basic = |code: u8| (if background { code + 10 } else { code }).to_string();
    match colour? {
        Color::Reset => None,
        Color::Rgb(r, g, b) if level >= LEVEL_TRUECOLOR => Some(format!("{prefix};2;{r};{g};{b}")),
        Color::Rgb(r, g, b) if level >= LEVEL_256 => {
            Some(format!("{prefix};5;{}", rgb_to_ansi256(r, g, b)))
        }
        Color::Rgb(r, g, b) => Some(basic(rgb_to_ansi(r, g, b))),
        Color::Indexed(index) => Some(format!("{prefix};5;{index}")),
        named => named_code(named).map(basic),
    }
}

/// The named-colour table `ui::ansi` has always used; moved here so the encoder and
/// its palette live together.
pub(crate) fn named_code(color: Color) -> Option<u8> {
    Some(match color {
        Color::Black => 30,
        Color::Red => 31,
        Color::Green => 32,
        Color::Yellow => 33,
        Color::Blue => 34,
        Color::Magenta => 35,
        Color::Cyan => 36,
        Color::Gray => 37,
        Color::DarkGray => 90,
        Color::LightRed => 91,
        Color::LightGreen => 92,
        Color::LightYellow => 93,
        Color::LightBlue => 94,
        Color::LightMagenta => 95,
        Color::LightCyan => 96,
        Color::White => 97,
        Color::Reset | Color::Rgb(..) | Color::Indexed(..) => return None,
    })
}

/// `ansiStyles.rgbToAnsi256` — the 6x6x6 cube, plus the extended greyscale ramp that
/// black and white are pulled out of.
pub(crate) fn rgb_to_ansi256(red: u8, green: u8, blue: u8) -> u8 {
    let (red, green, blue) = (f64::from(red), f64::from(green), f64::from(blue));
    if red == green && green == blue {
        if red < 8.0 {
            return 16;
        }
        if red > 248.0 {
            return 231;
        }
        return (js_round(((red - 8.0) / 247.0) * 24.0) + 232.0) as u8;
    }
    (16.0
        + 36.0 * js_round(red / 255.0 * 5.0)
        + 6.0 * js_round(green / 255.0 * 5.0)
        + js_round(blue / 255.0 * 5.0)) as u8
}

/// `ansiStyles.rgbToAnsi` = `ansi256ToAnsi(rgbToAnsi256(…))`.
pub(crate) fn rgb_to_ansi(red: u8, green: u8, blue: u8) -> u8 {
    ansi256_to_ansi(rgb_to_ansi256(red, green, blue))
}

/// `ansiStyles.ansi256ToAnsi`: the first 16 map straight onto the basic codes, and
/// everything above is decided by the brightest channel.
fn ansi256_to_ansi(code: u8) -> u8 {
    if code < 8 {
        return 30 + code;
    }
    if code < 16 {
        return 90 + (code - 8);
    }
    let (red, green, blue);
    if code >= 232 {
        red = (((code as f64 - 232.0) * 10.0) + 8.0) / 255.0;
        green = red;
        blue = red;
    } else {
        let index = f64::from(code) - 16.0;
        let remainder = index % 36.0;
        red = (index / 36.0).floor() / 5.0;
        green = (remainder / 6.0).floor() / 5.0;
        blue = (remainder % 6.0) / 5.0;
    }
    let value = red.max(green).max(blue) * 2.0;
    if value == 0.0 {
        return 30;
    }
    let mut result =
        30 + (((js_round(blue) as u8) << 2) | ((js_round(green) as u8) << 1) | js_round(red) as u8);
    if value == 2.0 {
        result += 60;
    }
    result
}

/// `Math.round`: half toward +infinity, which is where it differs from
/// `f64::round`'s half-away-from-zero. Returns `f64` because that is what JS returns
/// and because `rgb_to_ansi256` keeps doing float arithmetic with the result (it
/// multiplies by 36 and 6) before one final narrowing at the return.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor().max(0.0)
}

/// Proof that the ladder is WIRED, not merely compiled.
///
/// The module-level tests above call `encode`/`level_for` directly, and every one of
/// them would stay green if the renderer ignored the level entirely — which is exactly
/// how the salvaged draft sat unwired in a dead tree. These tests therefore go through
/// the production call sites (`ui::lines_at`, `ui::ansi_at`, `InlineRenderer::draw`) and
/// each one DEGENERATES if the wiring is removed: neuter `draw`'s level argument and
/// `draw_at_never_emits_truecolor_below_its_own_level` goes red naming `draw`, not
/// `encode`.
///
/// `draw`/`repaint` take the level from the process-cached `level()`, which no test may
/// mutate (cargo runs this target's tests on threads in one process, so a
/// `set_env`-style seam would be a race that passes by luck). `InlineRenderer::draw_at`
/// and the two `ui::*_at` functions exist precisely so the decision can be pinned at the
/// call site instead.
#[cfg(test)]
mod wiring_tests {
    use super::*;
    use crate::tty::ui;
    use ratatui::buffer::Buffer;
    use ratatui::layout::{Position, Rect};

    /// A one-row buffer whose single cell carries `style`, so the encoder's whole
    /// output for that style is visible in the painted bytes.
    fn painted_with(level: i8, style: Style, symbol: &str) -> Vec<String> {
        let area = Rect::new(0, 0, 4, 1);
        let mut buffer = Buffer::empty(area);
        if let Some(cell) = buffer.cell_mut(Position::new(0, 0)) {
            cell.set_symbol(symbol);
            cell.set_style(style);
        }
        ui::lines_at(&buffer, level)
    }

    const ORANGE: Style = Style::new().fg(Color::Rgb(215, 119, 87));

    /// Local, because both `strip_ansi_sequences` (tty.rs:6730) and the tty test's
    /// `strip_ansi` (:13366) are private to their modules. Drops `ESC [ … m` runs only,
    /// which is all this file can emit.
    fn without_sgr(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' && chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn lines_at_hands_the_ladder_level_to_the_encoder_for_a_real_cell() {
        // The same cell, four levels. If `lines_at` dropped its `level` argument these
        // three collapse to the first and all four assertions below fail together.
        //
        // A coloured row carries the renderer's trailing reset (tty.rs:6541-6548, the
        // same shape the pre-existing `\u{1b}[1mSteps\u{1b}[0m` golden pins); a level-0
        // row carries none, because no `current` style was ever opened.
        assert_eq!(
            painted_with(LEVEL_TRUECOLOR, ORANGE, "a"),
            vec!["\u{1b}[38;2;215;119;87ma\u{1b}[0m".to_owned()]
        );
        assert_eq!(
            painted_with(LEVEL_256, ORANGE, "a"),
            vec!["\u{1b}[38;5;174ma\u{1b}[0m".to_owned()]
        );
        assert_eq!(
            painted_with(LEVEL_BASIC, ORANGE, "a"),
            vec!["\u{1b}[31ma\u{1b}[0m".to_owned()]
        );
        // Level 0: no SGR anywhere, but the GLYPH SURVIVES. This is the difference
        // between "monochrome" and "broken": dropping the colour must not drop text, or
        // the erase accounting every painter relies on would drift.
        assert_eq!(painted_with(LEVEL_NONE, ORANGE, "a"), vec!["a".to_owned()]);
    }

    #[test]
    fn level_zero_strips_every_style_shape_the_renderer_can_produce() {
        // Not just prose: the styles below are what the quote bar (Dim), the table
        // border and tool status (named), the diff (Rgb) and an `ansi256(...)` theme
        // colour (Indexed) actually carry. At level 0 the ladder keeps no colour and
        // no non-visibility attribute.
        let shapes = [
            Style::new(),
            ORANGE,
            Style::new().fg(Color::Indexed(174)),
            Style::new().fg(Color::LightBlue),
            Style::new().add_modifier(Modifier::BOLD | Modifier::DIM),
            Style::new()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC | Modifier::CROSSED_OUT),
        ];
        for style in shapes {
            let rows = painted_with(LEVEL_NONE, style, "#");
            assert_eq!(
                rows,
                vec!["#".to_owned()],
                "{style:?} at level 0 must be plain"
            );
            assert!(
                !rows[0].contains('\u{1b}'),
                "{style:?} leaked an escape: {:?}",
                rows[0]
            );
        }
    }

    /// The accessibility overlay through the real line painter: a find hit
    /// (`BOLD|UNDERLINED`) and a dialog focus row (`REVERSED`) still reach the
    /// terminal at level 0, while their colours do not. This is the production
    /// `ui::lines_at` path used by the approval/question dialogs.
    #[test]
    fn level_zero_paints_visibility_overlays_through_lines_at() {
        assert_eq!(
            painted_with(
                LEVEL_NONE,
                Style::new().add_modifier(Modifier::UNDERLINED),
                "h"
            ),
            vec!["\u{1b}[4mh\u{1b}[0m".to_owned()]
        );
        assert_eq!(
            painted_with(
                LEVEL_NONE,
                Style::new().add_modifier(Modifier::REVERSED),
                "h"
            ),
            vec!["\u{1b}[7mh\u{1b}[0m".to_owned()]
        );
        // A find match carries both; bold is dropped, underline survives.
        assert_eq!(
            painted_with(
                LEVEL_NONE,
                Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                "hit"
            ),
            vec!["\u{1b}[4mhit\u{1b}[0m".to_owned()]
        );
        // And the selection overlay's marker (background cleared to inverse).
        let mut selected = Style::new().bg(Color::Rgb(38, 79, 120));
        selected.sub_modifier |= Modifier::REVERSED;
        // `sub_modifier` is not preserved by `Cell::set_style`, so this marker
        // is asserted at the encoder boundary; the buffer path keeps the
        // plain background at colour levels.
        assert_eq!(encode(LEVEL_NONE, selected).as_deref(), Some("\u{1b}[7m"));
    }

    #[test]
    fn the_row_count_and_text_are_level_independent() {
        // A frame the terminal cannot colour must still occupy the same rows, because
        // `InlineRenderer` erases by walking up a COUNT. If level 0 ever emitted fewer
        // rows, the next painter would be off by the difference and eat scrollback.
        for style in [ORANGE, Style::new().add_modifier(Modifier::BOLD)] {
            let area = Rect::new(0, 0, 6, 3);
            let mut buffer = Buffer::empty(area);
            for y in 0..3 {
                if let Some(cell) = buffer.cell_mut(Position::new(0, y)) {
                    cell.set_symbol("x");
                    cell.set_style(style);
                }
            }
            let full = ui::lines_at(&buffer, LEVEL_TRUECOLOR);
            let plain = ui::lines_at(&buffer, LEVEL_NONE);
            assert_eq!(full.len(), plain.len(), "row count drifted with the level");
            assert_eq!(full.len(), 3);
            assert_eq!(without_sgr(&full.join("\n")), plain.join("\n"));
        }
    }

    #[test]
    fn ansi_at_is_the_function_ui_ansi_now_delegates_to() {
        // `ui::ansi` is the public full-palette name and is documented as delegating.
        // Pin that, so a future edit cannot make `ansi` and `ansi_at(3)` disagree.
        for style in [ORANGE, Style::new().fg(Color::Indexed(9)), Style::new()] {
            assert_eq!(ui::ansi(style), ui::ansi_at(LEVEL_TRUECOLOR, style));
            assert_eq!(ui::ansi(style), encode(LEVEL_TRUECOLOR, style));
        }
    }

    #[test]
    fn draw_at_never_emits_truecolor_below_its_own_level() {
        // THE reachability proof: bytes out of the renderer's own write sink, through
        // `InlineRenderer::draw_at`. Remove the level argument from `draw`/`draw_at` and
        // this fails at the production call site, not in `encode`.
        use crate::tty::InlineRenderer;
        let area = Rect::new(0, 0, 10, 1);
        let mut buffer = Buffer::empty(area);
        if let Some(cell) = buffer.cell_mut(Position::new(0, 0)) {
            cell.set_symbol("h");
            cell.set_style(ORANGE);
        }
        let rendered = ui::Rendered::new(buffer, None);

        let mut sink: Vec<u8> = Vec::new();
        {
            let mut renderer = InlineRenderer::new(&mut sink);
            renderer.draw_at(&rendered, LEVEL_256).unwrap();
        }
        let at_256 = String::from_utf8(sink).unwrap();
        assert!(
            at_256.contains("\u{1b}[38;5;174m"),
            "256 palette missing: {at_256:?}"
        );
        assert!(
            !at_256.contains("38;2;"),
            "truecolor leaked at level 2: {at_256:?}"
        );

        let mut sink: Vec<u8> = Vec::new();
        {
            let mut renderer = InlineRenderer::new(&mut sink);
            renderer.draw_at(&rendered, LEVEL_NONE).unwrap();
        }
        let at_0 = String::from_utf8(sink).unwrap();
        assert!(
            !at_256.is_empty(),
            "the renderer wrote nothing at all: wiring is dead"
        );
        assert!(!at_0.contains("\u{1b}[3"), "SGR survived level 0: {at_0:?}");
        assert!(
            at_0.contains('h'),
            "the glyph vanished with the colour: {at_0:?}"
        );
    }
    #[test]
    fn draw_uses_the_ladders_own_level_not_the_deepest_palette() {
        // `draw_at` takes the level as a parameter, so a test of `draw_at` alone CANNOT
        // see whether `draw` consults the ladder at all. That is not a hypothetical: a
        // mutation replacing `colour::level()` with the constant `LEVEL_TRUECOLOR` in
        // `draw` left every other test in this file green, and this one is what caught
        // it.
        //
        // The invariant is env-independent on purpose: `draw`'s bytes must equal the
        // bytes `draw_at` produces FOR THE LEVEL THE LADDER REPORTS. Under `cargo test`
        // stdout is captured, so that level is normally 0 — but a developer's exported
        // FORCE_COLOR could raise it, and asserting `== 0` would then fail for the wrong
        // reason. Comparing against `level()` holds either way.
        use crate::tty::InlineRenderer;
        let ladder = level();
        let area = Rect::new(0, 0, 10, 1);
        let paint = |run: &dyn Fn(&mut Vec<u8>, &ui::Rendered)| {
            let mut buffer = Buffer::empty(area);
            if let Some(cell) = buffer.cell_mut(Position::new(0, 0)) {
                cell.set_symbol("h");
                cell.set_style(ORANGE);
            }
            let rendered = ui::Rendered::new(buffer, None);
            let mut sink: Vec<u8> = Vec::new();
            run(&mut sink, &rendered);
            String::from_utf8(sink).unwrap()
        };

        let via_draw = paint(&|sink, rendered| {
            InlineRenderer::new(sink).draw(rendered).unwrap();
        });
        let via_ladder = paint(&|sink, rendered| {
            InlineRenderer::new(sink).draw_at(rendered, ladder).unwrap();
        });
        let via_full = paint(&|sink, rendered| {
            InlineRenderer::new(sink)
                .draw_at(rendered, LEVEL_TRUECOLOR)
                .unwrap();
        });

        assert_eq!(
            via_draw, via_ladder,
            "draw ignored the ladder: {via_draw:?}"
        );
        assert!(
            via_draw.contains('h'),
            "draw dropped the glyph: {via_draw:?}"
        );
        if ladder < LEVEL_TRUECOLOR {
            assert_ne!(
                via_draw, via_full,
                "draw emitted truecolor on a {ladder}-level terminal"
            );
            if ladder == LEVEL_NONE {
                assert!(
                    !via_draw.contains("\u{1b}[3"),
                    "the ladder said 0 and SGR appeared: {via_draw:?}"
                );
            }
        }
    }

    /// The second wired site is `approval_dialog::repaint`, which cannot be reached
    /// from here: the module is private (`rust/tty.rs:1946`), its `drive`/`repaint` are
    /// `pub` only inside it, and the fixture that would build an `ApprovalRequest`
    /// lives in `approval_tests`. So this uses the mechanism this tree already uses for
    /// an unreachable-but-load-only wiring site — `mouse_capture_wiring_tests` at
    /// `rust/tty.rs:20118` pins `run_tui`'s call shape by reading the source, on the
    /// same reasoning that "a predicate nothing calls is decoration".
    ///
    /// It is deliberately a NARROW assertion: only that the dialog paints through the
    /// ladder rather than a constant. A behavioural proof belongs in `tty.rs` next to
    /// the existing `paint()` byte helper, and that region is not mine this wave.
    ///
    /// Mutation-proven: replacing `colour::level()` with `colour::LEVEL_TRUECOLOR` at
    /// `rust/tty.rs:2508` makes exactly this test fail and no other (see the commit
    /// that adds it).
    /// Closes the hole the other tests in this file leave open.
    ///
    /// Every renderer test above compares against `level()` or an explicit level, so
    /// replacing `level`'s body with `return LEVEL_TRUECOLOR` — i.e. shipping a colour
    /// decision that consults nothing — kept all 31 green. I found that by doing it:
    /// the mutation survived, and it is the exact defect class this lane exists to
    /// close (`rust/tty.rs:6554` at base took no env and no terminal input at all).
    ///
    /// The assertion is that `level()` IS `level_for` over the process's own env, argv,
    /// stdout-tty-ness, platform and OS release. Under that mutation the two sides
    /// disagree on any machine where the ladder does not say 3, which includes every
    /// captured-stdout test run (the pipe rule gives 0).
    #[test]
    fn level_is_the_ladder_over_the_live_inputs_not_a_constant() {
        assert_eq!(
            level(),
            level_from_live_inputs(),
            "`level()` stopped being `level_for(...)` over the process's own inputs"
        );
        // And the live samplers really do feed the ladder: FORCE_COLOR=0 injected into
        // the sampled env closes the pipeline regardless of what this box's TERM/TMUX
        // happen to say. Modest, but it is the only assertion here that touches
        // `sample_env` and `live_argv` as inputs rather than as opaque neighbours.
        let mut env = sample_env();
        env.insert("FORCE_COLOR".to_owned(), "0".to_owned());
        assert_eq!(
            level_for(
                &env,
                &live_argv(),
                io_stdout_is_terminal(),
                platform(),
                &os_release()
            ),
            LEVEL_NONE,
            "FORCE_COLOR=0 failed to close the pipeline on this platform"
        );
    }

    #[test]
    fn the_approval_dialog_paints_through_the_ladder_not_a_constant() {
        let (_, approval) = include_str!("../tty.rs")
            .split_once("mod approval_dialog {")
            .unwrap();
        let (approval, _) = approval.split_once("mod approval_tests {").unwrap();
        assert!(approval.contains("run_modal("));
        let (_, painter) = include_str!("question_dialog.rs")
            .split_once("fn drive_modal<")
            .unwrap();
        let (painter, _) = painter.split_once("fn run_modal<").unwrap();
        assert!(painter.contains("ui::lines_at(&rendered.buffer, colour::level())"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(k, v)| ((**k).to_owned(), (**v).to_owned()))
            .collect()
    }
    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (**s).to_owned()).collect()
    }
    /// Detector output on a POSIX TTY with a plain kernel release, so the win32
    /// branch cannot mask the ladder. Every expectation is a row of
    /// `tests/golden/colour_ladder_oracle.txt` and the salvage's 93-row
    /// `.loop/r55c-lanes/probe/oracle.tsv`.
    fn tty(pairs: &[(&str, &str)], flags: &[&str]) -> i8 {
        level_for(&env(pairs), &argv(flags), true, "linux", "5.15.0")
    }
    fn pipe(pairs: &[(&str, &str)], flags: &[&str]) -> i8 {
        level_for(&env(pairs), &argv(flags), false, "linux", "5.15.0")
    }

    #[test]
    fn a_real_terminal_gets_256_colors_and_a_pipe_gets_none() {
        assert_eq!(tty(&[("TERM", "xterm-256color")], &[]), LEVEL_256);
        assert_eq!(pipe(&[("TERM", "xterm-256color")], &[]), LEVEL_NONE);
    }

    #[test]
    fn no_color_is_inert_at_every_value_because_legacy_never_reads_it() {
        // THE finding this file exists over. If someone adds NO_COLOR support, this is
        // the test that must change — together with a change to the spec in `src/`.
        for value in ["1", "0", ""] {
            let with = tty(&[("TERM", "xterm-256color"), ("NO_COLOR", value)], &[]);
            assert_eq!(
                with, LEVEL_256,
                "NO_COLOR={value:?} must not move the level"
            );
            assert_eq!(
                pipe(&[("TERM", "xterm-256color"), ("NO_COLOR", value)], &[]),
                LEVEL_NONE,
                "NO_COLOR={value:?} must not defeat the pipe rule either"
            );
        }
    }

    #[test]
    fn force_color_zero_and_false_are_the_off_switches_legacy_actually_has() {
        for value in ["0", "false", "+0", "\r0", "\u{feff}+0"] {
            assert_eq!(
                tty(&[("TERM", "xterm-256color"), ("FORCE_COLOR", value)], &[]),
                LEVEL_NONE
            );
            assert_eq!(
                pipe(&[("TERM", "xterm-256color"), ("FORCE_COLOR", value)], &[]),
                LEVEL_NONE
            );
        }
    }

    #[test]
    fn force_color_coercions_match_the_vendored_detector_exactly() {
        // Every row here runs with TERM=xterm-256color, so the `-256color` regex fires
        // and returns 2 whatever `min` was — which is exactly why the values that LOOK
        // like they should change the level ("" and "1.9", both of which yield min 1 on
        // their own) still land on 2 here. Measured: `FORCE_COLOR=` and
        // `FORCE_COLOR=1.9` with no TERM both → 1 (see
        // `an_unparseable_force_color_spoke...` for the no-TERM shape); with the TERM
        // present they → 2. Rows a `str::parse` shortcut would get wrong: "2abc",
        // "0abc", "0.5", "-1".
        for (value, expected) in [
            ("", LEVEL_256),
            ("true", LEVEL_256),
            ("3", LEVEL_256),
            ("9", LEVEL_256),
            ("1.9", LEVEL_256),
            ("1", LEVEL_256),
            ("2", LEVEL_256),
            ("2abc", LEVEL_256),
            ("0abc", LEVEL_NONE),
            ("0.5", LEVEL_NONE),
            ("abc", LEVEL_256),
            ("-1", LEVEL_256),
        ] {
            assert_eq!(
                tty(&[("TERM", "xterm-256color"), ("FORCE_COLOR", value)], &[]),
                expected,
                "FORCE_COLOR={value:?} on a TTY"
            );
        }
        // An empty or unrecognised value still defeats the pipe rule: measured 2.
        for value in ["", "abc"] {
            assert_eq!(
                pipe(&[("TERM", "xterm-256color"), ("FORCE_COLOR", value)], &[]),
                LEVEL_256,
                "FORCE_COLOR={value:?} on a pipe"
            );
        }
    }

    #[test]
    fn an_unparseable_force_color_spoke_so_it_is_not_the_same_as_no_opinion() {
        // The subtlest state machine in the file. JS distinguishes `undefined` ("nobody
        // spoke", the pipe rule fires) from NaN ("someone spoke gibberish", the pipe
        // rule is skipped). `FORCE_COLOR=abc` is NaN: min(NaN,3) is NaN, so the
        // terminal-branch ladder still runs, but every branch that RETURNS `min` hands
        // back 0. Measured in one fresh process per row:
        assert_eq!(
            pipe(&[("TERM", "xterm-256color"), ("FORCE_COLOR", "abc")], &[]),
            LEVEL_256
        );
        assert_eq!(tty(&[("FORCE_COLOR", "abc")], &[]), LEVEL_NONE); // no TERM → falls to min
        assert_eq!(
            tty(&[("TERM", "dumb"), ("FORCE_COLOR", "abc")], &[]),
            LEVEL_NONE
        );
        assert_eq!(tty(&[("CI", ""), ("FORCE_COLOR", "abc")], &[]), LEVEL_NONE);
        // A `f64::min` in place of `Math.min` turns each of the last three into 3,
        // because Rust's f64::min ignores NaN. `js_min_3` exists for that reason.
    }

    #[test]
    fn negative_force_color_keeps_its_sign_then_renders_plain() {
        // `-1 || 0` is -1 in JS, so a negative survives into `min` — but only the
        // branches that RETURN min expose it; a TERM that matches the ladder still gets
        // its own level. Measured: `TERM=xterm-256color FORCE_COLOR=-1` → 2 (pinned
        // above), and with no TERM at all the -1 is what comes back.
        assert_eq!(tty(&[("FORCE_COLOR", "-1")], &[]), -1);
        assert_eq!(pipe(&[("FORCE_COLOR", "-1")], &[]), -1);
        // `encode` gates on `> 0`, so a negative renders exactly like 0. Divergence,
        // disclosed: legacy cannot render it at all — chalk's `level` SETTER throws
        // "The `level` option should be an integer from 0 to 3" for any value outside
        // 0..=3, so `FORCE_COLOR=-1` CRASHES the legacy process (captured: the probe
        // prints node's banner instead of a level). The port degrades to no colour
        // rather than aborting; that is a deliberate, one-way difference.
        assert_eq!(encode(-1, Style::default().fg(Color::Red)), None);
        assert_eq!(
            encode(-1, Style::default().add_modifier(Modifier::BOLD)),
            None
        );
    }

    #[test]
    fn an_empty_tmux_does_not_clamp_because_the_gate_is_truthy_not_presence() {
        // `if (process.env.TMUX && chalk.level > 2)` — an EMPTY TMUX is falsy, so tmux
        // launched with no value does not cost truecolor. Presence-testing here
        // (`contains_key`) is the bug this row exists to prevent: measured
        // `TMUX= TERM=xterm-kitty` → 3 while `TMUX=/tmp/t.1 TERM=xterm-kitty` → 2.
        assert_eq!(
            tty(&[("TMUX", ""), ("TERM", "xterm-kitty")], &[]),
            LEVEL_TRUECOLOR
        );
        assert_eq!(
            tty(&[("TMUX", "/tmp/t.1"), ("TERM", "xterm-kitty")], &[]),
            LEVEL_256
        );
        // The escape hatch is truthy the same way: an empty
        // CLAUDE_CODE_TMUX_TRUECOLOR does NOT skip the clamp.
        assert_eq!(
            tty(
                &[
                    ("TMUX", "/tmp/t.1"),
                    ("TERM", "xterm-kitty"),
                    ("CLAUDE_CODE_TMUX_TRUECOLOR", "")
                ],
                &[]
            ),
            LEVEL_256
        );
        assert_eq!(
            tty(
                &[
                    ("TMUX", "/tmp/t.1"),
                    ("TERM", "xterm-kitty"),
                    ("CLAUDE_CODE_TMUX_TRUECOLOR", "1")
                ],
                &[]
            ),
            LEVEL_TRUECOLOR
        );
    }

    #[test]
    fn term_dumb_yields_only_what_force_color_demanded() {
        assert_eq!(tty(&[("TERM", "dumb")], &[]), LEVEL_NONE);
        assert_eq!(
            tty(&[("TERM", "dumb"), ("FORCE_COLOR", "3")], &[]),
            LEVEL_TRUECOLOR
        );
        assert_eq!(tty(&[("TERM", "dumb")], &["--color=16m"]), LEVEL_TRUECOLOR);
    }

    #[test]
    fn argv_colour_flags_are_sniffed_and_force_color_overrides_them() {
        for flag in [
            "--no-color",
            "--no-colors",
            "--color=false",
            "--color=never",
        ] {
            assert_eq!(
                tty(&[("TERM", "xterm-256color")], &[flag]),
                LEVEL_NONE,
                "{flag}"
            );
        }
        assert_eq!(
            tty(&[("TERM", "xterm-256color")], &["--color=256"]),
            LEVEL_256
        );
        assert_eq!(
            tty(&[("TERM", "xterm-256color")], &["--color=truecolor"]),
            LEVEL_TRUECOLOR
        );
        assert_eq!(
            tty(&[("TERM", "xterm-256color")], &["--color=16m"]),
            LEVEL_TRUECOLOR
        );
        // A bare `--color` means "on, depth unspecified" and must not fall through to
        // the pipe rule: measured pipe 2.
        assert_eq!(pipe(&[("TERM", "xterm-256color")], &["--color"]), LEVEL_256);
        // `--` terminates the sniff, so a flag after it is a positional.
        assert_eq!(
            tty(&[("TERM", "xterm-256color")], &["--", "--no-color"]),
            LEVEL_256
        );
        // FORCE_COLOR is applied AFTER the argv scan, so it wins: measured 2, not 0.
        assert_eq!(
            tty(
                &[("TERM", "xterm-256color"), ("FORCE_COLOR", "3")],
                &["--no-color"]
            ),
            LEVEL_256
        );
    }

    #[test]
    fn the_term_and_colorterm_branches_pick_their_levels_in_source_order() {
        for (pairs, expected) in [
            (
                vec![("COLORTERM", "truecolor"), ("TERM", "xterm")],
                LEVEL_TRUECOLOR,
            ),
            (vec![("TERM", "xterm-kitty")], LEVEL_TRUECOLOR),
            (vec![("TERM", "xterm-ghostty")], LEVEL_TRUECOLOR),
            (vec![("TERM", "wezterm")], LEVEL_TRUECOLOR),
            (vec![("TERM", "xterm-256color")], LEVEL_256),
            (vec![("TERM", "XTERM-256COLOR")], LEVEL_256),
            (vec![("TERM", "xterm-256")], LEVEL_256),
            (vec![("TERM", "screen")], 1),
            (vec![("TERM", "vt100")], 1),
            (vec![("TERM", "cygwin")], 1),
            (vec![("TERM", "linux")], 1),
            (vec![("COLORTERM", "1")], 1),
            (vec![], LEVEL_NONE),
        ] {
            assert_eq!(tty(&pairs, &[]), expected, "{pairs:?}");
        }
    }

    #[test]
    fn term_program_versions_map_to_the_levels_the_detector_documents() {
        assert_eq!(
            tty(
                &[
                    ("TERM_PROGRAM", "iTerm.app"),
                    ("TERM_PROGRAM_VERSION", "3.1.0")
                ],
                &[]
            ),
            LEVEL_TRUECOLOR
        );
        assert_eq!(
            tty(
                &[
                    ("TERM_PROGRAM", "iTerm.app"),
                    ("TERM_PROGRAM_VERSION", "2.9.0")
                ],
                &[]
            ),
            LEVEL_256
        );
        // An unset version is NaN, and `NaN >= 3` is false.
        assert_eq!(tty(&[("TERM_PROGRAM", "iTerm.app")], &[]), LEVEL_256);
        assert_eq!(tty(&[("TERM_PROGRAM", "Apple_Terminal")], &[]), LEVEL_256);
    }

    #[test]
    fn ci_vendors_are_checked_above_term_and_return_min_not_the_term_level() {
        assert_eq!(
            tty(&[("CI", ""), ("GITHUB_ACTIONS", "")], &[]),
            LEVEL_TRUECOLOR
        );
        assert_eq!(tty(&[("CI", ""), ("TRAVIS", "")], &[]), 1);
        assert_eq!(
            tty(
                &[
                    ("CI", ""),
                    ("CI_NAME", "codeship"),
                    ("TERM", "xterm-256color")
                ],
                &[]
            ),
            1
        );
        // A CI this table does not know returns min (0), NOT the TERM regex result:
        // the subtlest branch in the file, and measured.
        assert_eq!(
            tty(&[("CI", ""), ("TERM", "xterm-256color")], &[]),
            LEVEL_NONE
        );
        // …but an explicit FORCE_COLOR survives as min.
        assert_eq!(
            tty(
                &[("CI", ""), ("FORCE_COLOR", "3"), ("TERM", "xterm-256color")],
                &[]
            ),
            LEVEL_TRUECOLOR
        );
        // Azure DevOps is checked above the pipe rule.
        assert_eq!(pipe(&[("TF_BUILD", ""), ("AGENT_NAME", "x")], &[]), 1);
    }

    #[test]
    fn teamcity_reports_color_only_for_builds_the_regex_accepts() {
        for (version, expected) in [
            ("9.1.0", 1i8),
            ("9.01.0", 1),
            ("9.10.2", 1),
            ("9.0.0", LEVEL_NONE),
            ("10.0.1", 1),
            ("2024.1", 1),
            ("8.1.2", LEVEL_NONE),
            ("9", LEVEL_NONE),
            ("", LEVEL_NONE),
            ("9.1", LEVEL_NONE),
            ("09.1.0", 1),
        ] {
            assert_eq!(
                tty(&[("TEAMCITY_VERSION", version)], &[]),
                expected,
                "{version:?}"
            );
            // Cross-check the hand matcher against nothing less authoritative than the
            // JS it replaces: the oracle file lists the same table.
            assert_eq!(teamcity_reports_color(version), expected > 0, "{version:?}");
        }
    }

    #[test]
    fn vscode_boosts_256_to_truecolor_and_tmux_clamps_truecolor_back_down() {
        assert_eq!(
            tty(
                &[("TERM_PROGRAM", "vscode"), ("TERM", "xterm-256color")],
                &[]
            ),
            LEVEL_TRUECOLOR
        );
        assert_eq!(
            tty(&[("TERM", "xterm-kitty"), ("TMUX", "/tmp/t.1")], &[]),
            LEVEL_256
        );
        // Boost-then-clamp, the order colorize.ts says matters.
        assert_eq!(
            tty(
                &[
                    ("TERM_PROGRAM", "vscode"),
                    ("TERM", "xterm-256color"),
                    ("TMUX", "/tmp/t.1")
                ],
                &[]
            ),
            LEVEL_256
        );
        // The escape hatch is TRUTHY-gated, so an empty value does not skip the clamp.
        assert_eq!(
            tty(
                &[
                    ("TERM", "xterm-kitty"),
                    ("TMUX", "/tmp/t.1"),
                    ("CLAUDE_CODE_TMUX_TRUECOLOR", "")
                ],
                &[]
            ),
            LEVEL_256
        );
        assert_eq!(
            tty(
                &[
                    ("TERM", "xterm-kitty"),
                    ("TMUX", "/tmp/t.1"),
                    ("CLAUDE_CODE_TMUX_TRUECOLOR", "1")
                ],
                &[]
            ),
            LEVEL_TRUECOLOR
        );
        // The clamp must not resurrect a terminal that got 0: this is why the
        // adjustments are applied outside the detector's early returns.
        assert_eq!(
            tty(&[("TERM", "dumb"), ("TMUX", "/tmp/t.1")], &[]),
            LEVEL_NONE
        );
    }

    #[test]
    fn the_win32_branch_short_circuits_everything_below_it() {
        // On Windows the detector returns from its build check, so TERM/COLORTERM are
        // ignored — measured with process.platform overridden, since this box's own
        // build would otherwise mask the whole ladder.
        for (release, expected) in [
            ("10.0.10585", 1i8),
            ("10.0.10586", LEVEL_256),
            ("10.0.14930", LEVEL_256),
            ("10.0.14931", LEVEL_TRUECOLOR),
            ("10.0.26100", LEVEL_TRUECOLOR),
            ("6.1.7601", 1),
        ] {
            assert_eq!(
                level_for(
                    &env(&[("TERM", "xterm-256color")]),
                    &argv(&[]),
                    true,
                    "win32",
                    release
                ),
                expected,
                "os.release {release}"
            );
        }
        // …and an unparseable release falls to 1 rather than panicking.
        assert_eq!(level_for(&env(&[]), &argv(&[]), true, "win32", "bogus"), 1);
    }

    #[test]
    fn level_zero_strips_every_block_kind_the_renderer_can_emit() {
        // The renderer reaches the terminal through `ui::lines`, which encodes each
        // cell with this function, so covering the style shapes covers the blocks:
        // prose (bold), quote bar / gutter (dim), table border and status (named),
        // diff (rgb), tool status (indexed). Colour and the non-visibility
        // attributes are silent at level 0.
        let styles = [
            Style::default(),
            Style::default().fg(Color::Cyan),
            Style::default().fg(Color::Rgb(215, 119, 87)),
            Style::default().fg(Color::Indexed(174)),
            Style::default().add_modifier(Modifier::BOLD | Modifier::DIM),
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC | Modifier::CROSSED_OUT),
        ];
        for style in styles {
            assert_eq!(
                encode(LEVEL_NONE, style),
                None,
                "{style:?} at level 0 must be silent"
            );
        }
        // A negative level is refused the same way for colour and non-visibility
        // attributes, because chalk gates on `level <= 0`.
        assert_eq!(encode(-1, Style::default().fg(Color::Red)), None);
        assert_eq!(
            encode(-1, Style::default().add_modifier(Modifier::BOLD)),
            None
        );
    }

    /// The level-0 accessibility overlay: a monochrome terminal still gets the two
    /// attributes that can carry selection, search hits and dialog focus. The
    /// measured chalk level-0 bytes for bold/dim stay silent, so this does not
    /// change the `colour_bytes_oracle` rows.
    #[test]
    fn level_zero_keeps_only_visibility_attributes() {
        assert_eq!(
            encode(
                LEVEL_NONE,
                Style::default().add_modifier(Modifier::UNDERLINED)
            )
            .as_deref(),
            Some("\u{1b}[4m")
        );
        assert_eq!(
            encode(
                LEVEL_NONE,
                Style::default().add_modifier(Modifier::REVERSED)
            )
            .as_deref(),
            Some("\u{1b}[7m")
        );
        // Both, in table order, with no colour bytes mixed in.
        assert_eq!(
            encode(
                LEVEL_NONE,
                Style::default()
                    .fg(Color::Rgb(215, 119, 87))
                    .bg(Color::Rgb(0, 0, 0))
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED | Modifier::REVERSED)
            )
            .as_deref(),
            Some("\u{1b}[4;7m")
        );
        // The selection overlay's `Background` arm clears `add_modifier` REVERSED
        // and records it in `sub_modifier`; the solid background is unusable at
        // level 0, so that marker is what restores inverse.
        let mut selected = Style::default().bg(Color::Rgb(38, 79, 120));
        selected.sub_modifier |= Modifier::REVERSED;
        assert_eq!(encode(LEVEL_NONE, selected).as_deref(), Some("\u{1b}[7m"));
        // No selection marker, no overlay: a bare background is silent.
        assert_eq!(
            encode(LEVEL_NONE, Style::default().bg(Color::Rgb(38, 79, 120))),
            None
        );
    }

    /// Non-visibility attributes at level 0 match the captured chalk bytes, which
    /// is the oracle this change must not disturb.
    #[test]
    fn level_zero_bold_and_dim_match_the_bytes_oracle() {
        for modifier in [
            Modifier::BOLD,
            Modifier::DIM,
            Modifier::ITALIC,
            Modifier::CROSSED_OUT,
            Modifier::BOLD | Modifier::DIM,
        ] {
            assert_eq!(
                encode(LEVEL_NONE, Style::default().add_modifier(modifier)),
                None,
                "{modifier:?}"
            );
        }
    }

    #[test]
    fn truecolor_rgb_downgrades_to_256_then_basic_exactly_as_ansi_styles_does() {
        let orange = Style::default().fg(Color::Rgb(215, 119, 87));
        // Oracle rows from `tests/golden/colour_bytes_oracle.txt` (chalk.rgb/hex/ansi256/cyan
        // at level 1, 2, 3).
        assert_eq!(
            encode(LEVEL_TRUECOLOR, orange).as_deref(),
            Some("\u{1b}[38;2;215;119;87m")
        );
        assert_eq!(
            encode(LEVEL_256, orange).as_deref(),
            Some("\u{1b}[38;5;174m")
        );
        // Level 1 is a BARE code, not `38;5;31` — the `ansi` wrapper is wrapAnsi16(0).
        assert_eq!(encode(LEVEL_BASIC, orange).as_deref(), Some("\u{1b}[31m"));
    }

    #[test]
    fn indexed_and_named_colours_pass_through_at_every_nonzero_level() {
        // chalk's `usedModels` is ['rgb','hex','ansi256'], so an Indexed cell is NOT
        // downgraded at level 1 — the asymmetry a "sensible" implementation would get
        // wrong. Measured: colorize('X','ansi256(174)') at level 1 → 38;5;174.
        for level in [LEVEL_BASIC, LEVEL_256, LEVEL_TRUECOLOR] {
            assert_eq!(
                encode(level, Style::default().fg(Color::Indexed(174))).as_deref(),
                Some("\u{1b}[38;5;174m")
            );
            assert_eq!(
                encode(level, Style::default().fg(Color::LightBlue)).as_deref(),
                Some("\u{1b}[94m")
            );
            assert_eq!(
                encode(level, Style::default().fg(Color::Cyan)).as_deref(),
                Some("\u{1b}[36m")
            );
        }
    }

    #[test]
    fn modifiers_lead_the_sequence_and_a_bare_style_emits_nothing() {
        assert_eq!(
            encode(
                LEVEL_TRUECOLOR,
                Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            )
            .as_deref(),
            Some("\u{1b}[1;4m")
        );
        assert_eq!(encode(LEVEL_TRUECOLOR, Style::default()), None);
        assert_eq!(
            encode(LEVEL_TRUECOLOR, Style::default().fg(Color::Reset)),
            None
        );
        assert_eq!(
            encode(
                LEVEL_BASIC,
                Style::default()
                    .fg(Color::Rgb(215, 119, 87))
                    .add_modifier(Modifier::BOLD)
            )
            .as_deref(),
            Some("\u{1b}[1;31m")
        );
    }

    #[test]
    fn rgb_to_ansi256_matches_the_vendored_arithmetic() {
        for ((red, green, blue), expected) in [
            ((215, 119, 87), 174u8),
            ((1, 2, 3), 16),
            ((240, 240, 240), 255),
            ((255, 255, 255), 231),
            ((0, 0, 0), 16),
            ((4, 4, 4), 16),
            ((128, 128, 128), 244),
            ((255, 0, 0), 196),
            ((0, 255, 0), 46),
            ((0, 0, 255), 21),
            ((255, 255, 0), 226),
            ((0, 255, 255), 51),
            ((200, 100, 50), 173),
        ] {
            assert_eq!(
                rgb_to_ansi256(red, green, blue),
                expected,
                "rgb({red},{green},{blue})"
            );
        }
    }

    #[test]
    fn rgb_to_ansi_matches_the_vendored_arithmetic() {
        for ((red, green, blue), expected) in [
            ((215, 119, 87), 31u8),
            ((1, 2, 3), 30),
            ((240, 240, 240), 37),
            ((255, 255, 255), 97),
            ((0, 0, 0), 30),
            ((128, 128, 128), 37),
            ((255, 0, 0), 91),
            ((0, 255, 0), 92),
            ((0, 0, 255), 94),
            ((255, 255, 0), 93),
            ((0, 255, 255), 96),
        ] {
            assert_eq!(
                rgb_to_ansi(red, green, blue),
                expected,
                "rgb({red},{green},{blue})"
            );
        }
    }

    #[test]
    fn the_first_sixteen_palette_codes_keep_their_basic_colours() {
        assert_eq!(ansi256_to_ansi(1), 31);
        assert_eq!(ansi256_to_ansi(7), 37);
        assert_eq!(ansi256_to_ansi(8), 90);
        assert_eq!(ansi256_to_ansi(15), 97);
    }

    #[test]
    fn js_int_parsing_follows_parseint_not_str_parse() {
        assert!(js_parse_int_10("abc").is_nan());
        assert!(js_parse_int_10("+abc").is_nan());
        assert_eq!(js_parse_int_10("2abc"), 2.0);
        assert_eq!(js_parse_int_10("0.5"), 0.0);
        assert_eq!(js_parse_int_10("-1"), -1.0);
        assert_eq!(js_parse_int_10("+0"), 0.0);
        assert_eq!(js_parse_int_10("+2abc"), 2.0);
        assert_eq!(js_parse_int_10("\u{feff}+2abc"), 2.0);
        assert!(js_parse_int_10("\u{0085}2").is_nan());
        // `is_nan`, not `assert_eq!(…, f64::NAN)`: NaN is not equal to itself, so the
        // latter can never pass. (This was a real failure in the salvaged draft, which
        // had never been compiled — see the commit that wired it.)
        assert!(js_parse_int_10("").is_nan());
    }

    #[test]
    fn has_flag_matches_whole_elements_until_the_double_dash() {
        let spoken = argv(&["-p", "--no-color", "prompt"]);
        assert!(has_flag("no-color", &spoken));
        assert!(
            !has_flag("color", &spoken),
            "a prefix must not count as the flag"
        );
        let after = argv(&["--", "--no-color"]);
        assert!(!has_flag("no-color", &after));
        assert_eq!(
            after.iter().position(|a| a == "--"),
            Some(0),
            "the terminator must be the FIRST --"
        );
    }
}
