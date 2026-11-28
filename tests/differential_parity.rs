//! Differential parity harness (24h lane L3): legacy TypeScript vs Rust CLI.
//!
//! # Legacy runner (read from `package.json`)
//!
//! `package.json` exposes the legacy entry points this harness mirrors:
//!
//! ```text
//! "legacy:dev":     "bun run ./src/bootstrap-entry.ts"
//! "legacy:version": "bun run ./src/bootstrap-entry.ts --version"
//! ```
//!
//! so every case is exactly
//!
//! ```text
//! bun run <repo>/src/bootstrap-entry.ts <case args>
//! ```
//!
//! The npm script runs from the repo root; this harness keeps the same command
//! shape but passes the absolute script path and runs the child from a temp cwd,
//! so the repo's `CLAUDE.md`/`.mcp.json` cannot leak into the observation.
//! `BUN_BIN` overrides the executable. Without it, PATH is scanned for
//! `bun.exe`, then for the npm shim's `node_modules\bun\bin\bun.exe` (Rust's
//! `Command` does not apply PATHEXT, so a bare `bun`/`bun.cmd` cannot spawn).
//! Measured with bun 1.4.0.
//!
//! # Rust runner
//!
//! Resolution order: `CLAUDEX_BIN`, Cargo's `CARGO_BIN_EXE_claudex`,
//! `$CARGO_TARGET_DIR/debug/claudex.exe`, then `<repo>/target/debug/claudex.exe`.
//! This workspace sets `CARGO_TARGET_DIR=E:\cargo-target`, so the build does not
//! land under the repo's `target/debug`. If no binary is found the test fails
//! with the exact mutex build command instead of skipping.
//!
//! # Isolation and normalization
//!
//! Both children get a fresh `HOME`/`USERPROFILE`, `CLAUDEX_CONFIG_DIR`,
//! `CLAUDE_CONFIG_DIR`, a temp cwd, `NO_COLOR=1`, stdin `/dev/null`, and the
//! credential variables removed. Before comparison the harness replaces the
//! pinned paths, ANSI SGR sequences, UUIDs and `NNms`/`NNs` durations with
//! placeholders. Line endings are NOT normalized: a CRLF/LF difference is a real
//! byte difference and is reported.
//!
//! # Goldens
//!
//! `tests/golden/differential/legacy_{version,help}.stdout.txt` are the exact
//! legacy oracles; the same-named `.stderr.txt` files are empty. The only
//! declared divergence lives in `known_divergences.tsv`, and reconciliation is
//! explicit: applying the row must reproduce the Rust stream byte-for-byte, or
//! the case fails. Any undeclared difference fails with expected/actual bytes.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tempfile::TempDir;

const LEGACY_ENTRY: &str = "src/bootstrap-entry.ts";
const GOLDEN_DIR: &str = "tests/golden/differential";
const BUILD_HINT: &str = "powershell -NoProfile -ExecutionPolicy Bypass -File .loop\\cargo-run.ps1 -Note L3 -Cmd 'build --bin claudex'";

#[derive(Debug, Clone)]
struct Observed {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn golden_path(name: &str) -> PathBuf {
    repo_root().join(GOLDEN_DIR).join(name)
}

fn read_golden(name: &str) -> String {
    let path = golden_path(name);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read golden {}: {error}", path.display()))
}

/// Temp roots held for the whole case. Dropping `Pins` deletes them, so every
/// test must finish the children before it ends.
struct Pins {
    home: TempDir,
    cwd: TempDir,
    config: PathBuf,
    legacy_config: PathBuf,
}

impl Pins {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("temp home");
        let cwd = tempfile::tempdir().expect("temp cwd");
        let config = home.path().join("claudex-config");
        let legacy_config = home.path().join("claude-config");
        Self {
            home,
            cwd,
            config,
            legacy_config,
        }
    }

    /// Paths that must never reach an assertion. The config roots are longer
    /// than the home root they live under, so replacing them first keeps
    /// `<TMP_HOME>/claudex-config` from collapsing into `<TMP_HOME>/claudex-config`
    /// under two different placeholders.
    fn replacements(&self) -> Vec<(String, &'static str)> {
        let mut pairs = vec![
            (self.config.display().to_string(), "<CONFIG_DIR>"),
            (
                self.legacy_config.display().to_string(),
                "<LEGACY_CONFIG_DIR>",
            ),
            (self.home.path().display().to_string(), "<TMP_HOME>"),
            (self.cwd.path().display().to_string(), "<TMP_CWD>"),
            (repo_root().display().to_string(), "<REPO>"),
        ];
        let mut out = Vec::new();
        for (path, placeholder) in pairs.drain(..) {
            for variant in path_variants(&path) {
                out.push((variant, placeholder));
            }
        }
        out.sort_by(|left, right| right.0.len().cmp(&left.0.len()));
        out
    }
}

/// Windows paths can surface raw, forward-slashed, or JSON-escaped.
fn path_variants(raw: &str) -> Vec<String> {
    let mut variants = vec![
        raw.to_string(),
        raw.replace('\\', "/"),
        raw.replace('\\', "\\\\"),
    ];
    variants.sort();
    variants.dedup();
    variants
}

fn isolate(command: &mut Command, pins: &Pins) {
    command
        .current_dir(pins.cwd.path())
        .env("HOME", pins.home.path())
        .env("USERPROFILE", pins.home.path())
        .env("CLAUDEX_CONFIG_DIR", &pins.config)
        .env("CLAUDE_CONFIG_DIR", &pins.legacy_config)
        .env("NO_COLOR", "1")
        .env_remove("CLAUDEX_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("CLAUDEX_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("NODE_ENV")
        .stdin(Stdio::null());
}

fn observed(output: std::process::Output) -> Observed {
    Observed {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Rust's `Command` does not apply PATHEXT: `Command::new("bun")` cannot start
/// npm's `bun.cmd` shim. Resolve the real executable instead. The npm shim at
/// `%APPDATA%\npm\bun.cmd` launches
/// `%APPDATA%\npm\node_modules\bun\bin\bun.exe`, which is what this finds.
fn bun_executable() -> Result<PathBuf, String> {
    if let Some(value) = env::var_os("BUN_BIN") {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "BUN_BIN points at {} but that file does not exist",
            path.display()
        ));
    }

    let path_var = env::var_os("PATH").unwrap_or_default();
    let mut batches = Vec::new();
    for directory in env::split_paths(&path_var) {
        for name in ["bun.exe", "bun.com"] {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        for name in ["bun.cmd", "bun.bat"] {
            let shim = directory.join(name);
            if !shim.is_file() {
                continue;
            }
            let installed = directory
                .join("node_modules")
                .join("bun")
                .join("bin")
                .join("bun.exe");
            if installed.is_file() {
                return Ok(installed);
            }
            batches.push(shim);
        }
    }
    if let Some(shim) = batches.into_iter().next() {
        return Ok(shim);
    }
    Err(
        "bun was not found on PATH. Install bun or set BUN_BIN to bun.exe; \
         package.json defines legacy:dev / legacy:version as \
         `bun run ./src/bootstrap-entry.ts [--version]`."
            .to_string(),
    )
}

fn is_batch_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
}

fn run_legacy(args: &[&str], pins: &Pins) -> Result<Observed, String> {
    let entry = repo_root().join(LEGACY_ENTRY);
    if !entry.is_file() {
        return Err(format!("legacy entrypoint missing: {}", entry.display()));
    }
    let bun = bun_executable()?;
    // A batch shim needs cmd.exe. Command::arg quoting is not cmd quoting, so
    // this arm is best effort; BUN_BIN should point at bun.exe when the shim
    // path contains spaces.
    let mut command = if is_batch_file(&bun) {
        let shell = env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let mut command = Command::new(shell);
        command.arg("/d").arg("/c").arg(&bun);
        command
    } else {
        Command::new(&bun)
    };
    command.arg("run").arg(&entry).args(args);
    isolate(&mut command, pins);
    let output = command.output().map_err(|error| {
        format!(
            "cannot run the legacy CLI: `{} run {} ...` failed to spawn ({error}). \
             package.json defines legacy:dev / legacy:version as \
             `bun run ./src/bootstrap-entry.ts [--version]`; install bun or set BUN_BIN.",
            bun.display(),
            entry.display()
        )
    })?;
    Ok(observed(output))
}

fn rust_binary() -> Result<PathBuf, String> {
    if let Some(value) = env::var_os("CLAUDEX_BIN") {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "CLAUDEX_BIN points at {} but that file does not exist",
            path.display()
        ));
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(built) = option_env!("CARGO_BIN_EXE_claudex") {
        candidates.push(PathBuf::from(built));
    }
    if let Some(target) = env::var_os("CARGO_TARGET_DIR") {
        candidates.push(PathBuf::from(&target).join("debug").join("claudex.exe"));
        candidates.push(PathBuf::from(&target).join("debug").join("claudex"));
    }
    let repo = repo_root();
    candidates.push(repo.join("target").join("debug").join("claudex.exe"));
    candidates.push(repo.join("target").join("debug").join("claudex"));

    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    Err(format!(
        "no claudex binary found (tried {}). Build once through the mutex:\n  {BUILD_HINT}",
        candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn run_rust(args: &[&str], pins: &Pins) -> Result<Observed, String> {
    let binary = rust_binary()?;
    let mut command = Command::new(&binary);
    command.args(args);
    isolate(&mut command, pins);
    let output = command
        .output()
        .map_err(|error| format!("cannot spawn {}: {error}", binary.display()))?;
    Ok(observed(output))
}

fn normalize(text: &str, pins: &Pins) -> String {
    let mut normalized = text.to_string();
    for (path, placeholder) in pins.replacements() {
        normalized = normalized.replace(&path, placeholder);
    }
    let normalized = strip_ansi(&normalized);
    let normalized = replace_uuids(&normalized);
    replace_durations(&normalized)
}

fn strip_ansi(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b && index + 1 < bytes.len() && bytes[index + 1] == b'[' {
            let mut end = index + 2;
            while end < bytes.len() && !(0x40..=0x7e).contains(&bytes[end]) {
                end += 1;
            }
            if end < bytes.len() {
                index = end + 1;
                continue;
            }
        }
        let character = text[index..].chars().next().expect("char boundary");
        out.push(character);
        index += character.len_utf8();
    }
    out
}

fn replace_uuids(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if index + 36 <= bytes.len() {
            let candidate = &bytes[index..index + 36];
            let shaped = (0..36).all(|offset| match offset {
                8 | 13 | 18 | 23 => candidate[offset] == b'-',
                _ => candidate[offset].is_ascii_hexdigit(),
            });
            if shaped {
                out.push_str("<UUID>");
                index += 36;
                continue;
            }
        }
        let character = text[index..].chars().next().expect("char boundary");
        out.push(character);
        index += character.len_utf8();
    }
    out
}

fn replace_durations(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        let boundary = index == 0 || !is_word_character(characters[index - 1]);
        if character.is_ascii_digit() && boundary {
            let mut end = index;
            while end < characters.len() && characters[end].is_ascii_digit() {
                end += 1;
            }
            if end + 1 < characters.len()
                && characters[end] == '.'
                && characters[end + 1].is_ascii_digit()
            {
                end += 1;
                while end < characters.len() && characters[end].is_ascii_digit() {
                    end += 1;
                }
            }
            let unit_len = if end + 1 < characters.len()
                && characters[end] == 'm'
                && characters[end + 1] == 's'
            {
                2
            } else if end < characters.len() && characters[end] == 's' {
                1
            } else {
                0
            };
            let unit_end = end + unit_len;
            if unit_len > 0
                && (unit_end == characters.len() || !is_word_character(characters[unit_end]))
            {
                out.push_str("<DURATION>");
                index = unit_end;
                continue;
            }
        }
        out.push(character);
        index += 1;
    }
    out
}

fn is_word_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

#[derive(Debug, Clone)]
struct Divergence {
    case: String,
    stream: String,
    legacy: String,
    rust: String,
    reason: String,
}

fn load_divergences() -> Vec<Divergence> {
    let path = golden_path("known_divergences.tsv");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(
            fields.len(),
            5,
            "{}:{}: expected 5 tab-separated fields (case, stream, legacy, rust, reason), got {}",
            path.display(),
            index + 1,
            fields.len()
        );
        rows.push(Divergence {
            case: fields[0].to_string(),
            stream: fields[1].to_string(),
            legacy: fields[2].to_string(),
            rust: fields[3].to_string(),
            reason: fields[4].to_string(),
        });
    }
    rows
}

/// Apply every declared row for this case/stream and return the resulting
/// expectation. No rows for a mismatching case is an error, never a pass.
fn reconciled_expectation(
    case: &str,
    stream: &str,
    legacy: &str,
    table: &[Divergence],
) -> Result<String, String> {
    let rows: Vec<&Divergence> = table
        .iter()
        .filter(|row| row.case == case && row.stream == stream)
        .collect();
    if rows.is_empty() {
        return Err(format!(
            "no divergence row is documented for {case}/{stream}"
        ));
    }
    let mut expected = legacy.to_string();
    for row in rows {
        if !expected.contains(&row.legacy) {
            return Err(format!(
                "stale divergence row for {case}/{stream}: legacy bytes no longer contain \
                 {:?} ({})",
                row.legacy, row.reason
            ));
        }
        expected = expected.replace(&row.legacy, &row.rust);
    }
    Ok(expected)
}

fn assert_stream(case: &str, stream: &str, legacy: &str, rust: &str) {
    if legacy == rust {
        return;
    }
    let table = load_divergences();
    match reconciled_expectation(case, stream, legacy, &table) {
        Ok(expected) if expected == rust => {}
        Ok(expected) => {
            panic!("{}", describe_mismatch(case, stream, &expected, rust));
        }
        Err(reason) => {
            panic!(
                "{reason}\n{}",
                describe_mismatch(case, stream, legacy, rust)
            );
        }
    }
}

fn describe_mismatch(case: &str, stream: &str, expected: &str, actual: &str) -> String {
    let mut message = format!(
        "differential mismatch for {case}/{stream}: expected {} bytes, got {} bytes\n",
        expected.len(),
        actual.len()
    );
    let expected_lines: Vec<&str> = expected.split('\n').collect();
    let actual_lines: Vec<&str> = actual.split('\n').collect();
    let mut shown = 0;
    for index in 0..expected_lines.len().max(actual_lines.len()) {
        let left = expected_lines.get(index).copied();
        let right = actual_lines.get(index).copied();
        if left != right {
            message.push_str(&format!(
                "line {}:\n  expected (legacy): {:?}\n  actual   (rust):   {:?}\n",
                index + 1,
                left.unwrap_or("<missing line>"),
                right.unwrap_or("<missing line>")
            ));
            shown += 1;
            if shown == 8 {
                message.push_str("... (further differing lines omitted)\n");
                break;
            }
        }
    }
    message.push_str(&format!(
        "expected bytes: {expected:?}\nactual bytes:   {actual:?}\n"
    ));
    message
}

fn skip(test: &str, reason: &str) {
    // Rust has no native skip. Returning keeps the suite green for a machine
    // without bun, and the reason is visible with `--nocapture`; the lane
    // report records every skip instead of counting it as a parity pass.
    eprintln!("SKIP {test}: {reason}");
}

#[test]
fn legacy_version_matches_golden() {
    let pins = Pins::new();
    let observed = match run_legacy(&["--version"], &pins) {
        Ok(observed) => observed,
        Err(reason) => return skip("legacy_version_matches_golden", &reason),
    };
    assert_eq!(
        observed.code,
        Some(0),
        "legacy --version exit code; stderr {:?}",
        observed.stderr
    );
    assert_stream(
        "version/golden",
        "stdout",
        &read_golden("legacy_version.stdout.txt"),
        &normalize(&observed.stdout, &pins),
    );
    assert_stream(
        "version/golden",
        "stderr",
        &read_golden("legacy_version.stderr.txt"),
        &normalize(&observed.stderr, &pins),
    );
}

#[test]
fn legacy_help_matches_golden() {
    let pins = Pins::new();
    let observed = match run_legacy(&["--help"], &pins) {
        Ok(observed) => observed,
        Err(reason) => return skip("legacy_help_matches_golden", &reason),
    };
    assert_eq!(
        observed.code,
        Some(0),
        "legacy --help exit code; stderr {:?}",
        observed.stderr
    );
    assert_stream(
        "help/golden",
        "stdout",
        &read_golden("legacy_help.stdout.txt"),
        &normalize(&observed.stdout, &pins),
    );
    assert_stream(
        "help/golden",
        "stderr",
        &read_golden("legacy_help.stderr.txt"),
        &normalize(&observed.stderr, &pins),
    );
}

#[test]
fn rust_version_matches_legacy() {
    let pins = Pins::new();
    let legacy = match run_legacy(&["--version"], &pins) {
        Ok(observed) => observed,
        Err(reason) => return skip("rust_version_matches_legacy", &reason),
    };
    let rust = run_rust(&["--version"], &pins).expect("rust runner");
    assert_eq!(
        rust.code, legacy.code,
        "version exit codes differ: legacy {:?}, rust {:?}",
        legacy.code, rust.code
    );
    assert_stream(
        "version",
        "stdout",
        &normalize(&legacy.stdout, &pins),
        &normalize(&rust.stdout, &pins),
    );
    assert_stream(
        "version",
        "stderr",
        &normalize(&legacy.stderr, &pins),
        &normalize(&rust.stderr, &pins),
    );
}

#[test]
fn rust_help_matches_legacy() {
    let pins = Pins::new();
    let legacy = match run_legacy(&["--help"], &pins) {
        Ok(observed) => observed,
        Err(reason) => return skip("rust_help_matches_legacy", &reason),
    };
    let rust = run_rust(&["--help"], &pins).expect("rust runner");
    assert_eq!(
        rust.code, legacy.code,
        "help exit codes differ: legacy {:?}, rust {:?}",
        legacy.code, rust.code
    );
    assert_stream(
        "help",
        "stdout",
        &normalize(&legacy.stdout, &pins),
        &normalize(&rust.stdout, &pins),
    );
    assert_stream(
        "help",
        "stderr",
        &normalize(&legacy.stderr, &pins),
        &normalize(&rust.stderr, &pins),
    );
}

#[test]
fn normalizer_scrubs_volatile_fields() {
    let pins = Pins::new();
    let home = pins.home.path().display().to_string();
    let raw = format!(
        "home={home}\nconfig={}\nuuid=123e4567-e89b-12d3-a456-426614174000\n\
         ansi=\u{1b}[31mred\u{1b}[0m\ntook 42ms and 1.5s\n",
        pins.config.display()
    );
    let normalized = normalize(&raw, &pins);
    assert!(
        !normalized.contains(&home),
        "home path survived normalization: {normalized:?}"
    );
    assert!(normalized.contains("home=<TMP_HOME>"), "{normalized:?}");
    assert!(normalized.contains("config=<CONFIG_DIR>"), "{normalized:?}");
    assert!(normalized.contains("uuid=<UUID>"), "{normalized:?}");
    assert!(normalized.contains("ansi=red"), "{normalized:?}");
    assert!(
        normalized.contains("took <DURATION> and <DURATION>"),
        "{normalized:?}"
    );
}

#[test]
fn divergence_mechanism_rejects_undeclared_or_stale_bytes() {
    let table = vec![Divergence {
        case: "help".to_string(),
        stream: "stdout".to_string(),
        legacy: "Usage: claudex-legacy".to_string(),
        rust: "Usage: claudex".to_string(),
        reason: "unit-test fixture".to_string(),
    }];
    assert_eq!(
        reconciled_expectation("help", "stdout", "Usage: claudex-legacy [options]", &table)
            .expect("declared row reconciles"),
        "Usage: claudex [options]"
    );
    // The row only reconciles the declared bytes: an unrelated change on the
    // same stream still has no documented expectation.
    assert!(
        reconciled_expectation("help", "stdout", "Usage: renamed [options]", &table).is_err(),
        "a stale row must not mask a different byte change"
    );
    // A stream/case with no row can never be reconciled.
    assert!(
        reconciled_expectation("help", "stderr", "anything", &table).is_err(),
        "an undeclared stream must fail"
    );
}
