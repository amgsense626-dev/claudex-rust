#![allow(dead_code)]

use std::io::IsTerminal;
use std::path::{Component, Path, PathBuf};

use crate::cli_args::{InputFormat, Options, OutputFormat};

/// Validation failure whose Display text is the exact user-visible message.
/// `main()` prints it as `Error: {text}` and exits 1, matching the legacy
/// validation sites (`src/main.tsx:1824-1865`) rather than the generic
/// `claudex:` prefix used for runtime errors.
///
/// `red` records whether legacy writes this refusal through `chalk.red`
/// (`src/main.tsx:441,467,1298,1304,1318,1344,1352,1361,1373,1382`) instead of
/// plain `console.error`/`writeToStderr` (`src/main.tsx:1824-1865`,
/// `src/cli/print.ts:779-793`). `main()` owns the SGR decision because this
/// module stays terminal-free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    message: String,
    red: bool,
}

impl ValidationError {
    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            red: false,
        }
    }

    pub fn red(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            red: true,
        }
    }

    pub fn is_red(&self) -> bool {
        self.red
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ValidationError {}

/// A tmux refusal legacy writes through `chalk.red` (`src/main.tsx:1176-1186`).
///
/// Kept separate from [`ValidationError`] because legacy's other validation
/// sites use plain `console.error`, so colouring every validation failure would
/// add SGR where the spec has none. `main()` decides the SGR by
/// [`crate::tty::colour::level`], matching chalk's level>0 rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxRefusal(pub String);

impl std::fmt::Display for TmuxRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TmuxRefusal {}

fn invalid(message: impl Into<String>) -> ValidationError {
    ValidationError::plain(message)
}

/// The reserved name declared by an `--mcp-config` document, ignoring `sdk`
/// entries because legacy exempts hosts that own their own server naming
/// (`src/main.tsx:1476-1497`).
fn reserved_mcp_server_name(document: &serde_json::Value) -> Option<&'static str> {
    let servers = document.get("mcpServers")?.as_object()?;
    for (name, config) in servers {
        if config.get("type").and_then(serde_json::Value::as_str) == Some("sdk") {
            continue;
        }
        if crate::chrome::is_claude_in_chrome_mcp_server(name) {
            return Some("claude-in-chrome");
        }
    }
    None
}

/// Legacy refuses a `--mcp-config` document that declares a reserved name,
/// printing `Error: Invalid MCP configuration: "…" is a reserved MCP name.`
/// and exiting 1. Unreadable/malformed documents are left to the loader, which
/// reports them with its own message.
fn validate_mcp_config_reserved_names(options: &Options) -> Result<(), ValidationError> {
    for item in &options.mcp_config {
        // Resolve the item exactly the way the loader will (`mcp_config_item_document`
        // implements legacy's JSON-first, truthiness-gated rule). Reading it as a PATH
        // only — which this did — meant the inline form
        // `--mcp-config '{"mcpServers":{"claude-in-chrome":{…}}}'` never reached the
        // reserved-name check at all, so the fatal message legacy emits
        // (`Error: Invalid MCP configuration: "claude-in-chrome" is a reserved MCP name.`)
        // was missing for inline documents while the same content in a FILE produced it.
        // Measured before this fix: the inline form fell through to provider auth with no
        // error. The consequence was contained — `mcp.rs` still drops the entry, so
        // nothing was spawned — but a missing fatal message is still a divergence.
        let Ok(document) = crate::mcp::mcp_config_item_document(item) else {
            continue;
        };
        if let Some(name) = reserved_mcp_server_name(&document) {
            return Err(invalid(format!(
                "Invalid MCP configuration: \"{name}\" is a reserved MCP name."
            )));
        }
    }
    Ok(())
}

/// Checks CLI relationships that do not require configuration or a provider.
pub fn validate(options: &Options) -> Result<(), ValidationError> {
    // A dispatched service command never enters legacy's default action, so the
    // session-scoped rules below (stream-json pairing, partial-message gates,
    // session persistence, add-dir existence, rewind/continue/fork/session-id
    // relationships, system-prompt file reads) do not run for it. What DOES run
    // is legacy's `preAction` hook (`src/main.tsx:913-973`): `init()` reads
    // `--settings`, and the hook wires `--plugin-dir` into `getInlinePlugins()`.
    // Measured with bun; see `validate_service_command`.
    if options.command.is_some() {
        return validate_service_command(options);
    }
    validate_mcp_config_reserved_names(options)?;
    if let Some(effort) = options.effort.as_deref()
        // Legacy's argParser (`src/main.tsx:999-1006`) lowercases FIRST and only
        // then tests membership, and its allowed list is
        // `['low','medium','high','max']` — `auto` is NOT in it. Measured against
        // commander 13.1.0 with that exact declaration: `--effort HIGH` and
        // `--effort Max` arrive as `high`/`max`, while `--effort auto` fails with
        // `argument 'auto' is invalid. It must be one of: low, medium, high, max`.
        // Previously this comparison was case-SENSITIVE (so `HIGH` failed here and
        // succeeded in legacy) and included `auto` (so it succeeded here and
        // failed in legacy) — wrong in both directions at once.
        //
        // `cli_args::parse_effort_value` already lowercases the argv value, so the
        // `to_lowercase()` here is not redundant with it: `main.rs:2108` assigns
        // this same field from the `/effort` slash command, which never passes
        // through the parser, so the check must be robust to raw input.
        //
        // DIVERGENCE KEPT ELSEWHERE ON PURPOSE: `auto` remains a valid `/effort`
        // and settings value (`commands::normalize_effort`,
        // `rust/commands.rs:3690` maps `auto|none` to "no override"). Only the CLI
        // flag adopts legacy's four-name domain.
        && !matches!(effort.to_lowercase().as_str(), "low" | "medium" | "high" | "max")
    {
        return Err(invalid("--effort must be low, medium, high, or max"));
    }
    if let Some(provider) = options.provider.as_deref() {
        if crate::api::ProviderKind::from_name(provider).is_none() {
            return Err(invalid(
                "--provider must be anthropic, openai, openai-responses, gemini, bedrock, or vertex",
            ));
        }
    }
    if options.max_turns == Some(0) {
        return Err(invalid("--max-turns must be greater than zero"));
    }
    if let Some(thinking) = options.thinking.as_deref()
        && !matches!(thinking, "enabled" | "adaptive" | "disabled")
    {
        return Err(invalid("--thinking must be enabled, adaptive, or disabled"));
    }
    if options.input_format == InputFormat::StreamJson
        && options.output_format != OutputFormat::StreamJson
    {
        // `src/main.tsx:1829-1833` -- verbatim, including the single-dash
        // `output-format=` spelling.
        return Err(invalid(
            "--input-format=stream-json requires output-format=stream-json.",
        ));
    }
    if options.include_partial_messages
        && (options.output_format != OutputFormat::StreamJson
            || (!options.print && options.input_format != InputFormat::StreamJson))
    {
        // `src/main.tsx:1853-1859` -- verbatim.
        return Err(invalid(
            "--include-partial-messages requires --print and --output-format=stream-json.",
        ));
    }
    // `--include-hook-events` is NOT gated on output format, unlike its
    // sibling `--include-partial-messages` above. Legacy declares it with the
    // help text "(only works with --output-format=stream-json)"
    // (`src/main.tsx:982`) and then never validates it: the single consumer is
    // `main.tsx:1237` (`if (includeHookEvents || …) setAllHookEventsEnabled
    // (true)`), and `grep -rn "include-hook-events requires" src/` → 0 hits.
    // The sibling IS validated, at `main.tsx:1853-1859`. Help text is advisory
    // here; the absence of a throw is the contract.
    //
    // Measured with this gate removed (lane r55-cli-flags,
    // `.lane/hook-event-probe.txt`): `-p --include-hook-events` exits rc 0 in
    // both `text` and `--output-format json`, printing the ordinary answer /
    // result envelope. So the flag outside stream-json is inert-but-accepted,
    // which is legacy's behaviour. NOT claimed: that the json envelope is
    // byte-identical with and without the flag — that capture truncates both
    // JSON bodies mid-object, so only rc and the leading fields are evidence
    // there. The two `--output-format stream-json --verbose` cases timed out
    // (rc 124) and were never compared at all.
    //
    // An earlier version of this function rejected the combination, which was a
    // false rejection the spec does not make.

    if options.replay_user_messages
        && (options.input_format != InputFormat::StreamJson
            || options.output_format != OutputFormat::StreamJson)
    {
        // `src/main.tsx:1844-1851` -- verbatim.
        return Err(invalid(
            "--replay-user-messages requires both --input-format=stream-json and --output-format=stream-json.",
        ));
    }
    no_session_persistence_error(options, std::io::stdout().is_terminal())?;
    // Ordered after the `main.tsx` rules on purpose: legacy runs those at
    // `:1824-1865` and reaches this one only later, inside the print flow
    // (`src/cli/print.ts:787-793`), which `src/main.tsx:3889-3891` enters when
    // argv carries `-p`/`--print` (and it is not a `cc://` URL, which is
    // rewritten to `open` before that check). So a stream-json run WITHOUT
    // `--print` is not gated here either -- which is also why the streaming
    // input fixtures, none of which pass `--print`, keep working.
    if options.print && options.output_format == OutputFormat::StreamJson && !options.verbose {
        // `src/cli/print.ts:787-793` -- verbatim, and legacy writes it to
        // stderr then shuts down with code 1, which is what `main()` does for a
        // `ValidationError`.
        //
        // WHEN `--sdk-url` IS PORTED, THIS RULE MUST BE REVISITED. Legacy
        // auto-enables verbose for an SDK URL (`src/main.tsx:1242-1257`, inside
        // `if (sdkUrl)`: "Auto-enable verbose mode unless explicitly disabled or
        // already set"), so print.ts never sees `verbose` falsy on that path and
        // the SDK never trips this check. `cli_args.rs` has no `sdk-url` option
        // today, so the combination is unreachable and the rule cannot misfire
        // -- but adding the flag without extending this condition would create a
        // rejection legacy does not have.
        return Err(invalid(
            "When using --print, --output-format=stream-json requires --verbose",
        ));
    }
    if options.system_prompt.is_some() && options.system_prompt_file.is_some() {
        return Err(ValidationError::red(
            "Cannot use both --system-prompt and --system-prompt-file. Please use only one.",
        ));
    }
    if options.append_system_prompt.is_some() && options.append_system_prompt_file.is_some() {
        return Err(ValidationError::red(
            "Cannot use both --append-system-prompt and --append-system-prompt-file. Please use only one.",
        ));
    }
    if options.migrate_session.is_some() {
        if options.print
            || !options.prompt.is_empty()
            || options.command.is_some()
            || options.system_prompt.is_some()
            || options.system_prompt_file.is_some()
            || options.append_system_prompt.is_some()
            || options.append_system_prompt_file.is_some()
            || !options.mcp_config.is_empty()
            || !options.plugin_dir.is_empty()
            || options.hooks_config.is_some()
            || !options.tools.is_empty()
            || !options.allowed_tools.is_empty()
            || !options.disallowed_tools.is_empty()
            || options.permission_mode.is_some()
            || options.json_schema.is_some()
            || options.api_format.is_some()
            || options.provider.is_some()
            || options.base_url.is_some()
            || options.model.is_some()
            || options.max_tokens.is_some()
            || options.worktree.is_some()
            || options.tmux
            || options.include_partial_messages
            || options.include_hook_events
            || options.input_format != InputFormat::Text
            || options.output_format != OutputFormat::Text
        {
            return Err(invalid(
                "--migrate-session is a standalone operation; model and tool flags are not applied",
            ));
        }
        for (used, name) in [
            (options.no_session_persistence, "--no-session-persistence"),
            (options.resume.is_some(), "--resume"),
            (options.continue_session, "--continue"),
            (options.fork_session, "--fork-session"),
            (options.rewind_to.is_some(), "--rewind-to"),
        ] {
            if used {
                return Err(invalid(format!(
                    "{name} cannot be combined with --migrate-session"
                )));
            }
        }
    }
    if options.no_session_persistence {
        for (used, name) in [
            (options.resume.is_some(), "--resume"),
            (options.continue_session, "--continue"),
            (options.fork_session, "--fork-session"),
            (options.session_id.is_some(), "--session-id"),
            (options.rewind_to.is_some(), "--rewind-to"),
        ] {
            if used {
                return Err(invalid(format!("{name} requires session persistence")));
            }
        }
    }
    // Legacy declares `--fork-session` as a plain boolean with no dependency
    // check (`src/main.tsx:982`), so `--fork-session -p hi` parses and proceeds
    // into the session (measured, cli-039). An upfront
    // `--fork-session requires --resume or --continue` refusal is a Rust-only
    // addition and was removed.
    if options.rewind_to.is_some() && options.resume.is_none() && !options.continue_session {
        return Err(invalid("--rewind-to requires --resume or --continue"));
    }
    if options.rewind_to.is_some() && options.fork_session {
        return Err(invalid(
            "--rewind-to and --fork-session cannot be combined: choose which history to modify",
        ));
    }
    for directory in &options.add_dir {
        if !directory.is_dir() {
            return Err(invalid(format!(
                "--add-dir must point to an existing directory: {}",
                directory.display()
            )));
        }
    }
    // `--chrome` / `--no-chrome` (`src/main.tsx:1012`) both graduate here.
    // `main.rs::resolve_chrome_startup` is the startup reader of the same pair:
    // it evaluates `shouldEnableClaudeInChrome` (which honours `--no-chrome` as
    // a veto of the explicit arm), the claude.ai subscriber check, and
    // `shouldAutoEnableClaudeInChrome`, then runs the r136 setup and threads its
    // entry, tool grants and prompt into the session. The slash surface keeps
    // `SlashState.chrome_flag` for `/chrome` and the swarm forwarders.
    //
    // `--no-chrome` deliberately does NOT veto the auto-enable arm: legacy's
    // `shouldAutoEnableClaudeInChrome` never reads the flag override, and
    // `main.tsx:1538` computes auto-enable from `!enableClaudeInChrome`. The
    // startup hook reproduces that order rather than inventing a stronger veto.
    let _chrome_flags_are_honored_by_the_startup_hook = options.chrome || options.no_chrome;
    // Reject options without an actual executable path before provider setup.
    for (used, name) in [
        (options.bg, "--bg"),
        (options.background, "--background"),
        // `--remote` is NOT in this table: legacy declares it as an option with
        // an optional description (`src/main.tsx:1269,3361,3415`), and the
        // remote-create path in `main.rs` is its implementation.
        (options.daemon_worker, "--daemon-worker"),
        (options.update, "--update"),
        (options.upgrade, "--upgrade"),
        (options.tmux, "--tmux"),
    ] {
        if used {
            return Err(invalid(format!("{name} is unavailable in the Rust CLI")));
        }
    }
    if options.continue_session && options.resume.is_some() {
        return Err(invalid("--continue and --resume cannot be combined"));
    }
    if options.session_id.is_some()
        && (options.resume.is_some() || options.continue_session)
        && !options.fork_session
    {
        return Err(invalid(
            "--session-id with --resume or --continue requires --fork-session",
        ));
    }
    validate_system_prompt_files(options)?;
    validate_settings_source(options.settings.as_deref())
}

/// A service command (`mcp`, `plugin`, `auth`, `agents`, `doctor`, `update`, …)
/// was parsed, so legacy dispatches that subcommand's action instead of the
/// default session action. Measured behaviour (legacy under bun, isolated HOME;
/// captures in `/e/tmp-a6/l6d-matrix{,2,3}.tsv`):
///
/// * `--plugin-dir . mcp list`, `--plugin-dir=. plugin list`, `--plugin-dir=…
///   --continue`, `--model`, `--permission-mode`, `--session-id`, `--resume=…`,
///   `--fork-session [--continue]`, `--output-format json`,
///   `--no-session-persistence`, `--system-prompt`, `--json-schema`,
///   `--input-format=stream-json`, `--include-partial-messages`,
///   `--replay-user-messages`, `--max-turns 0`, `--worktree=…`,
///   `--mcp-config={…}` and `--settings {}` all exit 0 with the subcommand's
///   own output: the subcommand action reads none of them. So none of those may
///   be refused here. (Space-form variadic flags such as `--tools Read mcp list`
///   never reach this function — they swallow `mcp list` as values, so no
///   command is parsed.)
/// * `-p mcp list` / `--print plugin list` exit 1: legacy skips
///   subcommand registration entirely in print mode (`src/main.tsx:3881-3896`),
///   so the tokens are prompt operands and commander refuses the second
///   (`error: too many arguments. Expected 1 argument but got 2.`). Print mode
///   therefore cannot dispatch a service command and this shape stays refused.
///   EXCEPT `open`: a `cc://` token makes legacy skip its print shortcut
///   (`isPrintMode && !isCcUrl`) and register subcommands, so `open` is parsed
///   and its handler decides; print+`open` is not refused here.
///   (`mcp list -p` is refused by legacy for the same argv-scan reason, but
///   Rust's subcommand grammar puts the trailing `-p` in `GenericArgs.args`,
///   so this layer cannot see it — a parser-shape gap in `cli_args.rs`.)
/// * `--settings ZZmissing.json mcp list` exits 1 with
///   `Error: Settings file not found: ZZmissing.json`: settings are read by
///   `init()` inside the `preAction` hook, which runs for subcommands. That
///   check must keep firing.
/// * Missing `--add-dir` directories, missing `--system-prompt-file` paths,
///   `--max-turns 0`, stream-json pairing and session-persistence rules are all
///   validated only inside the default action, so a subcommand never sees them
///   (measured: every one of those argv shapes exits 0).
///
/// `--provider`, `--api-format`, `--base-url`, `--max-tokens`, `--hooks-config`,
/// `--migrate-session` and `--rewind-to` are Rust extensions with no legacy
/// declaration; legacy answers `error: unknown option '<flag>'` for any argv.
/// They stay refused rather than being silently ignored.
fn validate_service_command(options: &Options) -> Result<(), ValidationError> {
    // `open` is the one subcommand print mode still parses: legacy's print
    // shortcut is `isPrintMode && !isCcUrl` (`src/main.tsx:3888-3896`), so a
    // `cc://` token keeps subcommand registration alive and the URL is rewritten
    // to `open <url> …` first (Rust: `direct_connect::rewrite_connect_argv`,
    // main.rs:1365). Validation must not preempt the open handler's own decision
    // (it decides whether its `-p` spelling is usable). Measured: the explicit
    // `-p open cc://host -p hi` shape is parsed by legacy and then refused for
    // arity, not by the print shortcut.
    let print_reaches_dispatch = matches!(
        options.command.as_ref(),
        Some(crate::cli_args::Command::Open(_))
    );
    if options.print && !print_reaches_dispatch {
        return Err(invalid("service commands cannot be combined with --print"));
    }
    for (used, name) in [
        (options.api_format.is_some(), "--api-format"),
        (options.provider.is_some(), "--provider"),
        (options.base_url.is_some(), "--base-url"),
        (options.max_tokens.is_some(), "--max-tokens"),
        (options.hooks_config.is_some(), "--hooks-config"),
        (options.migrate_session.is_some(), "--migrate-session"),
        (options.rewind_to.is_some(), "--rewind-to"),
    ] {
        if used {
            return Err(invalid(format!(
                "{name} cannot be combined with a service command"
            )));
        }
    }
    validate_settings_source(options.settings.as_deref())
}

/// Legacy's system-prompt file handling (`src/main.tsx:1348-1389`) resolves the
/// flag and reads it before the run starts; a missing file exits 1 with
/// `Error: <label> file not found: <resolved>` from the CLI's own exit path, not
/// the generic `claudex:` runtime prefix. The read itself stays in
/// `main::system_prompt` — this only reproduces the not-found arm at the same
/// pre-run point.
fn validate_system_prompt_files(options: &Options) -> Result<(), ValidationError> {
    for (path, label) in [
        (
            options.system_prompt_file.as_deref(),
            "System prompt file not found",
        ),
        (
            options.append_system_prompt_file.as_deref(),
            "Append system prompt file not found",
        ),
    ] {
        let Some(path) = path else { continue };
        let resolved = resolved_lexical_path(Path::new(path));
        // Only ENOENT takes this arm in legacy; an existing-but-unreadable
        // path reports its own read error later.
        if !resolved.exists() {
            return Err(ValidationError::red(format!(
                "{label}: {}",
                resolved.display()
            )));
        }
    }
    Ok(())
}

/// Node `path.resolve`'s lexical normalization for one path: make it absolute
/// against the cwd, drop `.` components and collapse `..` without touching the
/// filesystem (the file may not exist).
fn resolved_lexical_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Legacy's `isNonInteractive` (`src/main.tsx:806-809`): `--print`,
/// `--init-only`, `--sdk-url`, or a stdout that is not a TTY. Read from
/// **stdout**, not stdin. `--sdk-url` is a presence test here, matching
/// legacy's raw `startsWith('--sdk-url')` scan even for an empty value. The
/// caller-visible seam stays the `Options` struct plus the real stdout
/// tty-ness, matching `main.rs::session_is_non_interactive`.
fn is_non_interactive_session(options: &Options) -> bool {
    is_non_interactive_session_with_stdout(options, std::io::stdout().is_terminal())
}

/// [`is_non_interactive_session`] with the stdout tty-ness injected, so the
/// TTY half of legacy's four-term OR is assertable without a terminal.
fn is_non_interactive_session_with_stdout(options: &Options, stdout_is_terminal: bool) -> bool {
    options.print || options.init_only || options.sdk_url.is_some() || !stdout_is_terminal
}

/// The `--no-session-persistence` gate (`src/main.tsx:1861-1865`): the MESSAGE
/// is verbatim; the predicate is legacy's `isNonInteractiveSession`
/// (`src/main.tsx:806-809`), NOT `print && input == stream-json` as an
/// earlier version of this check claimed. Legacy rejects only when the run is
/// INTERACTIVE: a piped-stdout run (`!process.stdout.isTTY`) and an
/// `--init-only` run are both non-interactive there, so both are ACCEPTED
/// with `--no-session-persistence`, while the old predicate rejected both
/// unless `--input-format=stream-json` was also passed (which legacy never
/// gates on). The old comment calling this block "verbatim" was false on the
/// predicate even though the text matched.
fn no_session_persistence_error(
    options: &Options,
    stdout_is_terminal: bool,
) -> Result<(), ValidationError> {
    if options.no_session_persistence
        && !is_non_interactive_session_with_stdout(options, stdout_is_terminal)
    {
        return Err(invalid(
            "--no-session-persistence can only be used with --print mode.",
        ));
    }
    Ok(())
}

/// Legacy's `eagerParseCliFlag('--setting-sources')` runs during module
/// evaluation, before commander can answer `--version`. Return the exact
/// user-facing line when that early read rejects the value; `None` preserves
/// the ordinary version fast path for absent/valid sources.
///
/// This intentionally mirrors eager parsing rather than using `Options`: the
/// first space-separated or `=`-separated occurrence wins, and even an
/// option-shaped next token is its value. In particular,
/// `--setting-sources --version` is an invalid source, not a version request.
pub fn eager_setting_sources_error(argv: &[String]) -> Option<String> {
    let value = argv.iter().skip(1).enumerate().find_map(|(index, token)| {
        token
            .strip_prefix("--setting-sources=")
            .map(str::to_owned)
            .or_else(|| {
                (token == "--setting-sources")
                    .then(|| argv.get(index + 2).cloned())
                    .flatten()
            })
    })?;
    crate::config::parse_setting_sources_flag(&value)
        .err()
        .map(|message| format!("Error processing --setting-sources: {message}"))
}

fn validate_settings_source(value: Option<&str>) -> Result<(), ValidationError> {
    let Some(value) = value else { return Ok(()) };
    // Legacy `if (settingsFile)` (`src/main.tsx:505`) ignores an empty
    // `--settings` value rather than rejecting it.
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    // `looksLikeJson = trim().startsWith('{') && trim().endsWith('}')`
    // (`src/main.tsx:434-436`). A value that only starts with `{` is treated as
    // a FILE PATH, so its refusal is the missing-file sentence below rather
    // than a JSON parse error.
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        serde_json::from_str::<serde_json::Value>(trimmed)
            .map(|_| ())
            .map_err(|_| ValidationError::red("Invalid JSON provided to --settings"))
    } else {
        // A path: legacy resolves it and reads it immediately; ENOENT prints
        // `Error: Settings file not found: <resolved>` and exits 1
        // (`src/main.tsx:456-469`).
        let resolved = resolved_lexical_path(Path::new(trimmed));
        if !resolved.exists() {
            return Err(ValidationError::red(format!(
                "Settings file not found: {}",
                resolved.display()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Options {
        Options::try_parse_from(std::iter::once("claudex").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn stream_input_requires_stream_output_before_provider_setup() {
        let options = parse(&["--input-format", "stream-json", "--output-format", "text"]);
        // Verbatim legacy text (`src/main.tsx:1831`), single-dash
        // `output-format=` spelling included.
        assert_eq!(
            validate(&options).unwrap_err().to_string(),
            "--input-format=stream-json requires output-format=stream-json."
        );
    }

    #[test]
    fn partial_requires_stream_json_but_hook_events_does_not() {
        // `--verbose` is part of the FIXTURE, not the assertion: `print.ts:787`
        // makes `--print --output-format stream-json` invalid without it, so a
        // fixture without it would be rejected for the wrong reason and this
        // test would stop testing the partial/hook rules it is about.
        let partial = parse(&[
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
        ]);
        assert!(validate(&partial).is_ok());
        // The asymmetry is the point, and it is legacy's: `includePartialMessages`
        // is validated at `main.tsx:1853-1859`, `includeHookEvents` is validated
        // NOWHERE (only consumer is `main.tsx:1237`, which just sets a flag).
        // Re-adding a hook-events gate fails this half.
        assert!(
            validate(&parse(&["-p", "--include-partial-messages"]))
                .unwrap_err()
                .to_string()
                .contains("--include-partial-messages requires --print")
        );
        for hook_only in [
            vec!["-p", "--include-hook-events"],
            vec!["-p", "--include-hook-events", "--output-format", "text"],
            vec!["--include-hook-events"],
        ] {
            assert!(
                validate(&parse(&hook_only)).is_ok(),
                "`{hook_only:?}` must not be rejected: legacy has no such validation"
            );
        }
        assert!(
            validate(&parse(&[
                "-p",
                "--verbose",
                "--output-format",
                "stream-json",
                "--hooks-config",
                "hooks.json",
                "--include-hook-events"
            ]))
            .is_ok()
        );
        assert!(
            validate(&parse(&[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--replay-user-messages"
            ]))
            .is_ok()
        );
        // Verbatim legacy text (`src/main.tsx:1848`).
        assert_eq!(
            validate(&parse(&["--replay-user-messages"]))
                .unwrap_err()
                .to_string(),
            "--replay-user-messages requires both --input-format=stream-json and --output-format=stream-json."
        );
        // Verbatim legacy text (`src/main.tsx:1856`).
        assert_eq!(
            validate(&parse(&["--include-partial-messages"]))
                .unwrap_err()
                .to_string(),
            "--include-partial-messages requires --print and --output-format=stream-json."
        );
    }

    /// `src/cli/print.ts:787-793`. Verbatim text to stderr with exit 1, which is
    /// what `main()` does for a `ValidationError`.
    ///
    /// Gated on `--print` because that is where legacy puts the check: the print
    /// flow is entered at `src/main.tsx:3889-3891` on `-p`/`--print` (minus
    /// `cc://` URLs, which are rewritten to `open` before that check), so a
    /// stream-json run WITHOUT `--print` never reaches this line and is not
    /// rejected here either.
    #[test]
    fn print_with_stream_json_requires_verbose() {
        assert_eq!(
            validate(&parse(&["-p", "--output-format", "stream-json"]))
                .unwrap_err()
                .to_string(),
            "When using --print, --output-format=stream-json requires --verbose"
        );
        assert!(
            validate(&parse(&[
                "-p",
                "--verbose",
                "--output-format",
                "stream-json"
            ]))
            .is_ok()
        );
        // A neighbouring flag that also reads as "more output" is not a
        // substitute, and `--debug-file`'s path must not be mistaken for one.
        assert!(
            validate(&parse(&[
                "-p",
                "--output-format",
                "stream-json",
                "--debug-file",
                "d.log"
            ]))
            .is_err()
        );
        // Not the print flow: the streaming-input shape the fixtures use, which
        // none of them pairs with `--verbose`.
        assert!(
            validate(&parse(&[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json"
            ]))
            .is_ok()
        );
        // The requirement is stream-json's alone; `json` is unaffected either
        // way.
        assert!(validate(&parse(&["-p", "--output-format", "json"])).is_ok());
        assert!(validate(&parse(&["-p", "--verbose", "--output-format", "json"])).is_ok());
    }

    #[test]
    fn persistence_and_system_prompt_constraints_are_checked() {
        // Verbatim legacy text (`src/main.tsx:1863`). The rejection requires an
        // INTERACTIVE run: a TTY stdout. It cannot use a bare
        // `--no-session-persistence` argv (a test runner's stdout is a pipe,
        // which IS non-interactive in legacy too, so that argv is accepted —
        // measured: `called Result::unwrap_err() on an Ok value`). Each arm
        // is pinned through the test-only (Options, stdout_is_terminal) seam
        // so the TTY half does not depend on the runner's own stdout.
        // Accepted runs: piped stdout, `-p`, `--init-only`, stream-json input.
        // Rejected run: a TTY stdout with none of the other terms.
        let piped = parse(&["--no-session-persistence"]);
        assert!(is_non_interactive_session_with_stdout(&piped, false));
        assert!(is_non_interactive_session(&piped)); // runner stdout is piped too
        assert!(validate(&piped).is_ok());

        let init_only = parse(&["--init-only", "--no-session-persistence"]);
        assert!(is_non_interactive_session_with_stdout(&init_only, true));
        assert!(validate(&init_only).is_ok());

        let printed = parse(&["-p", "--no-session-persistence"]);
        assert!(is_non_interactive_session_with_stdout(&printed, true));
        assert!(validate(&printed).is_ok());

        let streamed = parse(&[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--no-session-persistence",
        ]);
        assert!(is_non_interactive_session_with_stdout(&streamed, false));
        assert!(validate(&streamed).is_ok());

        let interactive = parse(&["--no-session-persistence"]);
        assert!(!is_non_interactive_session_with_stdout(&interactive, true));
        assert_eq!(
            no_session_persistence_error(&interactive, true)
                .unwrap_err()
                .to_string(),
            "--no-session-persistence can only be used with --print mode."
        );
        assert!(no_session_persistence_error(&piped, false).is_ok());
        let prompts = parse(&["--system-prompt", "a", "--system-prompt-file", "b"]);
        assert!(validate(&prompts).is_err());
    }

    #[test]
    fn settings_source_accepts_json_and_ignores_empty() {
        assert!(validate_settings_source(Some(r#"{"model":"m"}"#)).is_ok());
        // Legacy `if (settingsFile)` (`src/main.tsx:505`) ignores an empty or
        // whitespace-only value instead of rejecting it.
        assert!(validate_settings_source(Some(" ")).is_ok());
        assert_eq!(
            validate_settings_source(Some("{bad}"))
                .unwrap_err()
                .to_string(),
            "Invalid JSON provided to --settings"
        );
        // `looksLikeJson` needs BOTH braces (`src/main.tsx:434-436`); a lone
        // `{` is a file path, so its missing-file error is the legacy one.
        assert!(
            validate_settings_source(Some("{"))
                .unwrap_err()
                .to_string()
                .starts_with("Settings file not found: ")
        );
    }

    #[test]
    fn chrome_flags_are_accepted_by_validation() {
        for args in [&["--chrome"][..], &["--no-chrome"][..]] {
            assert!(
                validate(&parse(args)).is_ok(),
                "{args:?} must reach the startup hook"
            );
        }
    }

    #[test]
    fn unimplemented_options_fail_before_loading_provider_configuration() {
        let cases: &[(&[&str], &str)] = &[
            (&["--tmux"], "--tmux"),
            (&["--update", "-p", "hello"], "--update"),
        ];
        for (args, expected) in cases {
            let error = validate(&parse(args)).unwrap_err().to_string();
            assert!(
                error.contains(expected) && error.contains("unavailable"),
                "{args:?}: {error}"
            );
        }
    }

    #[test]
    fn provider_names_are_validated_against_the_wire_families() {
        for name in [
            "anthropic",
            "openai",
            "openai-responses",
            "gemini",
            "bedrock",
            "vertex",
        ] {
            assert!(
                validate(&parse(&["--provider", name, "-p", "hello"])).is_ok(),
                "{name}"
            );
        }
        let error = validate(&parse(&["--provider", "bogus", "-p", "hello"]))
            .unwrap_err()
            .to_string();
        assert!(error.contains("--provider must be"), "{error}");
        // A service command may not silently ignore a provider override.
        assert!(validate(&parse(&["--provider", "gemini", "doctor"])).is_err());
        assert!(
            validate(&parse(&[
                "--migrate-session",
                "x.jsonl",
                "--provider",
                "gemini"
            ]))
            .is_err()
        );
    }

    #[test]
    fn max_turns_must_be_positive() {
        assert!(validate(&parse(&["--max-turns", "0"])).is_err());
        assert!(validate(&parse(&["--max-turns", "1"])).is_ok());
    }

    #[test]
    fn thinking_modes_are_validated() {
        assert!(validate(&parse(&["--thinking", "enabled"])).is_ok());
        assert!(validate(&parse(&["--thinking", "adaptive"])).is_ok());
        assert!(validate(&parse(&["--thinking", "disabled"])).is_ok());
        // This line used to read `validate(&parse(&["--thinking", "invalid"]))
        // .is_err()`. The rejection moved one layer down when `--thinking`
        // acquired a `value_parser` (see `cli_args::parse_thinking_mode` and the
        // D1 per-occurrence finding), so `parse()` now refuses that argv and this
        // module's `parse` helper — which `unwrap`s — panics before `validate` is
        // reached. Coverage is kept at BOTH layers rather than dropped: the argv
        // form is asserted to fail parsing in `cli_args`, and the backstop's
        // rejection is asserted here on a directly-assigned value.
        assert!(
            Options::try_parse_from(["claudex", "--thinking", "invalid"]).is_err(),
            "the parser must refuse a value outside legacy's .choices"
        );
        let mut options = parse(&["--thinking", "enabled"]);
        options.thinking = Some("invalid".to_owned());
        assert!(validate(&options).is_err());
        assert_eq!(
            validate(&options).unwrap_err().to_string(),
            "--thinking must be enabled, adaptive, or disabled"
        );
    }

    /// Legacy's argParser (`src/main.tsx:999-1006`) lowercases FIRST and only
    /// then tests membership, and its allowed list is
    /// `['low','medium','high','max']` — `auto` is NOT in it. Measured against
    /// commander 13.1.0 with that exact declaration: `--effort HIGH` and
    /// `--effort Max` arrive as `high`/`max`, while `--effort auto` fails with
    /// `argument 'auto' is invalid. It must be one of: low, medium, high, max`
    /// (`.loop/r51-lanes/r51-legacy-parser-oracle.txt`). Before this lane the
    /// comparison here was case-SENSITIVE (so `HIGH` failed here and worked in
    /// legacy) and included `auto` (so it worked here and failed in legacy) —
    /// wrong in both directions at once.
    ///
    /// The argv half of that now lives one layer down, in
    /// `cli_args::parse_effort_value`, because commander runs its argParser per
    /// OCCURRENCE and that is the only seam which still rejects an overridden
    /// bad value (`--effort bogus --effort high`, see
    /// `.loop/r51-lanes/r51-lastwins-oracle.txt`). What this check guards is the
    /// route that bypasses the parser entirely: `main.rs:2108` assigns this same
    /// field from the `/effort` slash command. Hence direct assignment below —
    /// `parse()` can no longer produce an invalid effort at all.
    #[test]
    fn effort_accepts_the_four_legacy_levels_in_any_case() {
        for argv in [
            vec!["--effort", "low"],
            vec!["--effort", "medium"],
            vec!["--effort", "high"],
            vec!["--effort", "max"],
            vec!["--effort", "HIGH"],
            vec!["--effort", "Max"],
            vec!["--effort", "HiGh"],
        ] {
            assert!(validate(&parse(&argv)).is_ok(), "{argv:?} must be accepted");
        }
        // The /effort route: raw, unnormalised, never through a value_parser.
        let mut options = parse(&["--effort", "low"]);
        for raw in ["HIGH", "Max", "MEDIUM", "high"] {
            options.effort = Some(raw.to_owned());
            assert!(
                validate(&options).is_ok(),
                "the /effort route must accept {raw} (--effort is not involved)"
            );
        }
    }

    /// The backstop's rejection half, on the same non-parser route. The argv
    /// equivalents (`--effort auto`, `--effort bogus`, `--effort "  high  "`) are
    /// now refused by `cli_args::parse_effort_value` and asserted there, because
    /// `parse()` in this module `unwrap`s and would panic rather than reach here.
    #[test]
    fn effort_rejects_auto_which_legacy_never_admitted() {
        let mut options = parse(&["--effort", "low"]);
        for raw in ["auto", "AUTO", "none", "bogus", "", "  high  ", "highest"] {
            options.effort = Some(raw.to_owned());
            let error =
                validate(&options).expect_err(&format!("`{raw}` is not a legacy --effort value"));
            assert_eq!(
                error.to_string(),
                "--effort must be low, medium, high, or max",
                "the message must not keep advertising a fifth value legacy rejects"
            );
        }
        // `auto` stays valid for the /effort COMMAND — a different surface, in a
        // file this lane does not own. Pinned so nobody "fixes" the command too.
        assert_eq!(
            crate::commands::normalize_effort("auto")
                .expect("/effort auto is a valid command argument")
                .as_deref(),
            None,
            "`auto` must stay valid for /effort while being invalid for --effort"
        );
    }

    #[test]
    fn add_dir_accepts_existing_directories_and_rejects_missing_paths() {
        let directory = tempfile::tempdir().unwrap();
        let value = directory.path().to_string_lossy().to_string();
        assert!(validate(&parse(&["--add-dir", &value])).is_ok());
        let error = validate(&parse(&["--add-dir", "missing"])).unwrap_err();
        assert!(error.to_string().contains("existing directory"));
    }

    #[test]
    fn session_combinations_cannot_silently_ignore_arguments() {
        for args in [
            &["-c", "-r", "existing"][..],
            &["--session-id", "new", "-c"][..],
        ] {
            assert!(validate(&parse(args)).is_err(), "{args:?}");
        }
        assert!(validate(&parse(&["--resume", ""])).is_ok());
        assert!(validate(&parse(&["-r", "existing"])).is_ok());
        assert!(validate(&parse(&["--permission-mode", "default"])).is_ok());
        // cli-039: legacy accepts `--fork-session` without --resume/--continue.
        assert!(validate(&parse(&["--fork-session", "-p", "x"])).is_ok());
        // cli-020: `--chrome --no-chrome` has no conflict declaration in legacy.
        assert!(validate(&parse(&["--chrome", "--no-chrome", "-p", "x"])).is_ok());
        assert!(
            validate(&parse(&[
                "-r",
                "existing",
                "--fork-session",
                "--session-id",
                "new"
            ]))
            .is_ok()
        );
        for args in [
            &["--migrate-session", "old.jsonl", "--no-session-persistence"][..],
            &["--migrate-session", "old.jsonl", "-c"][..],
            &["--migrate-session", "old.jsonl", "--fork-session"][..],
            &["--migrate-session", "old.jsonl", "--worktree", "topic"][..],
            &["--no-session-persistence", "--rewind-to", "0", "-p", "x"][..],
            &["--rewind-to", "0", "-p", "x"][..],
            &["-r", "old", "--fork-session", "--rewind-to", "0", "-p", "x"][..],
        ] {
            assert!(validate(&parse(args)).is_err(), "{args:?}");
        }
        // `--worktree=topic config`: a service command runs and ignores the
        // session flag, which is legacy's shape (its `config` has no
        // subcommand, but every flag measured against a dispatched subcommand
        // is ignored — see `service_commands_ignore_session_flags_like_legacy`).
        assert!(validate(&parse(&["--worktree=topic", "config"])).is_ok());
    }

    #[test]
    fn reserved_mcp_name_in_mcp_config_is_fatal_and_sdk_is_exempt() {
        let dir = tempfile::tempdir().expect("tempdir");
        let reserved = dir.path().join("reserved.json");
        std::fs::write(
            &reserved,
            r#"{"mcpServers":{"claude-in-chrome":{"command":"node"}}}"#,
        )
        .expect("reserved config");
        let options = parse(&["--mcp-config", reserved.to_str().expect("path")]);
        assert_eq!(
            validate(&options).unwrap_err().to_string(),
            "Invalid MCP configuration: \"claude-in-chrome\" is a reserved MCP name."
        );

        let sdk = dir.path().join("sdk.json");
        std::fs::write(
            &sdk,
            r#"{"mcpServers":{"claude-in-chrome":{"type":"sdk"}}}"#,
        )
        .expect("sdk config");
        let options = parse(&["--mcp-config", sdk.to_str().expect("path")]);
        assert!(validate(&options).is_ok(), "sdk entries are exempt");

        let normal = dir.path().join("normal.json");
        std::fs::write(&normal, r#"{"mcpServers":{"linear":{"command":"npx"}}}"#)
            .expect("normal config");
        let options = parse(&["--mcp-config", normal.to_str().expect("path")]);
        assert!(validate(&options).is_ok());
    }

    /// The INLINE spelling of `--mcp-config` must reach the reserved-name check
    /// too. Before this was pinned, the validator read every item with
    /// `fs::read_to_string`, so an inline document silently fell through to
    /// provider auth with no message while the same content in a FILE produced
    /// the fatal one — a missing-message divergence rather than a spawn.
    ///
    /// Driven through the parser rather than by hand-building `Options`, so what
    /// is asserted is the value the CLI would actually see.
    #[test]
    fn reserved_mcp_name_is_fatal_for_the_inline_spelling_too() {
        let inline = r#"{"mcpServers":{"claude-in-chrome":{"command":"node"}}}"#;
        let options = parse(&["--mcp-config", inline]);
        assert_eq!(options.mcp_config, vec![inline.to_owned()]);
        assert_eq!(
            validate(&options).unwrap_err().to_string(),
            "Invalid MCP configuration: \"claude-in-chrome\" is a reserved MCP name."
        );

        let exempt = r#"{"mcpServers":{"claude-in-chrome":{"type":"sdk"}}}"#;
        let options = parse(&["--mcp-config", exempt]);
        assert!(
            validate(&options).is_ok(),
            "the inline sdk form is exempt exactly like the file form"
        );

        // A well-formed inline document with no reserved name must pass, so the
        // test cannot go green by rejecting every inline value.
        let ordinary = r#"{"mcpServers":{"linear":{"command":"npx"}}}"#;
        assert!(validate(&parse(&["--mcp-config", ordinary])).is_ok());

        // `null` parses as JSON but is falsy, so legacy's `if (parsedJson)` sends
        // it down the PATH branch. It is not a document, and must not be fatal.
        assert!(validate(&parse(&["--mcp-config", "null"])).is_ok());
    }

    #[test]
    fn colour_flag_follows_legacy_chalk_usage() {
        let red_system_prompt = validate(&parse(&[
            "--system-prompt",
            "a",
            "--system-prompt-file",
            "b",
        ]))
        .unwrap_err();
        assert!(red_system_prompt.is_red(), "{red_system_prompt:?}");

        let red_append = validate(&parse(&[
            "--append-system-prompt",
            "a",
            "--append-system-prompt-file",
            "b",
        ]))
        .unwrap_err();
        assert!(red_append.is_red(), "{red_append:?}");

        let red_settings = validate(&parse(&["--settings", r#"{"a":}"#])).unwrap_err();
        assert!(red_settings.is_red(), "{red_settings:?}");

        let red_settings_file = validate(&parse(&["--settings", "{not-a-file"])).unwrap_err();
        assert!(red_settings_file.is_red(), "{red_settings_file:?}");

        let plain = validate(&parse(&[
            "--input-format",
            "stream-json",
            "--output-format",
            "text",
        ]))
        .unwrap_err();
        assert!(!plain.is_red(), "{plain:?}");
    }

    /// V-PLUGIN-DIR-MCP (gh-33508): legacy's `preAction` hook runs for every
    /// subcommand, but the subcommand's own action never reads the root session
    /// flags, so all of them are accepted and ignored. Every argv below was
    /// measured on the legacy binary with bun (isolated HOME) and exits 0 with
    /// the subcommand's own output; captures in `/e/tmp-a6/l6d-matrix*.tsv`.
    #[test]
    fn service_commands_ignore_session_flags_like_legacy() {
        for args in [
            &["--plugin-dir", ".", "mcp", "list"][..],
            &["--plugin-dir=.", "plugin", "list"][..],
            &["--plugin-dir=.", "--continue", "mcp", "list"][..],
            &["--plugin-dir=.", "--model", "sonnet", "mcp", "list"][..],
            &["--continue", "mcp", "list"][..],
            &["--fork-session", "mcp", "list"][..],
            &["--fork-session", "--continue", "mcp", "list"][..],
            &["--model", "sonnet", "mcp", "list"][..],
            &["--permission-mode", "plan", "mcp", "list"][..],
            &[
                "--session-id",
                "11111111-1111-4111-8111-111111111111",
                "mcp",
                "list",
            ][..],
            &["--resume=abc", "mcp", "list"][..],
            &[
                "--session-id",
                "11111111-1111-4111-8111-111111111111",
                "--resume=abc",
                "mcp",
                "list",
            ][..],
            &["--output-format", "json", "mcp", "list"][..],
            &["--no-session-persistence", "mcp", "list"][..],
            &["--system-prompt", "hi", "mcp", "list"][..],
            &["--json-schema", "{}", "mcp", "list"][..],
            &["--input-format=stream-json", "mcp", "list"][..],
            &["--include-partial-messages", "mcp", "list"][..],
            &["--replay-user-messages", "mcp", "list"][..],
            &["--include-hook-events", "mcp", "list"][..],
            &["--max-turns", "0", "mcp", "list"][..],
            &["--worktree=topic", "mcp", "list"][..],
            &["--add-dir=missing", "mcp", "list"][..],
            &["--system-prompt-file=missing.txt", "mcp", "list"][..],
            // `=` stops a variadic at one value, so the subcommand survives
            // (measured: legacy rc 0). Space form swallows it and never reaches
            // validation, which is why this one is listed by spelling.
            &["--tools=Read", "mcp", "list"][..],
        ] {
            assert!(
                validate(&parse(args)).is_ok(),
                "{args:?} must be accepted: legacy dispatches the subcommand and ignores the flag"
            );
        }
    }

    /// The complement of the test above: the shapes legacy really refuses.
    ///
    /// Print mode never registers subcommands (`src/main.tsx:3881-3896`), so
    /// `-p mcp list` is a prompt plus a second operand and commander exits 1
    /// with `error: too many arguments. Expected 1 argument but got 2.`
    /// (measured for `-p mcp list` and `--print plugin list`).
    ///
    /// NOT covered: `mcp list -p` is also refused by legacy (its `isPrintMode`
    /// scans the whole argv) but Rust's subcommand grammar collects trailing
    /// hyphen tokens into `GenericArgs.args`, so `options.print` is false and
    /// this layer cannot see it. That is a parser-shape divergence in
    /// `cli_args.rs`, not a validation decision.
    #[test]
    fn print_mode_cannot_dispatch_a_service_command() {
        for args in [
            &["-p", "mcp", "list"][..],
            &["--print", "plugin", "list"][..],
        ] {
            assert!(validate(&parse(args)).is_err(), "{args:?}");
        }
        // `open` is the exception: a cc URL keeps legacy's subcommand
        // registration alive in print mode, so the open handler decides.
        assert!(validate(&parse(&["-p", "open", "cc://host", "hi"])).is_ok());
    }

    /// `--settings` is read inside the `preAction` hook, which DOES run for
    /// subcommands: measured `--settings=ZZmissing.json mcp list` exits 1 with
    /// `Error: Settings file not found: ZZmissing.json` on legacy. The Rust-only
    /// switches below have no legacy spelling at all (unknown option in any
    /// argv), so a service command must not silently swallow them.
    #[test]
    fn service_command_keeps_settings_and_rust_only_refusals() {
        assert!(validate(&parse(&["--settings=ZZmissing.json", "mcp", "list"])).is_err());
        for args in [
            &["--provider", "gemini", "doctor"][..],
            &["--api-format", "openai", "mcp", "list"][..],
            &["--base-url", "http://127.0.0.1:1", "mcp", "list"][..],
            &["--max-tokens", "5", "mcp", "list"][..],
            &["--hooks-config", "hooks.json", "mcp", "list"][..],
            &["--migrate-session", "x.jsonl", "mcp", "list"][..],
            &["--rewind-to", "0", "mcp", "list"][..],
        ] {
            assert!(validate(&parse(args)).is_err(), "{args:?}");
        }
    }
}
