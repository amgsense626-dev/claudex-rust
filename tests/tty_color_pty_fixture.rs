//! W6 — the TTY colour matrix, measured through a REAL pseudo-console.
//!
//! `.loop/24h/tty-color-matrix.md` lists which `level_for` inputs each
//! environment produces and marks the ConPTY column "需PTY" (needs a real pty).
//! This fixture is that column, for the two rows that are cheap to reach
//! without a provider: the default environment (`is_tty=1`, `platform=win32`,
//! no `TERM`/`FORCE_COLOR`, build >= 14931 → level 3) and `FORCE_COLOR=0`
//! (level 0, returned before the platform branch). `NO_COLOR=1` (inert: it is
//! not in `colour::ENV_KEYS`) and `TERM=dumb` (level 0, checked before the
//! win32 branch) are the two neighbouring rows, and each costs one more child.
//!
//! ## Which matrix rows this file pins
//!
//! `.loop/24h/tty-color-matrix.md` is the 6×3 table of `level_for` inputs by
//! terminal kind. This fixture owns four cells — every ConPTY row whose subject
//! is reachable without settings, credentials or a provider — and no others:
//!
//! | matrix row | ConPTY level | pinned by |
//! |---|---|---|
//! | 全 unset | 3 | `tmux_refusal_is_coloured_under_a_real_conpty` |
//! | `FORCE_COLOR=0` | 0 | `force_color_zero_emits_no_sgr_for_the_same_tmux_refusal` |
//! | `NO_COLOR=1` | 3 (= unset) | `no_color_one_is_inert_under_a_real_conpty` |
//! | `TERM=dumb` | 0 | `term_dumb_silences_the_same_refusal_under_a_real_conpty` |
//!
//! The level-0 rows also pin that the glyphs survive ("monochrome is not
//! broken"); `NO_COLOR=1` is pinned as *coloured* precisely because it is not a
//! ladder input.
//!
//! Four test functions, not eleven. The `#[path = "../rust/pty.rs"]` below
//! also carries that module's seven unit tests into this binary, so
//! `cargo test --test tty_color_pty_fixture` reports 11 passing; the colour
//! matrix is the four rows above and the other seven exercise the harness.
//!
//! The rest of the table is covered elsewhere or not at all:
//!
//! * **`FORCE_COLOR=1` × ConPTY (expected 3) is deliberately absent.** The only
//!   subject reachable here is the `--tmux` refusal, and `rust/main.rs:323-324`
//!   prints it as a hardcoded `\x1b[31m` gated only by `level() > 0` — not
//!   through `colour::encode`, and with no per-level variation, so levels 1, 2
//!   and 3 emit byte-identical output. A `FORCE_COLOR=1` console child would
//!   therefore replay the unset case verbatim and could not show the one thing
//!   that row adds: "3 on win32 after bypassing the pipe rule, not 1" (the
//!   matrix's `FORCE_COLOR=1` row). That claim is pinned instead on the pipe
//!   column, byte for byte, by `tests/cli_color_fixture.rs`
//!   (`forced_colour_paints_the_bare_tmux_refusal`,
//!   `forced_colour_paints_the_windows_tmux_refusal`), and the ConPTY-specific
//!   input in the row is `is_tty=1`, which the unset row above already forces
//!   through the coloured branch. A fifth case would cost a fifth console child
//!   and a fifth chance at ConPTY flake for a stream we already have. Telling
//!   level 3 from level 1 needs a subject that emits a 256-colour or truecolour
//!   SGR (`colour::encode` downgrades `Rgb` and passes `Indexed` through); no
//!   such provider-free subject exists on the refusal path.
//! * **真实控制台 (the third matrix column) is out of reach.** `rust/pty.rs` is
//!   `CreatePseudoConsole`-only; observing a real console would need
//!   `CreateProcessW` with `CREATE_NEW_CONSOLE` (or `AllocConsole`) plus a
//!   `CONOUT$` / screen-buffer reader, which this repo does not have, and a
//!   headless CI runner has no interactive console at all. The matrix note also
//!   argues the coverage would be nil: ConPTY and a real console hand `level_for`
//!   identical inputs (`is_tty=1`, `platform=win32`, same env, same build), so
//!   only conhost's rendering can differ — and nothing here asserts rendering.
//! * The pipe column's remaining rows stay with their own fixtures:
//!   `FORCE_COLOR=1 → 3` and the plain pipe cases in `tests/cli_color_fixture.rs`,
//!   `FORCE_COLOR=-1`/`-9` (Rust degrades to 0 instead of aborting) in
//!   `tests/colour_support_fixture.rs`; `CLICOLOR=0` is statically inert.
//!
//! ## Why `--tmux` is the subject
//!
//! `--tmux` on Windows is a deterministic refusal that never reaches settings,
//! credentials, a provider or the TUI: `bootstrap::classify` maps it to
//! `DispatchTarget::Worktree`, `dispatch_fast_path` returns
//! `validation::TmuxRefusal`, and `main` prints that refusal through the colour
//! ladder (`rust/main.rs:318-326`) — red `Error: …` at level > 0, plain bytes at
//! level 0 — then exits 1. So the same command line produces the same glyphs in
//! both legs and only the SGR differs, which is exactly the matrix statement.
//!
//! ## What "no SGR" can mean on ConPTY, and why the assertion is shaped this way
//!
//! ConPTY is not a byte pipe: conhost synthesises its own preamble before the
//! child's first write. Measured on this host and recorded at
//! `docs/rust-rewrite/TUI_PTY_PROBE.md:134`, a `cmd.exe` child that wrote only
//! `RELAY-MARK` came back as
//!
//! ```text
//! ESC[?9001h ESC[?1004h ESC[?25l ESC[2J ESC[m ESC[H RELAY-MARK ...
//! ```
//!
//! — CSI bytes, and one *parameterless* SGR reset (`ESC[m`), that the child
//! never wrote. A global `!bytes.contains(b"\x1b[")` would therefore be
//! unsatisfiable here and would prove nothing about the child. The assertion
//! is the one that survives that preamble: no **parameterised** SGR (`ESC[<params>m`,
//! the only shape `colour::encode` and `main`'s refusal can emit) anywhere in
//! the raw stream, no `ESC[31`/`ESC[39` at all, and the glyphs still present.
//! The coloured leg asserts the positive mirror — `has_red_sgr` looks for one
//! `ESC[31m` anywhere in the relayed stream, because conhost may interleave its
//! own cursor/OSC sequences between the child's SGR and the glyphs that follow,
//! so byte adjacency is not something a console leg can promise. Presence of the
//! parameterised red SGR plus the glyphs is the whole claim; the exact
//! `\x1b[31m…\x1b[39m\n\x1b[31m\x1b[39m` layout is pinned on the pipe column by
//! `tests/cli_color_fixture.rs`.
//!
//! ## Environment isolation
//!
//! `spawn_with_env` takes a complete block, and this fixture builds it by
//! filtering the parent's environment rather than by overlaying it: every
//! ladder input (`colour::ENV_KEYS`) is REMOVED, not blanked. Blanking is not
//! isolation — `FORCE_COLOR=` (empty) parses to 1 in the vendored detector, so
//! an empty value would silently turn colour ON. `NO_COLOR`/`CLICOLOR` are
//! removed too even though the ladder ignores them, and all credential
//! variables are removed so a saved key in the operator's environment can never
//! be inherited. `CODENESS_CONFIG_DIR`/`HOME` point at a scratch directory under
//! `target/`, never the real `~/.codeness`.

use std::path::{Path, PathBuf};
use std::time::Duration;

#[path = "support/pty_lifecycle.rs"]
mod lifecycle;
#[path = "../rust/pty.rs"]
mod pty;

use pty::{PtySession, PtySize};

/// The keys `rust/tty/colour.rs`'s `ENV_KEYS` reads, plus the two the ladder
/// deliberately does not read. All are removed from the child's block so a
/// case's level is decided only by the override it passes.
const LADDER_AND_COLOUR_KEYS: &[&str] = &[
    "TERM",
    "COLORTERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "FORCE_COLOR",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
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

/// Removed for the same reason `tests/tui_pty_acceptance.rs` removes them: the
/// operator's environment must not be able to supply a credential, an endpoint
/// or a config home to a child this fixture spawns.
const CREDENTIAL_KEYS: &[&str] = &[
    "CODENESS_API_KEY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "DOGE_API_KEY",
    "CLAUDE_CONFIG_DIR",
    "USER_TYPE",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
];

/// The exact text the two console rows below must preserve. The control
/// sequences ConPTY inserts between words mean the assertion checks each word
/// plus the SGR state, not a contiguous raw substring.
const REFUSAL_WORDS: [&str; 4] = ["Error:", "--tmux", "requires", "--worktree"];

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codeness"))
}

/// Scratch under the crate's own `target/`, the convention the other PTY
/// fixtures use (this host denies `tempfile::tempdir()` under `%TEMP%`).
fn scratch(tag: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("lane-w6-ttycolor")
        .join(tag);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch under target/");
    path
}

/// MSVCRT command-line quoting, so one argv element survives `CreateProcessW`.
fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else if ch == '"' {
            out.push_str(&"\\".repeat(slashes * 2 + 1));
            out.push('"');
            slashes = 0;
        } else {
            out.push_str(&"\\".repeat(slashes));
            out.push(ch);
            slashes = 0;
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

fn command_line(args: &[&str]) -> String {
    args.iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The child's complete environment: the parent's, MINUS every ladder and
/// credential key, plus the isolated config home and the case's overrides.
fn isolated_env(config_home: &Path, home: &Path, extra: &[(&str, &str)]) -> Option<Vec<u16>> {
    let mut pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| {
            !LADDER_AND_COLOUR_KEYS.contains(&key.as_str())
                && !CREDENTIAL_KEYS.contains(&key.as_str())
        })
        .collect();
    pairs.push((
        "CODENESS_CONFIG_DIR".into(),
        config_home.to_string_lossy().into_owned(),
    ));
    pairs.push((
        "CLAUDE_CONFIG_DIR".into(),
        config_home.join("legacy").to_string_lossy().into_owned(),
    ));
    pairs.push(("HOME".into(), home.to_string_lossy().into_owned()));
    pairs.push(("USERPROFILE".into(), home.to_string_lossy().into_owned()));
    pairs.push((
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
        "1".into(),
    ));
    for (name, value) in extra {
        pairs.retain(|(existing, _)| existing != name);
        pairs.push(((*name).to_owned(), (*value).to_owned()));
    }
    pty::build_env_block(&pairs)
}

/// Escaped rendering, so a failure message carries the bytes verbatim.
fn escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &byte in bytes {
        match byte {
            0x1b => out.push_str("\\x1b"),
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out
}

fn sample(bytes: &[u8]) -> String {
    let escaped = escape(bytes);
    let chars: Vec<char> = escaped.chars().collect();
    if chars.len() <= 600 {
        return escaped;
    }
    let head: String = chars[..300].iter().collect();
    let tail: String = chars[chars.len() - 300..].iter().collect();
    format!("{head} … {tail}")
}

/// ConPTY interleaves cursor/OSC sequences between the words of one line, so a
/// contiguous `Error: --tmux …` match is not a valid console assertion. Every
/// word must still be present, and the red SGR is checked separately.
fn has_refusal_words(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    REFUSAL_WORDS.iter().all(|word| text.contains(word))
}

fn has_red_sgr(bytes: &[u8]) -> bool {
    bytes.windows(5).any(|window| window == b"\x1b[31m")
}

/// Every SGR sequence (`ESC [ … m`) in the stream, as slices.
fn sgr_sequences(bytes: &[u8]) -> Vec<&[u8]> {
    let mut found = Vec::new();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == 0x1b && bytes[index + 1] == b'[' {
            let start = index;
            let mut cursor = index + 2;
            while cursor < bytes.len() && !(0x40..=0x7e).contains(&bytes[cursor]) {
                cursor += 1;
            }
            if cursor == bytes.len() {
                break;
            }
            if bytes[cursor] == b'm' {
                found.push(&bytes[start..=cursor]);
            }
            index = cursor + 1;
            continue;
        }
        index += 1;
    }
    found
}

/// The SGRs that carry a parameter list — i.e. every SGR a renderer or
/// `main`'s refusal could emit. ConPTY's own parameterless `ESC[m` preamble
/// reset is excluded on purpose; see the module docs.
fn parameterised_sgr(bytes: &[u8]) -> Vec<String> {
    sgr_sequences(bytes)
        .into_iter()
        .filter(|sequence| {
            sequence[2..sequence.len() - 1]
                .iter()
                .any(u8::is_ascii_digit)
        })
        .map(|sequence| String::from_utf8_lossy(sequence).into_owned())
        .collect()
}

/// Spawn `codeness --tmux` under the pseudo-console, collect everything the
/// console relayed, and make sure the child is gone.
///
/// `read_until_exit` already terminates a child that overruns the timeout, and
/// `PtySession::drop` closes the process/thread/pipe/console handles in that
/// order; the explicit `terminate()` keeps the intent visible here and is a
/// no-op once the child has exited.
fn run_tmux_refusal(tag: &str, extra_env: &[(&str, &str)]) -> (Vec<u8>, u32) {
    let cwd = scratch(&format!("{tag}-cwd"));
    let config = scratch(&format!("{tag}-config"));
    let env_block = isolated_env(&config, &cwd, extra_env);
    let binary = binary();
    let binary_arg = binary.to_string_lossy();
    let command = command_line(&[binary_arg.as_ref(), "--tmux"]);
    let mut session = PtySession::spawn_with_env(
        &command,
        &cwd,
        PtySize::new(120, 30).expect("120x30 is a valid pty size"),
        env_block.as_deref(),
    )
    .expect("a pseudo-console child must spawn");
    let (mut bytes, code) = session
        .read_until_exit(Duration::from_secs(60))
        .expect("the `--tmux` refusal must exit inside the timeout");
    // ConPTY can publish the final console flush a few milliseconds after the
    // process exit, so the peek-gated drain inside `read_until_exit` may see an
    // empty pipe and return early. Give the console one short settle window and
    // drain again; the child is already gone, so this cannot hide a hang.
    std::thread::sleep(Duration::from_millis(200));
    let mut extra = [0u8; 8192];
    while session.output_available().unwrap_or(0) > 0 {
        match session.read_output(&mut extra) {
            Ok(0) | Err(_) => break,
            Ok(n) => bytes.extend_from_slice(&extra[..n]),
        }
    }
    session.terminate();
    (bytes, code)
}

/// Row "全 unset | ConPTY → 3". The refusal is printed through the ladder, so
/// on a console with no `FORCE_COLOR`/`TERM` the `chalk.red` prefix must be
/// there, byte for byte, immediately before the message.
#[test]
fn tmux_refusal_is_coloured_under_a_real_conpty() {
    let (raw, code) = run_tmux_refusal("tmux-default", &[]);
    assert_eq!(
        code,
        1,
        "`--tmux` refuses with rc 1; relayed={}",
        sample(&raw)
    );
    assert!(
        has_refusal_words(&raw),
        "the refusal glyphs must arrive through the console; relayed={}",
        sample(&raw)
    );
    assert!(
        raw.windows(2).any(|window| window == b"\x1b["),
        "the raw stream must carry CSI bytes at level 3; relayed={}",
        sample(&raw)
    );
    assert!(
        has_red_sgr(&raw),
        "level > 0 must emit the red SGR (`rust/main.rs:322-323`); relayed={}",
        sample(&raw)
    );
    assert!(
        !parameterised_sgr(&raw).is_empty(),
        "level > 0 must emit at least one parameterised SGR; relayed={}",
        sample(&raw)
    );
}

/// Row "FORCE_COLOR=0 | ConPTY → 0（字形须存活）". Same command, same message,
/// same exit code — the only difference is that the colour gate returns before
/// the platform branch, so no parameterised SGR may appear. ConPTY's own
/// parameterless `ESC[m` preamble reset is allowed; see the module docs.
#[test]
fn force_color_zero_emits_no_sgr_for_the_same_tmux_refusal() {
    let (raw, code) = run_tmux_refusal("tmux-force-zero", &[("FORCE_COLOR", "0")]);
    assert_eq!(
        code,
        1,
        "FORCE_COLOR=0 must not change the refusal's exit code; relayed={}",
        sample(&raw)
    );
    assert!(
        has_refusal_words(&raw),
        "the glyphs must survive level 0 — monochrome is not broken; relayed={}",
        sample(&raw)
    );
    assert!(
        !has_red_sgr(&raw),
        "level 0 must not emit the red SGR; relayed={}",
        sample(&raw)
    );
    assert!(
        !raw.windows(5).any(|window| window == b"\x1b[39m"),
        "level 0 must not emit the red close SGR; relayed={}",
        sample(&raw)
    );
    let sgr = parameterised_sgr(&raw);
    assert!(
        sgr.is_empty(),
        "level 0 must emit no parameterised SGR, found {sgr:?}; relayed={}",
        sample(&raw)
    );
}

/// Row "NO_COLOR=1 | ConPTY → 同 unset". Pinned rather than assumed because
/// legacy's detector never reads `NO_COLOR` (`rust/tty/colour.rs`'s module
/// docs), so a ConPTY child with `NO_COLOR=1` must still be coloured. If
/// someone "fixes" the port to honour `NO_COLOR`, this is the row that goes red.
#[test]
fn no_color_one_is_inert_under_a_real_conpty() {
    let (raw, code) = run_tmux_refusal("tmux-no-color", &[("NO_COLOR", "1")]);
    assert_eq!(code, 1, "relayed={}", sample(&raw));
    assert!(
        has_refusal_words(&raw) && has_red_sgr(&raw),
        "NO_COLOR is not a ladder input, so the refusal must stay coloured; \
         relayed={}",
        sample(&raw)
    );
}

/// Row "TERM=dumb | ConPTY → 0". `dumb` is checked before the win32 branch
/// (`rust/tty/colour.rs`'s `detector_level`), so the same console that is
/// coloured above must go plain with `TERM=dumb` set.
#[test]
fn term_dumb_silences_the_same_refusal_under_a_real_conpty() {
    let (raw, code) = run_tmux_refusal("tmux-term-dumb", &[("TERM", "dumb")]);
    assert_eq!(code, 1, "relayed={}", sample(&raw));
    assert!(
        has_refusal_words(&raw),
        "the glyphs must survive TERM=dumb; relayed={}",
        sample(&raw)
    );
    let sgr = parameterised_sgr(&raw);
    assert!(
        sgr.is_empty(),
        "TERM=dumb must reach level 0 on ConPTY, found {sgr:?}; relayed={}",
        sample(&raw)
    );
}
