//! Early dispatch and lifecycle bootstrap helpers.
//!
//! This module does not start services by itself. It classifies argv before
//! provider configuration, derives the Rust-native lifecycle directories, and
//! builds child invocations for a supervisor without loading the full CLI.

use std::env;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::lifecycle::{DaemonSupervisor, RemoteEndpoint, validate_lifecycle_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchTarget {
    Version,
    /// `--dump-system-prompt`: render the system prompt and exit.
    DumpSystemPrompt,
    /// `--chrome-native-host`: Chrome's native-messaging host. Bridges stdio
    /// length-prefixed frames (Chrome) to a socket server (local MCP clients),
    /// so it BINDS. See `chromeNativeHost.ts:110-235`.
    ChromeNativeHost,
    /// `--claude-in-chrome-mcp`: the in-process MCP server over stdio. Binds
    /// nothing — `mcpServer.ts:254` is a `StdioServerTransport` and the socket
    /// path is passed as CONFIG to a client, not listened on.
    ChromeMcp,
    ComputerUse,
    DaemonWorker,
    RemoteControl,
    Daemon,
    SessionUtility,
    Background,
    Template,
    EnvironmentRunner,
    SelfHostedRunner,
    Worktree,
    Update,
    Main,
}

impl DispatchTarget {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn is_long_running(self) -> bool {
        matches!(
            self,
            Self::DaemonWorker | Self::RemoteControl | Self::Daemon | Self::Background
        )
    }

    pub const fn command_name(self) -> Option<&'static str> {
        match self {
            Self::DaemonWorker => Some("daemon-worker"),
            Self::RemoteControl => Some("remote-control"),
            Self::Daemon => Some("daemon"),
            Self::Background => Some("background"),
            Self::Version
            | Self::DumpSystemPrompt
            | Self::ChromeNativeHost
            | Self::ChromeMcp
            | Self::ComputerUse
            | Self::SessionUtility
            | Self::Template
            | Self::EnvironmentRunner
            | Self::SelfHostedRunner
            | Self::Worktree
            | Self::Update
            | Self::Main => None,
        }
    }
}

/// The `--version` line printed by legacy's zero-import fast path
/// (`entrypoints/cli.tsx:40`): `${MACRO.VERSION} (CodeNess Legacy)`.
///
/// Legacy only takes that path when `--version` is the SOLE argument. With any
/// other token the request reaches commander's own `.version()` declaration
/// (`src/main.tsx:3814`), whose label is `${MACRO.VERSION} (Claude Code)`.
/// Both strings are measured; the split is the point.
pub fn version_line() -> String {
    format!("{} (CodeNess Legacy)", legacy_version())
}

/// The version line commander prints when the scan reaches the flag with other
/// arguments present (`src/main.tsx:3814`).
pub fn commander_version_line() -> String {
    format!("{} (Claude Code)", legacy_version())
}

/// The version line for `argv`, choosing legacy's fast-path spelling only for
/// the single-argument shape.
pub fn version_line_for(argv: &[String]) -> String {
    if argv.len() == 2 {
        version_line()
    } else {
        commander_version_line()
    }
}

/// `package.json`, embedded at compile time. Legacy derives its version from
/// the same file the same way — `src/bootstrapMacro.ts:1` imports it and
/// `:14` reads `pkg.legacyVersion ?? pkg.version`.
///
/// Embedding beats a literal or a `build.rs`: `package.json` is the one place
/// a release is bumped, `Cargo.toml` stays free to differ mid-migration, and
/// `include_str!` registers a real file dependency, so editing the version
/// recompiles instead of going stale.
const PACKAGE_JSON: &str = include_str!("../package.json");

/// The bare version label legacy prints, mirroring `pkg.legacyVersion ??
/// pkg.version` exactly. `package.json` — not `Cargo.toml` — is authoritative
/// here: `legacyVersion` is the field `bootstrapMacro.ts` prefers, the
/// fallback keeps the label defined if that field is dropped, and no legacy
/// path ever reads the Cargo version. Parsing the embedded text with the
/// crate's own JSON reader keeps this a faithful reading of the same file
/// rather than a second copy that can drift.
pub fn legacy_version() -> String {
    static VERSION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let pkg: serde_json::Value = serde_json::from_str(PACKAGE_JSON)
            .expect("package.json must parse; it is the source of the --version label");
        package_version(&pkg)
            .expect("package.json needs a string `legacyVersion` or `version` field")
            .to_owned()
    });
    VERSION.clone()
}

fn package_version(pkg: &serde_json::Value) -> Option<&str> {
    pkg.get("legacyVersion")
        .filter(|value| !value.is_null())
        .unwrap_or(&pkg["version"])
        .as_str()
}

/// Paths shared by daemon and background-session implementations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LifecyclePaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub lifecycle_dir: PathBuf,
    pub daemon_lease: PathBuf,
    pub background_dir: PathBuf,
}

impl LifecyclePaths {
    pub fn resolve() -> Result<Self> {
        let config_dir = crate::config::codeness_home()
            .context("cannot locate the home directory; set CODENESS_CONFIG_DIR")?;
        Self::from_config_dir(config_dir)
    }

    pub fn from_config_dir(config_dir: impl Into<PathBuf>) -> Result<Self> {
        let config_dir = config_dir.into();
        let data_dir = config_dir.join("data");
        let lifecycle_dir = data_dir.join("lifecycle");
        Ok(Self {
            config_dir,
            data_dir,
            daemon_lease: lifecycle_dir.join("daemon.lock"),
            background_dir: lifecycle_dir.join("background"),
            lifecycle_dir,
        })
    }

    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.background_dir).with_context(|| {
            format!(
                "could not create lifecycle directory {}",
                self.background_dir.display()
            )
        })?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonWorkerSpec {
    pub kind: String,
    pub args: Vec<String>,
}

impl DaemonWorkerSpec {
    pub fn parse(argv: &[String]) -> Result<Self> {
        let value = argv
            .iter()
            .skip(1)
            .find_map(|argument| argument.strip_prefix("--daemon-worker="))
            .or_else(|| {
                // `position` is relative to the iterator after `skip(1)`, so the
                // flag itself sits at `index + 1` and its value at `index + 2`.
                argv.iter()
                    .skip(1)
                    .position(|argument| argument == "--daemon-worker")
                    .and_then(|index| argv.get(index + 2).map(String::as_str))
            })
            .filter(|value| !value.trim().is_empty() && !value.starts_with('-'))
            .context("--daemon-worker requires a worker kind")?;
        validate_lifecycle_id(value)?;
        Ok(Self {
            kind: value.to_owned(),
            args: argv.iter().skip(1).cloned().collect(),
        })
    }
}

/// Construct a child command using the current executable. The caller decides
/// stdout/stderr policy and owns the resulting child handle.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn child_command(target: DispatchTarget, args: &[String]) -> Result<Command> {
    let name = target
        .command_name()
        .context("dispatch target does not have a child command")?;
    let executable = env::current_exe().context("could not locate the codeness executable")?;
    let mut command = Command::new(executable);
    if target == DispatchTarget::DaemonWorker {
        command.arg("--daemon-worker");
    } else {
        command.arg(name);
    }
    command.args(args);
    Ok(command)
}

/// Acquire the daemon lease and return a supervisor ready to own worker PIDs.
/// The caller remains responsible for its event loop and calls `shutdown` on
/// cancellation or transport failure.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn daemon_supervisor(paths: &LifecyclePaths, kind: &str) -> Result<DaemonSupervisor> {
    paths.ensure()?;
    DaemonSupervisor::acquire(&paths.daemon_lease, kind)
}

/// Validate and normalize a remote-control destination before handing it to a
/// transport owner. Authentication and network I/O intentionally stay outside
/// this bootstrap layer.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn remote_endpoint(value: Option<&str>) -> Result<Option<RemoteEndpoint>> {
    value
        .filter(|value| !value.trim().is_empty())
        .map(RemoteEndpoint::parse)
        .transpose()
}

/// Private supervisor invocation must be decoded before clap parses normal args.
/// Public callers must not accidentally treat this as a normal print request.
pub fn background_worker_args(argv: &[String]) -> Result<Option<(PathBuf, String, Vec<String>)>> {
    if argv.get(1).map(String::as_str) != Some("--lifecycle-background-worker") {
        return Ok(None);
    }
    let root = argv
        .get(2)
        .context("background worker requires a registry path")?;
    let id = argv.get(3).context("background worker requires an id")?;
    validate_lifecycle_id(id)?;
    if argv.get(4).map(String::as_str) != Some("--") {
        bail!("background worker requires -- before request arguments");
    }
    let args = argv[5..].to_vec();
    if args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--bg" | "--background" | "--lifecycle-background-worker"
        ) || arg.starts_with("--bg=")
            || arg.starts_with("--background=")
    }) {
        bail!("background worker cannot recursively launch a background request");
    }
    Ok(Some((PathBuf::from(root), id.clone(), args)))
}

/// `--dump-system-prompt` renders the system prompt and exits. Legacy gates the
/// fast path behind a build feature; here it is always classified and the CLI
/// decides whether a prompt builder is available.
pub fn dump_system_prompt_requested(argv: &[String]) -> bool {
    argv.get(1).map(String::as_str) == Some("--dump-system-prompt")
}

/// Classifies service entry points before provider configuration is loaded.
///
/// Explicit subcommands take precedence; for mixed flags the legacy order is
/// background sessions, then the runner flags, then the tmux worktree path,
/// then update. Remote control is reached only through its subcommand
/// spellings: the dash-spelled `--remote`/`--remote-control`/`--rc` are
/// commander OPTIONS (`src/main.tsx:3871-3876`), not entry points, and must
/// reach the parser. No classification starts a service.
pub fn classify(argv: &[String]) -> DispatchTarget {
    if argv.len() == 2 && matches!(argv[1].as_str(), "--version" | "-v" | "-V") {
        return DispatchTarget::Version;
    }
    // Commander exits on `--version` wherever its one-pass scan reaches it,
    // before relation-level validation. `--tmux --version` must therefore print
    // the version (rc 0) although `--tmux` alone is refused; `--model
    // --version` stays a session because the token is that option's value.
    if crate::cli_args::version_requested(argv) {
        return DispatchTarget::Version;
    }
    if dump_system_prompt_requested(argv) {
        return DispatchTarget::DumpSystemPrompt;
    }

    let first = argv.get(1).map(String::as_str);
    match first {
        Some("--chrome-native-host") => {
            return DispatchTarget::ChromeNativeHost;
        }
        Some("--claude-in-chrome-mcp") => {
            return DispatchTarget::ChromeMcp;
        }
        Some("--computer-use-mcp") => return DispatchTarget::ComputerUse,
        Some("--daemon-worker") => return DispatchTarget::DaemonWorker,
        Some(value) if value.starts_with("--daemon-worker=") => {
            return DispatchTarget::DaemonWorker;
        }
        Some("remote-control" | "rc" | "remote" | "sync" | "bridge")
            if argv.get(2).map(String::as_str) != Some("connect") =>
        {
            return DispatchTarget::RemoteControl;
        }
        Some("daemon") | Some("--daemon") => return DispatchTarget::Daemon,
        Some("ps" | "logs" | "attach" | "kill") => return DispatchTarget::SessionUtility,
        // The legacy template fast path covers `new`, `list`, and `reply`.
        Some("new" | "list" | "reply" | "template") => return DispatchTarget::Template,
        _ => {}
    }

    // Flag-driven fast paths, in the legacy precedence order: background
    // sessions are checked before the runner subcommands/flags and before the
    // tmux worktree path.
    if has_flag(argv, "--bg") || has_flag(argv, "--background") {
        return DispatchTarget::Background;
    }
    if first == Some("environment-runner") || has_environment_runner_flag(argv) {
        return DispatchTarget::EnvironmentRunner;
    }
    if first == Some("self-hosted-runner") || has_self_hosted_runner_flag(argv) {
        return DispatchTarget::SelfHostedRunner;
    }
    // `--tmux` is a BOOLEAN commander option (`src/main.tsx:3818`) whose help
    // text merely advertises the `--tmux=classic` spelling. The entrypoint fast
    // path (`src/entrypoints/cli.tsx:249-250`) therefore recognises exactly two
    // literals -- `--tmux`, and `--tmux=classic` -- and only next to a worktree
    // flag. Bare `--tmux=classic` never reaches that path and commander refuses
    // the whole token (`error: unknown option '--tmux=classic'`); `--tmux=<other>`
    // is unknown even WITH a worktree flag. Both must reach the parser, so they
    // are not classified here: answering them here would print
    // `--tmux requires --worktree` for a spelling legacy refuses as a flag.
    let worktree = has_worktree_flag(argv);
    if worktree && (has_tmux_flag(argv) || has_tmux_classic_flag(argv)) {
        return DispatchTarget::Worktree;
    }
    // A bare boolean `--tmux` reaches the action body's `requires --worktree`
    // refusal -- unless a valued spelling is also present, because commander
    // refuses that token during parsing, before any action body runs. Both
    // reads stop at the `--` separator: commander and clap stop parsing
    // options there, so `codeness -p -- --tmux` never sets `options.tmux`
    // (`src/main.tsx:1169-1178` reads the parsed value only) and a
    // `--tmux=<value>` operand behind the separator is never the token the
    // parser refuses. The fast-path arm above is deliberately NOT truncated:
    // `cli.tsx:249-250` scans the whole argv (measured: `--tmux --
    // --worktree`, `--tmux -- --worktree=topic` and `--worktree -- --tmux`
    // all answer the Windows text in legacy).
    let options = before_separator(argv);
    if has_tmux_flag(options) && !has_valued_tmux_flag(options) {
        return DispatchTarget::Worktree;
    }
    // The dash-spelled `--remote` is NOT a service verb. Legacy declares it as
    // an optional-value OPTION (`--remote [description]`,
    // `src/main.tsx:3871`), so `--remote hello -p hi` parses and runs the
    // print session (measured rc 0, no stdout/stderr under the dead-provider
    // stall probe) instead of reaching the remote-control host this arm used
    // to claim for the `-p` refusal. It must therefore reach the parser.
    //
    // `--remote-control`/`--rc` are likewise options, not verbs, and the
    // restored legacy build does not even declare them: its
    // `feature('BRIDGE_MODE')` gate (`src/main.tsx:3873-3876`) is false, so
    // `codeness-legacy --remote-control -p hi` answers
    // `error: unknown option '--remote-control'` rc 1. Leaving them to the
    // parser preserves that; only the bare subcommand spellings below are
    // remote-control verbs.
    if argv.len() == 2 && matches!(argv[1].as_str(), "--update" | "--upgrade") {
        return DispatchTarget::Update;
    }
    DispatchTarget::Main
}

fn has_flag(argv: &[String], flag: &str) -> bool {
    argv.iter()
        .skip(1)
        .any(|arg| arg == flag || (flag.starts_with("--") && arg.starts_with(&format!("{flag}="))))
}

/// The tokens a parser can still read as options: everything before the first
/// `--`. Commander and clap stop option parsing at the separator, so a literal
/// behind it is an operand -- `codeness -p -- --tmux` passes the prompt
/// `--tmux`, it does not set the option.
///
/// Only the action arm uses this view. `cli.tsx:249-250` is an `args.includes`
/// scan that never looks at the separator, so the fast-path arm must keep
/// reading the whole argv: truncating it would send the measured legacy shapes
/// `--tmux -- --worktree`, `--tmux -- --worktree=topic` and
/// `--worktree -- --tmux` to the parser, which runs worktree setup instead of
/// printing the Windows refusal.
fn before_separator(argv: &[String]) -> &[String] {
    let end = argv
        .iter()
        .position(|argument| argument == "--")
        .unwrap_or(argv.len());
    &argv[..end]
}

/// The boolean `--tmux` spelling (`src/main.tsx:3818`), matched EXACTLY.
///
/// `--tmux=<value>` is deliberately excluded: see [`has_tmux_classic_flag`].
/// Callers choose the view: the fast-path arm passes the whole argv (legacy's
/// position-blind scan), the action arm passes [`before_separator`].
fn has_tmux_flag(argv: &[String]) -> bool {
    argv.iter().skip(1).any(|argument| argument == "--tmux")
}

/// Legacy's second tmux spelling, `--tmux=classic` (`cli.tsx:249`), matched as
/// the literal it is. It only opens the worktree fast path next to a worktree
/// flag (`:250`); on its own it is commander's unknown option.
fn has_tmux_classic_flag(argv: &[String]) -> bool {
    argv.iter()
        .skip(1)
        .any(|argument| argument == "--tmux=classic")
}

/// Any `--tmux=<value>` spelling. `--tmux` is boolean, so commander only
/// recognises these for options that take a value (`command.js:1802-1808`) and
/// otherwise refuses the token — except for the two literals above squared with
/// a worktree flag, which never reach the parser.
fn has_valued_tmux_flag(argv: &[String]) -> bool {
    argv.iter()
        .skip(1)
        .any(|argument| argument.starts_with("--tmux="))
}

/// Legacy's worktree predicate for the tmux fast path (`cli.tsx:250`):
/// `args.includes('-w') || args.includes('--worktree') ||
/// args.some(a => a.startsWith('--worktree='))`.
///
/// The three spellings are literals on purpose — `-wtopic` is NOT one of them,
/// so `-wtopic --tmux=classic` stays on commander's unknown-option path even
/// though clap reads `-wtopic` as `--worktree topic`. `main.rs::has_worktree_flag`
/// is deliberately wider (it must answer the `Error: --tmux is not supported on
/// Windows` text for `-wtopic --tmux`, which legacy also prints from its action
/// body); only the FAST-PATH decision mirrors the literals.
///
/// The scan is position-blind, like `args.includes`: `--tmux -- --worktree` and
/// `--worktree -- --tmux` are measured legacy Windows refusals (bun 1.4.0,
/// `src/bootstrap-entry.ts`), so a literal behind the separator still counts.
/// `--tmux -- -wfoo` carries no literal and lands on the action arm instead; the
/// two arms share [`DispatchTarget::Worktree`], so which refusal text it prints
/// is `main.rs`'s call.
fn has_worktree_flag(argv: &[String]) -> bool {
    argv.iter().skip(1).any(|argument| {
        argument == "-w" || argument == "--worktree" || argument.starts_with("--worktree=")
    })
}

fn has_environment_runner_flag(argv: &[String]) -> bool {
    argv.iter().any(|arg| arg == "--environment-runner")
}

fn has_self_hosted_runner_flag(argv: &[String]) -> bool {
    argv.iter().any(|arg| arg == "--self-hosted-runner")
}

pub fn apply_rewrites(argv: &mut [String]) {
    if argv.len() == 2 && matches!(argv[1].as_str(), "--update" | "--upgrade") {
        argv[1] = "update".into();
    }
    // `src/main.tsx:588-592`, verbatim: legacy restores the `-d2e` alias for
    // `--debug-to-stderr` by rewriting the token before commander parses,
    // "without registering an invalid multi-character short flag in Commander".
    // clap needs the same rewrite for the same reason: `-d` takes an OPTIONAL
    // value, so a raw `-d2e` parses as `-d` with the filter `2e`, which is not
    // what the user typed. This lives here rather than in the flag's own module
    // so there is exactly one pre-parse rewrite hook and no caller can forget
    // to invoke it -- `cli_args` cannot see argv, only the parsed result.
    for argument in argv.iter_mut() {
        if argument == "-d2e" {
            *argument = "--debug-to-stderr".into();
        }
    }
}

/// Environment switches the legacy entrypoint applies before the full CLI
/// loads. `--bare` must flip `CLAUDE_CODE_SIMPLE` during module evaluation
/// rather than inside an action handler, because feature gates read it at
/// import time. Pure so it can be asserted without mutating the process.
pub fn env_overrides(argv: &[String]) -> Vec<(&'static str, &'static str)> {
    let mut overrides = Vec::new();
    // Legacy uses an exact `args.includes('--bare')`, so `--bare=...` is not a
    // bare invocation and must not flip SIMPLE.
    if argv.iter().skip(1).any(|argument| argument == "--bare") {
        overrides.push(("CLAUDE_CODE_SIMPLE", "1"));
    }
    overrides
}

/// Apply [`env_overrides`] to the process environment.
pub fn apply_env_overrides(argv: &[String]) {
    for (name, value) in env_overrides(argv) {
        // SAFETY: the bootstrap path runs before any worker thread (provider,
        // daemon supervisor, background session) is started, so no other thread
        // can observe the environment concurrently.
        unsafe { env::set_var(name, value) };
    }
}

/// Ports of the process-wide accessors in `src/bootstrap/state.ts` that have
/// no host owner.
///
/// The accessors here are the ones the r153 map left as `NONE` and that belong
/// to bootstrap because they are process-lifetime bookkeeping, not session or
/// service state: interaction time (`:40-42`, `:63`), scroll-drain gating
/// (`:64-66`), the post-compaction latch (`:61-62`), the line counters
/// (`:42-44`) and the in-memory error log (`:135`). Cost, duration, model
/// usage and cwd are deliberately absent — `api.rs` `ProviderAccounting`,
/// `tools/workspace.rs` and `main.rs` own those, and this module must not
/// become a second copy of them. Legacy's `STATE` object is a single
/// module-level cell (`state.ts:428`); [`global`] is the same cell.
#[allow(dead_code)]
pub mod state {
    use std::sync::{Mutex, OnceLock};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// `SCROLL_DRAIN_IDLE_MS` (`state.ts:790`).
    pub const SCROLL_DRAIN_IDLE_MS: u64 = 150;
    /// `MAX_IN_MEMORY_ERRORS` (`state.ts:1219`).
    pub const MAX_IN_MEMORY_ERRORS: usize = 100;

    /// One `inMemoryErrorLog` entry (`state.ts:1215-1224`).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct InMemoryError {
        pub error: String,
        pub timestamp: String,
    }

    /// The bootstrap-owned slice of `State` (`state.ts:55-250`).
    #[derive(Debug)]
    pub struct BootstrapState {
        start_time_ms: u64,
        last_interaction_time: u64,
        interaction_time_dirty: bool,
        scroll_drain_deadline_ms: Option<u64>,
        pending_post_compaction: bool,
        total_lines_added: u64,
        total_lines_removed: u64,
        has_unknown_model_cost: bool,
        in_memory_errors: Vec<InMemoryError>,
    }

    impl BootstrapState {
        pub fn new(now_ms: u64) -> Self {
            Self {
                start_time_ms: now_ms,
                last_interaction_time: now_ms,
                interaction_time_dirty: false,
                scroll_drain_deadline_ms: None,
                pending_post_compaction: false,
                total_lines_added: 0,
                total_lines_removed: 0,
                has_unknown_model_cost: false,
                in_memory_errors: Vec::new(),
            }
        }

        /// `state.startTime` (`state.ts:302`).
        pub fn start_time(&self) -> u64 {
            self.start_time_ms
        }

        /// `updateLastInteractionTime()` (`state.ts:667-673`): the default path
        /// only marks the timestamp dirty, so a burst of keypresses collapses
        /// into one clock read. `immediate` is the effect-callback path that
        /// must not wait for a render that may never come.
        pub fn update_last_interaction_time(&mut self, now_ms: u64, immediate: bool) {
            if immediate {
                self.last_interaction_time = now_ms;
                self.interaction_time_dirty = false;
            } else {
                self.interaction_time_dirty = true;
            }
        }

        /// `flushInteractionTime()` (`state.ts:680-690`): called before an Ink
        /// render; only a dirty flag updates the timestamp.
        pub fn flush_interaction_time(&mut self, now_ms: u64) {
            if self.interaction_time_dirty {
                self.last_interaction_time = now_ms;
                self.interaction_time_dirty = false;
            }
        }

        /// `getLastInteractionTime()` (`state.ts:783-785`).
        pub fn last_interaction_time(&self) -> u64 {
            self.last_interaction_time
        }

        /// `markScrollActivity()` (`state.ts:798-807`): every scroll event
        /// restarts the 150 ms drain window.
        pub fn mark_scroll_activity(&mut self, now_ms: u64) {
            self.scroll_drain_deadline_ms = Some(now_ms.saturating_add(SCROLL_DRAIN_IDLE_MS));
        }

        /// `getIsScrollDraining()` (`state.ts:811-813`): true inside the
        /// window, false once it has elapsed.
        pub fn is_scroll_draining(&self, now_ms: u64) -> bool {
            self.scroll_drain_deadline_ms
                .is_some_and(|deadline| now_ms < deadline)
        }

        /// `markPostCompaction()` (`state.ts:771-773`).
        pub fn mark_post_compaction(&mut self) {
            self.pending_post_compaction = true;
        }

        /// `consumePostCompaction()` (`state.ts:777-781`): true once, then
        /// false until the next compaction.
        pub fn consume_post_compaction(&mut self) -> bool {
            std::mem::take(&mut self.pending_post_compaction)
        }

        /// `addToTotalLinesChanged()` (`state.ts:691-694`).
        pub fn add_to_total_lines_changed(&mut self, added: u64, removed: u64) {
            // Diff counts come from tool output, not a trusted small range; a
            // pathological value must not panic a debug build (or wrap in a
            // release one). Saturating keeps the counter monotonic.
            self.total_lines_added = self.total_lines_added.saturating_add(added);
            self.total_lines_removed = self.total_lines_removed.saturating_add(removed);
        }

        /// `getTotalLinesAdded()` / `getTotalLinesRemoved()`
        /// (`state.ts:696-702`).
        pub fn total_lines_added(&self) -> u64 {
            self.total_lines_added
        }

        pub fn total_lines_removed(&self) -> u64 {
            self.total_lines_removed
        }

        /// `setHasUnknownModelCost()` (`state.ts:745-747`). The latch is
        /// one-way, like legacy's.
        pub fn set_has_unknown_model_cost(&mut self) {
            self.has_unknown_model_cost = true;
        }

        /// `hasUnknownModelCost()` (`state.ts:749-751`).
        pub fn has_unknown_model_cost(&self) -> bool {
            self.has_unknown_model_cost
        }

        /// `addToInMemoryErrorLog()` (`state.ts:1215-1224`): a 100-entry FIFO
        /// that drops the oldest entry before pushing.
        pub fn add_to_in_memory_error_log(&mut self, error: InMemoryError) {
            if self.in_memory_errors.len() >= MAX_IN_MEMORY_ERRORS {
                self.in_memory_errors.remove(0);
            }
            self.in_memory_errors.push(error);
        }

        /// `inMemoryErrorLog` (`state.ts:1215`).
        pub fn in_memory_errors(&self) -> &[InMemoryError] {
            &self.in_memory_errors
        }
    }

    /// The process-global `STATE` cell (`state.ts:428`). Legacy initialises
    /// every field once at module load; this does the same on first use.
    pub fn global() -> &'static Mutex<BootstrapState> {
        static GLOBAL: OnceLock<Mutex<BootstrapState>> = OnceLock::new();
        GLOBAL.get_or_init(|| Mutex::new(BootstrapState::new(now_ms())))
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn error(message: &str) -> InMemoryError {
            InMemoryError {
                error: message.to_string(),
                timestamp: "2026-11-14T00:00:00Z".to_string(),
            }
        }

        #[test]
        fn interaction_time_defers_the_clock_until_flush() {
            // `state.ts:667-690`: the non-immediate path only marks dirty, so
            // getters keep the old timestamp until a render flushes.
            let mut state = BootstrapState::new(1_000);
            assert_eq!(state.last_interaction_time(), 1_000);

            state.update_last_interaction_time(1_500, false);
            assert_eq!(state.last_interaction_time(), 1_000);

            state.flush_interaction_time(1_700);
            assert_eq!(state.last_interaction_time(), 1_700);
            state.flush_interaction_time(1_900);
            assert_eq!(
                state.last_interaction_time(),
                1_700,
                "a clean flag must not read the clock"
            );

            state.update_last_interaction_time(2_100, true);
            assert_eq!(state.last_interaction_time(), 2_100);
        }

        #[test]
        fn scroll_draining_closes_after_the_idle_window() {
            // `state.ts:790-813`: the window is inclusive-exclusive —
            // `now < deadline` is draining, and the deadline itself is idle.
            let mut state = BootstrapState::new(0);
            assert!(!state.is_scroll_draining(0));

            state.mark_scroll_activity(1_000);
            assert!(state.is_scroll_draining(1_000));
            assert!(state.is_scroll_draining(1_149));
            assert!(!state.is_scroll_draining(1_150));

            state.mark_scroll_activity(2_000);
            state.mark_scroll_activity(2_100);
            assert!(state.is_scroll_draining(2_249));
            assert!(!state.is_scroll_draining(2_250));
        }

        #[test]
        fn post_compaction_is_consumed_once() {
            // `state.ts:771-781`: the next API success tags itself and resets
            // the latch, so a second call returns false.
            let mut state = BootstrapState::new(0);
            assert!(!state.consume_post_compaction());

            state.mark_post_compaction();
            state.mark_post_compaction();
            assert!(state.consume_post_compaction());
            assert!(!state.consume_post_compaction());
        }

        #[test]
        fn line_counters_accumulate_and_the_unknown_cost_latch_is_one_way() {
            // `state.ts:691-702`, `:745-751`.
            let mut state = BootstrapState::new(0);
            assert_eq!(state.total_lines_added(), 0);
            assert_eq!(state.total_lines_removed(), 0);
            assert!(!state.has_unknown_model_cost());

            state.add_to_total_lines_changed(12, 3);
            state.add_to_total_lines_changed(5, 0);
            assert_eq!(state.total_lines_added(), 17);
            assert_eq!(state.total_lines_removed(), 3);

            state.set_has_unknown_model_cost();
            assert!(state.has_unknown_model_cost());
        }

        #[test]
        fn line_counters_saturate_instead_of_overflowing() {
            let mut state = BootstrapState::new(0);
            state.add_to_total_lines_changed(u64::MAX, u64::MAX);
            assert_eq!(state.total_lines_added(), u64::MAX);
            assert_eq!(state.total_lines_removed(), u64::MAX);
            // A further addition stays at the ceiling rather than wrapping.
            state.add_to_total_lines_changed(1, 1);
            assert_eq!(state.total_lines_added(), u64::MAX);
            assert_eq!(state.total_lines_removed(), u64::MAX);
        }

        #[test]
        fn error_log_keeps_the_newest_hundred_entries() {
            // `state.ts:1215-1224`: the oldest entry is shifted out at cap.
            let mut state = BootstrapState::new(0);
            for index in 0..MAX_IN_MEMORY_ERRORS {
                state.add_to_in_memory_error_log(error(&format!("error-{index}")));
            }
            assert_eq!(state.in_memory_errors().len(), MAX_IN_MEMORY_ERRORS);

            state.add_to_in_memory_error_log(error("newest"));
            assert_eq!(state.in_memory_errors().len(), MAX_IN_MEMORY_ERRORS);
            assert_eq!(
                state.in_memory_errors().first().unwrap().error,
                "error-1",
                "the oldest entry must be evicted"
            );
            assert_eq!(state.in_memory_errors().last().unwrap().error, "newest");
        }

        #[test]
        fn global_state_is_one_process_wide_cell() {
            assert!(std::ptr::eq(global(), global()));
            assert!(global().lock().is_ok());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn version_is_checked_before_all_other_paths() {
        assert_eq!(
            classify(&args(&["codeness", "--version"])),
            DispatchTarget::Version
        );
        assert_eq!(
            classify(&args(&["codeness", "-v"])),
            DispatchTarget::Version
        );
        // Commander's scan exits the moment it REACHES the flag, so an operand
        // or an unrelated flag before it does not take it away
        // (measured: `--tmux --version` and `--version prompt` print the
        // version, rc 0). A token consumed as an option's VALUE does not count
        // (`--model --version` starts a session).
        assert_eq!(
            classify(&args(&["codeness", "--version", "prompt"])),
            DispatchTarget::Version
        );
        assert_eq!(
            classify(&args(&["codeness", "--tmux", "--version"])),
            DispatchTarget::Version
        );
        assert_ne!(
            classify(&args(&["codeness", "--model", "--version"])),
            DispatchTarget::Version
        );
        assert_ne!(
            classify(&args(&["codeness", "--", "--version"])),
            DispatchTarget::Version
        );
    }

    #[test]
    fn lifecycle_targets_are_detected_without_starting_them() {
        assert_eq!(
            classify(&args(&["codeness", "--daemon-worker=assistant"])),
            DispatchTarget::DaemonWorker
        );
        assert_eq!(
            classify(&args(&["codeness", "daemon"])),
            DispatchTarget::Daemon
        );
        assert!(DispatchTarget::Daemon.is_long_running());
        assert_eq!(DispatchTarget::Daemon.command_name(), Some("daemon"));
    }

    #[test]
    fn lifecycle_paths_are_rust_native_and_deterministic() {
        let paths = LifecyclePaths::from_config_dir("config").unwrap();
        assert_eq!(paths.data_dir, std::path::Path::new("config").join("data"));
        assert_eq!(
            paths.daemon_lease,
            std::path::Path::new("config").join("data/lifecycle/daemon.lock")
        );
    }

    #[test]
    fn worker_spec_requires_a_safe_kind() {
        let spec =
            DaemonWorkerSpec::parse(&args(&["codeness", "--daemon-worker=assistant"])).unwrap();
        assert_eq!(spec.kind, "assistant");
        assert!(DaemonWorkerSpec::parse(&args(&["codeness", "--daemon-worker=../bad"])).is_err());
    }

    #[test]
    fn worker_spec_accepts_the_space_separated_form_used_by_the_supervisor() {
        // `child_command` emits `--daemon-worker <kind>`, so the space form must
        // resolve to the kind and not to the flag itself.
        let spec =
            DaemonWorkerSpec::parse(&args(&["codeness", "--daemon-worker", "lifecycle-probe"]))
                .unwrap();
        assert_eq!(spec.kind, "lifecycle-probe");
        assert!(
            DaemonWorkerSpec::parse(&args(&["codeness", "--daemon-worker"])).is_err(),
            "a missing kind must not resolve to the flag"
        );
    }

    #[test]
    fn remote_destination_is_validated_at_bootstrap() {
        assert_eq!(
            remote_endpoint(Some("https://example.test/bridge"))
                .unwrap()
                .unwrap()
                .as_url(),
            "https://example.test/bridge"
        );
        assert!(remote_endpoint(Some("ftp://example.test")).is_err());
        assert_eq!(remote_endpoint(Some("")).unwrap(), None);
    }

    #[test]
    fn fast_paths_keep_explicit_commands_and_detect_flags_anywhere() {
        // The two Chrome flags were one target before the split; they are
        // different entrypoints (one binds a socket server, one does not), so
        // each is now pinned separately.
        assert_eq!(
            classify(&args(&["codeness", "--claude-in-chrome-mcp", "--bg"])),
            DispatchTarget::ChromeMcp
        );
        assert_eq!(
            classify(&args(&["codeness", "--chrome-native-host", "--bg"])),
            DispatchTarget::ChromeNativeHost
        );
        assert_eq!(
            classify(&args(&["codeness", "--daemon-worker", "--remote"])),
            DispatchTarget::DaemonWorker
        );
        assert_eq!(
            classify(&args(&["codeness", "--bg"])),
            DispatchTarget::Background
        );
        // `--remote [description]` is an option, not a verb
        // (`src/main.tsx:3871`): it parses with the rest of the argv.
        assert_eq!(
            classify(&args(&["codeness", "--remote", "hello"])),
            DispatchTarget::Main
        );
        assert_eq!(
            classify(&args(&["codeness", "--worktree"])),
            DispatchTarget::Main
        );
        assert_eq!(
            classify(&args(&["codeness", "--tmux"])),
            DispatchTarget::Worktree
        );
        assert_eq!(
            classify(&args(&["codeness", "-p", "hello", "--background"])),
            DispatchTarget::Background
        );
        // cli-071: the exact shape that used to be claimed by the remote-control
        // fast path. Legacy parses it as the option and runs print mode.
        assert_eq!(
            classify(&args(&["codeness", "--remote=task", "-p", "hello"])),
            DispatchTarget::Main
        );
        assert_eq!(
            classify(&args(&[
                "codeness",
                "remote-control",
                "connect",
                "wss://example.test"
            ])),
            DispatchTarget::Main
        );
        assert_eq!(
            classify(&args(&["codeness", "--bg", "--worktree", "--tmux"])),
            DispatchTarget::Background
        );
        assert_eq!(
            classify(&args(&["codeness", "--tmux", "--worktree"])),
            DispatchTarget::Worktree
        );
    }

    /// cli-071: the dash-spelled remote options are parsed, not claimed as the
    /// remote-control service. Measured on the restored legacy tree with the
    /// dead-provider stall probe (`ANTHROPIC_BASE_URL=http://127.0.0.1:9`,
    /// clean HOME): `--remote hello -p hi` and `--remote=task -p hello` both
    /// exit 0 with empty stdout/stderr; `--remote -p hi` likewise (the optional
    /// value does not swallow `-p`). `--remote-control -p hi` answers
    /// `error: unknown option '--remote-control'` rc 1 because this build's
    /// `feature('BRIDGE_MODE')` is false, so it is undeclared there.
    #[test]
    fn remote_dash_flags_are_options_not_service_verbs() {
        for argv in [
            &["codeness", "--remote", "hello", "-p", "hi"][..],
            &["codeness", "--remote=task", "-p", "hello"][..],
            &["codeness", "--remote", "-p", "hi"][..],
            &["codeness", "--remote-control", "-p", "hi"][..],
            &["codeness", "--rc", "-p", "hi"][..],
        ] {
            assert_eq!(
                classify(&args(argv)),
                DispatchTarget::Main,
                "dash-spelled remote option must reach the parser: {argv:?}"
            );
        }
        // The bare verb spellings keep the remote-control route, except the
        // `remote-control connect <url>` arm, which rides the main path.
        for verb in ["remote-control", "rc", "remote", "sync", "bridge"] {
            assert_eq!(
                classify(&args(&["codeness", verb])),
                DispatchTarget::RemoteControl,
                "verb {verb} must stay a remote-control entry point"
            );
        }
        assert_eq!(
            classify(&args(&["codeness", "remote-control", "connect", "wss://x"])),
            DispatchTarget::Main
        );
    }

    #[test]
    fn tmux_is_the_boolean_flag_and_only_classic_takes_the_worktree_path() {
        // `src/main.tsx:3818`: `program.option('--tmux', …)`, a boolean — its
        // help text mentions `--tmux=classic`, which commander only accepts for
        // required/optional options, so the bare form is an unknown option.
        assert_eq!(
            classify(&args(&["codeness", "--tmux=classic"])),
            DispatchTarget::Main
        );
        assert_eq!(
            classify(&args(&["codeness", "--tmux=other"])),
            DispatchTarget::Main
        );
        assert_eq!(
            classify(&args(&["codeness", "--tmux=other", "--worktree"])),
            DispatchTarget::Main
        );
        // `cli.tsx:249-250`: `--tmux=classic` plus any of the three literal
        // worktree spellings is the fast path.
        for worktree in ["--worktree", "--worktree=topic", "-w"] {
            assert_eq!(
                classify(&args(&["codeness", "--tmux=classic", worktree])),
                DispatchTarget::Worktree,
                "{worktree} must open the tmux worktree path"
            );
        }
        // `-wtopic` is not `args.includes('-w')`, so legacy's fast path does not
        // fire and `--tmux=classic` stays commander's unknown option.
        assert_eq!(
            classify(&args(&["codeness", "-wtopic", "--tmux=classic"])),
            DispatchTarget::Main
        );
        // A valued spelling outranks the boolean flag's action-body refusal:
        // commander refuses the token while parsing, before the action runs.
        assert_eq!(
            classify(&args(&["codeness", "--tmux", "--tmux=classic"])),
            DispatchTarget::Main
        );
        // With a worktree flag the fast path fires on the boolean `--tmux`
        // regardless of the valued token beside it.
        assert_eq!(
            classify(&args(&[
                "codeness",
                "--tmux",
                "--tmux=classic",
                "--worktree"
            ])),
            DispatchTarget::Worktree
        );
    }

    #[test]
    fn tmux_fast_path_scans_flags_across_the_separator() {
        // `src/entrypoints/cli.tsx:249-250` is a position-blind `args.includes`
        // scan of the whole argv, so the literals keep opening the fast path
        // from behind `--` (measured with bun 1.4.0 on
        // `src/bootstrap-entry.ts`: every shape below answers
        // `Error: --tmux is not supported on Windows`). Truncating the scan at
        // the first `--` would classify these as `Main` and let worktree setup
        // run instead of refusing, so the position-blind scan is pinned.
        for argv in [
            ["codeness", "--tmux", "--", "--worktree"],
            ["codeness", "--tmux", "--", "--worktree=topic"],
            ["codeness", "--worktree", "--", "--tmux"],
            ["codeness", "--tmux=classic", "--", "--worktree"],
        ] {
            assert_eq!(
                classify(&args(&argv)),
                DispatchTarget::Worktree,
                "{argv:?} must keep the fast path the legacy scan finds"
            );
        }

        // `-wfoo` is none of the three literal spellings, so the fast path does
        // NOT fire: commander keeps `-wfoo` as a `--`-guarded operand, the
        // action body sees no worktree, and `--tmux` answers
        // `Error: --tmux requires --worktree`. The target is still `Worktree`
        // because [`classify`] only picks the arm; which of the two refusal
        // texts it prints is `main.rs`'s decision, taken from `has_worktree_flag`
        // over the raw token list, where a post-`--` `-w<name>` operand still
        // looks like the short option. That is the remaining `--` gap for this
        // shape, and it is not settlable here.
        assert_eq!(
            classify(&args(&["codeness", "--tmux", "--", "-wfoo"])),
            DispatchTarget::Worktree
        );

        // The action arm reads only what the parser can still see. A `--tmux`
        // behind the separator is a prompt operand (`-p -- --tmux` prints it),
        // so it must not be refused at all; a valued spelling behind it is
        // never the unknown-option token, so the bare flag before the
        // separator keeps reaching the `requires --worktree` arm.
        assert_eq!(
            classify(&args(&["codeness", "-p", "--", "--tmux"])),
            DispatchTarget::Main
        );
        assert_eq!(
            classify(&args(&["codeness", "--tmux", "--", "--tmux=classic"])),
            DispatchTarget::Worktree
        );
    }

    #[test]
    fn background_worker_envelope_enforces_separator_and_no_recursion() {
        let valid = args(&[
            "codeness",
            "--lifecycle-background-worker",
            "registry",
            "job-1",
            "--",
            "-p",
            "hello",
        ]);
        let (root, id, request) = background_worker_args(&valid).unwrap().unwrap();
        assert_eq!(root, PathBuf::from("registry"));
        assert_eq!(id, "job-1");
        assert_eq!(request, args(&["-p", "hello"]));
        assert!(
            background_worker_args(&args(&[
                "codeness",
                "--lifecycle-background-worker",
                "registry",
                "../bad",
                "--"
            ]))
            .is_err()
        );
        assert!(
            background_worker_args(&args(&[
                "codeness",
                "--lifecycle-background-worker",
                "registry",
                "job-1",
                "--",
                "--background"
            ]))
            .is_err()
        );
        assert!(
            background_worker_args(&args(&[
                "codeness",
                "--lifecycle-background-worker",
                "registry",
                "job-1"
            ]))
            .is_err()
        );
        assert!(
            background_worker_args(&args(&["codeness", "-p", "hello"]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn update_flags_are_rewritten_only_when_standalone() {
        let mut argv = args(&["codeness", "--upgrade"]);
        apply_rewrites(&mut argv);
        assert_eq!(argv, args(&["codeness", "update"]));
        let mut combined = args(&["codeness", "--upgrade", "hello"]);
        apply_rewrites(&mut combined);
        assert_eq!(combined, args(&["codeness", "--upgrade", "hello"]));
    }

    #[test]
    fn the_restored_debug_alias_is_rewritten_before_the_parse() {
        // `src/main.tsx:588-592`. Without the rewrite clap reads `-d2e` as `-d`
        // with the filter `2e` (pinned on the parse side by
        // `cli_args::tests::d2e_is_not_a_spelling_clap_can_read_unaided`), so
        // every position is asserted, not just the bare form: legacy maps the
        // whole argv, so a stray occurrence anywhere is rewritten.
        let mut argv = args(&["codeness", "-d2e"]);
        apply_rewrites(&mut argv);
        assert_eq!(argv, args(&["codeness", "--debug-to-stderr"]));

        let mut among_others = args(&["codeness", "-d2e", "-p", "hello"]);
        apply_rewrites(&mut among_others);
        assert_eq!(
            among_others,
            args(&["codeness", "--debug-to-stderr", "-p", "hello"])
        );

        // A near-miss is not the alias and must survive untouched.
        let mut other = args(&["codeness", "-d2", "-p", "hello"]);
        apply_rewrites(&mut other);
        assert_eq!(other, args(&["codeness", "-d2", "-p", "hello"]));
    }

    #[test]
    fn dump_system_prompt_is_classified_before_every_service_path() {
        assert!(dump_system_prompt_requested(&args(&[
            "codeness",
            "--dump-system-prompt"
        ])));
        assert!(!dump_system_prompt_requested(&args(&[
            "codeness",
            "-p",
            "--dump-system-prompt"
        ])));
        assert_eq!(
            classify(&args(&["codeness", "--dump-system-prompt"])),
            DispatchTarget::DumpSystemPrompt
        );
        // Version still wins: it is the zero-import fast path.
        assert_eq!(
            classify(&args(&["codeness", "--version"])),
            DispatchTarget::Version
        );
        // The prompt dump is not a service and must never be treated as one.
        assert!(!DispatchTarget::DumpSystemPrompt.is_long_running());
        assert_eq!(DispatchTarget::DumpSystemPrompt.command_name(), None);
    }

    #[test]
    fn templates_cover_the_legacy_new_list_reply_set() {
        for subcommand in ["new", "list", "reply", "template"] {
            assert_eq!(
                classify(&args(&["codeness", subcommand])),
                DispatchTarget::Template,
                "{subcommand} must be a template fast path"
            );
        }
        // A prompt that merely starts with a template word is not a subcommand.
        assert_eq!(
            classify(&args(&["codeness", "-p", "list"])),
            DispatchTarget::Main
        );
    }

    #[test]
    fn background_flag_precedes_runner_and_tmux_paths_like_the_legacy_entrypoint() {
        assert_eq!(
            classify(&args(&["codeness", "environment-runner", "--bg"])),
            DispatchTarget::Background
        );
        assert_eq!(
            classify(&args(&["codeness", "--self-hosted-runner", "--background"])),
            DispatchTarget::Background
        );
        assert_eq!(
            classify(&args(&["codeness", "--bg", "--tmux"])),
            DispatchTarget::Background
        );
        // Without the background flag the runner flags are still honoured.
        assert_eq!(
            classify(&args(&["codeness", "--environment-runner"])),
            DispatchTarget::EnvironmentRunner
        );
    }

    #[test]
    fn version_line_matches_the_legacy_shape() {
        let version = legacy_version();
        assert_eq!(version_line(), format!("{version} (CodeNess Legacy)"));
        assert_eq!(commander_version_line(), format!("{version} (Claude Code)"));
    }

    #[test]
    fn legacy_version_reads_the_top_level_field_not_the_nested_script() {
        // package.json has scripts.version, whose value is a command line
        // containing "--version". A substring search would eventually return
        // it; parsing must not. Also proves the embed equals the file on disk.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("package.json");
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            PACKAGE_JSON, on_disk,
            "the embedded manifest differs from package.json on disk"
        );
        let doc: serde_json::Value = serde_json::from_str(&on_disk).unwrap();
        let expected = doc["legacyVersion"]
            .as_str()
            .or_else(|| doc["version"].as_str());
        assert_eq!(Some(legacy_version().as_str()), expected);
    }

    #[test]
    fn package_json_is_authoritative_not_cargo_toml() {
        use serde_json::json;
        for (manifest, expected) in [
            (
                json!({"legacyVersion":"wire-7", "version":"build-2"}),
                Some("wire-7"),
            ),
            (json!({"legacyVersion":"", "version":"build-2"}), Some("")),
            (
                json!({"legacyVersion":null, "version":"build-2"}),
                Some("build-2"),
            ),
            (
                json!({"version":"build-2", "scripts":{"version":"not a version"}}),
                Some("build-2"),
            ),
            (json!({"legacyVersion":false, "version":"build-2"}), None),
            (json!({"scripts":{"version":"not a version"}}), None),
        ] {
            assert_eq!(package_version(&manifest), expected, "{manifest}");
        }
    }

    #[test]
    fn env_overrides_only_flip_simple_for_bare() {
        assert_eq!(
            env_overrides(&args(&["codeness", "--bare"])),
            [("CLAUDE_CODE_SIMPLE", "1")]
        );
        assert!(env_overrides(&args(&["codeness", "-p", "hello"])).is_empty());
        // The value form must not be mistaken for the flag itself.
        assert!(env_overrides(&args(&["codeness", "--bare=true"])).is_empty());
    }
}
