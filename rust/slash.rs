use anyhow::{Result, bail};

use crate::command_registry::{self, Availability};

// `/insights` lives in `rust/insights.rs`. This lane does not own `main.rs`, so
// the module is declared at its dispatch site instead of the crate root; the
// module path is therefore `crate::slash::insights`. Moving the declaration to
// `main.rs` later only requires changing the `insights::` call sites below.
#[path = "insights.rs"]
pub(crate) mod insights;

#[derive(Debug, PartialEq, Eq)]
pub struct Parsed<'a> {
    pub name: &'a str,
    pub arguments: &'a str,
    pub is_mcp: bool,
}

/// The marker legacy appends to every MCP prompt's `userFacingName()`
/// (`src/services/mcp/client.ts:2063`) and the one the parser strips back off
/// (`src/utils/slashCommandParsing.ts:45-50`). Kept as a constant because the
/// listing, the parse and the resolution all have to spell it identically.
const MCP_COMMAND_MARKER: &str = " (MCP)";

/// The slash surface a headless (`-p`) legacy run advertises in
/// `system/init` and is willing to execute.
///
/// Legacy filters its interactive command catalog down to this list before a
/// print-mode query starts; anything else takes the unknown-skill path and
/// yields `result: "Unknown skill: <name>"` (probed 2026-11-24 against
/// `src/bootstrap-entry.ts -p "/status" --output-format stream-json
/// --verbose`). The order is legacy's wire order and is also the order this
/// port emits, so a consumer diffing the array sees identical bytes.
pub const HEADLESS_SLASH_COMMANDS: [&str; 15] = [
    "update-config",
    "debug",
    "simplify",
    "batch",
    "context-search",
    "compact",
    "context",
    "cost",
    "heapdump",
    "init",
    "pr-comments",
    "release-notes",
    "review",
    "security-review",
    "insights",
];

/// Is `name` part of the headless surface? Names are compared without the
/// leading slash, matching [`Parsed::name`].
pub fn headless_allows(name: &str) -> bool {
    HEADLESS_SLASH_COMMANDS.contains(&name)
}

/// The headless command name of `input`, or `None` when the input is not a
/// command at all.
///
/// `//text` is legacy's literal-prompt escape (it is sent to the model with a
/// single slash), so it must NOT be gated as a command the way `/text` is.
pub fn headless_command_name(input: &str) -> Option<&str> {
    let trimmed = input.trim();
    if trimmed.starts_with("//") {
        return None;
    }
    parse(trimmed).map(|parsed| parsed.name)
}

/// Return dynamic slash suggestions without executing a command.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn suggestions(prefix: &str) -> Result<Vec<command_registry::DiscoveredCommand>> {
    suggestions_in(&std::env::current_dir()?, prefix)
}

/// Injectable suggestion lookup used by terminal frontends and tests.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn suggestions_in(
    project: &std::path::Path,
    prefix: &str,
) -> Result<Vec<command_registry::DiscoveredCommand>> {
    suggestions_in_with_plugins(project, prefix, &[])
}

/// Injectable suggestion lookup including explicit session-only plugin dirs.
pub fn suggestions_in_with_plugins(
    project: &std::path::Path,
    prefix: &str,
    plugin_dirs: &[std::path::PathBuf],
) -> Result<Vec<command_registry::DiscoveredCommand>> {
    // `--disable-slash-commands` (`src/main.tsx:2627-2628`, `REPL.tsx:868-869`)
    // empties the command list the typeahead reads, so there is nothing to
    // suggest. No error: legacy renders an empty completion list.
    if crate::commands::slash_disable_slash_commands() {
        return Ok(Vec::new());
    }
    Ok(command_registry::suggestions_with_plugins(
        project,
        prefix,
        plugin_dirs,
    ))
}

/// Match the legacy literal-space parsing contract (tabs are not separators).
pub fn parse(input: &str) -> Option<Parsed<'_>> {
    // Match the legacy parser: trim surrounding whitespace, then preserve
    // tabs/newlines inside the command name or arguments as input data.
    let trimmed = input.trim();
    let body = trimmed.strip_prefix('/')?;
    let mut words = body.split(' ');
    let name = words.next()?;
    if name.is_empty() {
        return None;
    }
    let mut rest = &body[name.len()..];
    rest = rest.strip_prefix(' ').unwrap_or(rest);
    let is_mcp = rest.starts_with("(MCP) ") || rest == "(MCP)";
    let arguments = if is_mcp {
        rest.strip_prefix("(MCP)")
            .unwrap()
            .strip_prefix(' ')
            .unwrap_or("")
    } else {
        rest
    };
    Some(Parsed {
        name,
        arguments,
        is_mcp,
    })
}

/// The command breadcrumb legacy puts in its own user message before a
/// user-invocable prompt command's body: `formatSlashCommandLoadingMetadata`
/// (`src/utils/processUserInput/processSlashCommand.tsx:792-796`). The
/// `<command-args>` line appears only when the invocation carried arguments.
pub fn command_loading_metadata(name: &str, arguments: &str) -> String {
    let mut metadata =
        format!("<command-message>{name}</command-message>\n<command-name>/{name}</command-name>");
    if !arguments.is_empty() {
        metadata.push_str("\n<command-args>");
        metadata.push_str(arguments);
        metadata.push_str("</command-args>");
    }
    metadata
}

/// Expand one prompt-type command the way legacy's `processSlashCommand`
/// does: a metadata user message followed by the command body. Both are user
/// messages, and the API seam joins adjacent user turns by appending `"\n"` to
/// the previous text block (`src/utils/messages.ts:2505-2515`), so the
/// model-visible bytes are `metadata + "\n" + body`.
pub fn prompt_command(name: &str, arguments: &str, body: &str) -> Action {
    Action::Prompt(format!(
        "{}\n{body}",
        command_loading_metadata(name, arguments)
    ))
}

impl Eq for crate::skills::SkillInvocation {}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    NotSlash,
    Prompt(String),
    Skill(crate::skills::SkillInvocation),
    SetModel(String),
    Resume(Option<String>),
    Branch(String),
    Export(String),
    Rename(String),
    Copy(String),
    Provider(String),
    Status,
    Context,
    Diff,
    Plan(String),
    /// `/insights` runs its own model calls (`rust/insights.rs::generate`)
    /// instead of handing the aggregate to the main turn loop.
    Insights,
    Files,
    Cost,
    Doctor,
    /// Bare `/logs`: the read-only diagnostic log pane. The host snapshots
    /// `error_log`'s ring into it; there is no user input to validate, so it
    /// takes no argument.
    Logs,
    Agents,
    Memory,
    SessionMemory(String),
    Hooks,
    Config(String),
    Skills,
    Compact(String),
    Effort(String),
    Permissions,
    History(String),
    AddModel(String),
    RemoveModel(String),
    Tag(String),
    Rewind(String),
    Login,
    Quit,
    Clear,
    /// `/ide open`: the TUI mounts the multi-IDE selector; the text path
    /// (`main.rs`) still answers with the single/no-IDE sentences.
    IdeOpen,
    /// Bare `/ide`: connect the selected IDE's MCP server.
    Ide,
    /// `/mcp reconnect <NAME>`: the host tears down and reconnects the server.
    McpReconnect(String),
    /// `/mcp enable|disable [NAME|all]`: the config write plus the live
    /// disconnect/reconnect the interactive host owns.
    McpToggle {
        enabling: bool,
        target: Option<String>,
    },
    /// Bare `/mcp`: the read-only server menu in the TUI; print mode keeps the
    /// textual listing.
    McpMenu,
    Message(String),
    /// A local command failed before it could produce a prompt. Legacy's
    /// `processSlashCommand` catch returns the command input plus a user
    /// message carrying `<local-command-stderr>Error: {e}</local-command-stderr>`
    /// (`src/utils/processUserInput/processSlashCommand.tsx:747-758`), and the
    /// headless stream emits that user frame before the empty terminal
    /// `result`. The payload is the error text WITHOUT the tags; `main.rs`
    /// writes the frame. Today only `/security-review`'s `!` expansion failure
    /// reaches it (probed 2026-11-24, `.loop/parity-loop/probes/verify/slash/slash-068`).
    CommandStderr(String),
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn dispatch(input: &str, session_id: Option<&str>) -> Result<Action> {
    let project = std::env::current_dir()?;
    dispatch_in_with_plugins(input, session_id, &project, &[])
}

/// Build the state every wave command reads, so a handler never touches the
/// process environment for its own directories, session or credentials.
pub(crate) fn wave_state(session_id: Option<&str>) -> Result<crate::commands::SlashState> {
    let runtime_session = crate::commands::slash_session_id();
    let runtime_model = crate::commands::slash_model_override();
    let mut state = crate::commands::SlashState::resolve(
        &std::env::current_dir()?,
        session_id.or(runtime_session.as_deref()),
        runtime_model.as_deref(),
    )?;
    state.non_interactive = crate::commands::slash_non_interactive();
    // A test installs a throwaway configuration home so that dispatching a
    // writing or deleting command cannot touch the developer's real ~/.codeness.
    if let Some(home) = crate::commands::slash_config_home() {
        state = state.with_config_home(&home);
    }
    Ok(state)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn dispatch_in(input: &str, session_id: Option<&str>, project: &std::path::Path) -> Result<Action> {
    dispatch_in_with_plugins(input, session_id, project, &[])
}

/// Dispatch a slash action with explicit session-only plugin directories.
pub fn dispatch_with_plugins(
    input: &str,
    session_id: Option<&str>,
    plugin_dirs: &[std::path::PathBuf],
) -> Result<Action> {
    let project = std::env::current_dir()?;
    dispatch_in_with_plugins(input, session_id, &project, plugin_dirs)
}

fn dispatch_in_with_plugins(
    input: &str,
    session_id: Option<&str>,
    project: &std::path::Path,
    plugin_dirs: &[std::path::PathBuf],
) -> Result<Action> {
    let roots = crate::skills::skill_roots(project);
    dispatch_with_roots(input, session_id, project, plugin_dirs, &roots)
}

/// [`dispatch_in_with_plugins`] with the skill discovery roots supplied by the
/// caller. The roots are resolved once per dispatch and handed down, so the
/// `/` surface provably reads the same list the `Skill` tool reads.
fn dispatch_with_roots(
    input: &str,
    session_id: Option<&str>,
    project: &std::path::Path,
    plugin_dirs: &[std::path::PathBuf],
    roots: &[std::path::PathBuf],
) -> Result<Action> {
    if !input.trim().starts_with('/') {
        return Ok(Action::NotSlash);
    }
    // // sends a literal slash-starting prompt rather than running a command.
    if let Some(literal) = input.trim().strip_prefix("//") {
        return Ok(Action::Prompt(format!("/{literal}")));
    }
    if input.trim() == "/?" {
        // `--disable-slash-commands` empties the advertised surface: a listing
        // that named commands would advertise exactly what the flag disabled.
        if crate::commands::slash_disable_slash_commands() {
            return Ok(Action::Message(
                "Available slash commands:\n  (none)".to_owned(),
            ));
        }
        return Ok(Action::Message(command_listing_with_plugins(
            project,
            plugin_dirs,
        )?));
    }
    let parsed = parse(input).ok_or_else(|| anyhow::anyhow!("unknown slash command"))?;
    // Only the TUI's own keyboard submit may issue a SetBypass request.
    if parsed.name == "bypass" {
        if crate::commands::slash_disable_slash_commands() {
            bail!("unknown slash command /bypass");
        }
        bail!(
            "/bypass requires a local interactive TUI; type /bypass on or /bypass off at the prompt"
        );
    }
    // The `(MCP)` marker belongs to the command name rather than the arguments:
    // legacy re-attaches it while parsing (`slashCommandParsing.ts:45-50`) and
    // `findCommand` then matches it against `userFacingName()` or the `mcp__`
    // `Command.name` (`commands.ts:696-706`). Resolution therefore happens on
    // the marker-inclusive name, while an MCP command typed by its wire name
    // still resolves through the same catalog entry.
    let prompt_source = command_registry::mcp_prompt_source();
    let requested = if parsed.is_mcp {
        format!("{}{MCP_COMMAND_MARKER}", parsed.name)
    } else {
        parsed.name.to_owned()
    };
    // `--disable-slash-commands` (`src/main.tsx:2627-2628`): the catalog is
    // empty, so `hasCommand` fails for every name. Legacy then runs its
    // unknown-skill path for a command-looking name
    // (`processSlashCommand.tsx:333-363`) and sends a non-command-looking one
    // to the model. The dynamic arm below already implements the second half
    // (an existing file path becomes a prompt, then unknown skill), so here
    // the flag only skips catalog resolution.
    let command = if crate::commands::slash_disable_slash_commands() {
        None
    } else {
        command_registry::lookup_in_with_plugins_from(project, &requested, plugin_dirs, roots)
    };
    let Some(command) = command else {
        if parsed.is_mcp {
            // Legacy would fall through and send an unresolved `(MCP)` input to
            // the model as a plain prompt. This CLI deliberately never does
            // that, so report exactly why the marker resolved to nothing
            // instead of advertising a command that is not there.
            bail!(
                "/{requested} is unavailable: {}",
                mcp_resolution_prompt(prompt_source.as_deref())
            );
        }
        return dispatch_dynamic(input, &parsed, session_id, project, plugin_dirs, roots);
    };
    if command.is_mcp() {
        return dispatch_mcp_prompt(&command, prompt_source.as_deref(), parsed.arguments);
    }
    let availability = command.availability;
    if let Availability::Unavailable(reason) = availability {
        bail!("/{} is unavailable: {reason}", command.name);
    }
    // Project/plugin Markdown commands and skills are dynamic prompts. Route
    // them before built-in argument validation, preserving command arguments.
    if command.source != "builtin" {
        return dispatch_dynamic(input, &parsed, session_id, project, plugin_dirs, roots);
    }
    // Legacy has no argument gate: `processSlashCommand` hands the parsed
    // argument string to the handler unconditionally
    // (`src/utils/processUserInput/processSlashCommand.tsx:669` for `local`,
    // `:609-612` for `local-jsx`), so a handler that declares no argument
    // parameter drops what the user typed. Each built-in therefore declares
    // what it does with an argument in `command_registry::argument_policy`,
    // and only a command that declares `GateRefusal` is refused before its
    // handler runs.
    if !parsed.arguments.trim().is_empty()
        && command_registry::argument_policy(&command.name)
            == command_registry::ArgumentPolicy::GateRefusal
    {
        bail!(
            "/{} does not accept arguments in the Rust CLI",
            command.name
        );
    }
    match command.name.as_str() {
        "exit" => Ok(Action::Quit),
        "clear" => Ok(Action::Clear),
        "help" | "commands" => Ok(Action::Message(command_listing_with_plugins(
            project,
            plugin_dirs,
        )?)),
        "pwd" => Ok(Action::Message(
            std::env::current_dir()?.display().to_string(),
        )),
        "version" => Ok(Action::Message(format!(
            "CodeNess {}",
            env!("CARGO_PKG_VERSION")
        ))),
        "model" if parsed.arguments.trim().is_empty() => Ok(Action::Message(
            "Use `/model NAME` to switch the active model for this process.".into(),
        )),
        "model"
            if matches!(
                parsed.arguments.trim().to_ascii_lowercase().as_str(),
                "list"
                    | "show"
                    | "display"
                    | "current"
                    | "view"
                    | "get"
                    | "check"
                    | "describe"
                    | "info"
                    | "print"
                    | "version"
                    | "about"
                    | "status"
                    | "?"
            ) =>
        {
            let state = crate::commands::SlashState::resolve(
                project,
                session_id,
                crate::commands::slash_model_override().as_deref(),
            )?;
            Ok(Action::Message(crate::commands::model_info_text(&state)))
        }
        "model"
            if matches!(
                parsed.arguments.trim(),
                "help" | "-h" | "--help"
            ) =>
        {
            Ok(Action::Message(
                "Run /model to open the model selection menu, or /model [modelName] to set the model."
                    .into(),
            ))
        }
        "model" => Ok(Action::SetModel(parsed.arguments.trim().to_owned())),
        "resume" => Ok(Action::Resume(
            (!parsed.arguments.trim().is_empty()).then(|| parsed.arguments.trim().to_owned()),
        )),
        "branch" | "fork" => Ok(Action::Branch(parsed.arguments.trim().to_owned())),
        "export" => Ok(Action::Export(parsed.arguments.trim().to_owned())),
        "rename" => Ok(Action::Rename(parsed.arguments.trim().to_owned())),
        "copy" => Ok(Action::Copy(parsed.arguments.trim().to_owned())),
        "provider" => Ok(Action::Provider(parsed.arguments.trim().to_owned())),
        "status" => Ok(Action::Status),
        "release-notes" => Ok(Action::Message(
            command_registry::release_notes_text(project),
        )),
        "context" => Ok(Action::Context),
        "diff" => Ok(Action::Diff),
        "plan" => Ok(Action::Plan(parsed.arguments.trim().to_owned())),
        "files" => Ok(Action::Files),
        "init" => Ok(prompt_command(
            "init",
            parsed.arguments,
            crate::commands::init_prompt(),
        )),
        "review" => Ok(prompt_command(
            "review",
            parsed.arguments,
            &command_registry::review_prompt(parsed.arguments),
        )),
        "security-review" => match command_registry::security_review_prompt(&project) {
            Ok(prompt) => Ok(prompt_command(
                "security-review",
                parsed.arguments,
                &prompt,
            )),
            // Legacy prints the failure as a local-command-stderr user event and
            // returns an empty result at rc 0; it never aborts the process
            // (probed 2026-11-24, non-git cwd). `String(e)` on the JS Error
            // prepends its default name, so the frame text is `Error: {message}`.
            Err(error) => Ok(Action::CommandStderr(format!("Error: {error}"))),
        },
        "statusline" => Ok(prompt_command(
            "statusline",
            parsed.arguments,
            &command_registry::statusline_prompt(parsed.arguments),
        )),
        "init-verifiers" => Ok(prompt_command(
            "init-verifiers",
            parsed.arguments,
            command_registry::init_verifiers_prompt(),
        )),
        "output-style" => Ok(Action::Message(
            "/output-style has been deprecated. Use /config to change your output style, or set it in your settings file. Changes take effect on the next session.".into(),
        )),
        "skills" => Ok(Action::Skills),
        "compact" => Ok(Action::Compact(parsed.arguments.trim().to_owned())),
        "effort" => Ok(Action::Effort(parsed.arguments.trim().to_owned())),
        "permissions" | "allowed-tools" => Ok(Action::Permissions),
        "history" => Ok(Action::History(parsed.arguments.trim().to_owned())),
        "add-model" => Ok(Action::AddModel(parsed.arguments.trim().to_owned())),
        "remove-model" => Ok(Action::RemoveModel(parsed.arguments.trim().to_owned())),
        "tag" => Ok(Action::Tag(parsed.arguments.trim().to_owned())),
        "rewind" | "checkpoint" => Ok(Action::Rewind(parsed.arguments.trim().to_owned())),
        "login" => {
            // Legacy `isEnabled: () => !isEnvTruthy(process.env.DISABLE_LOGIN_COMMAND)`
            // (`src/commands/login/index.ts:11`): the gated command is neither
            // advertised nor invocable, so the refusal is a bail, not a message.
            if crate::commands::slash_runtime_env_truthy("DISABLE_LOGIN_COMMAND") {
                bail!("/login is unavailable: DISABLE_LOGIN_COMMAND is set")
            }
            Ok(Action::Login)
        }
        "logout" => Ok(Action::Message(crate::commands::logout_text()?)),
        "theme" => Ok(Action::Message(crate::commands::theme_text(
            parsed.arguments,
        )?)),
        "vim" => Ok(Action::Message(crate::commands::vim_text(
            parsed.arguments,
        )?)),
        "add-dir" => Ok(Action::Message(crate::commands::add_dir_text(
            parsed.arguments,
        )?)),
        "keybindings" => Ok(Action::Message(crate::commands::keybindings_text()?)),
        "terminal-setup" => Ok(Action::Message(crate::commands::terminal_setup_text(
            parsed.arguments,
        )?)),
        "upgrade" => Ok(Action::Message(crate::commands::upgrade_text(
            &wave_state(session_id)?,
        )?)),
        "feedback" => Ok(Action::Message(crate::commands::feedback_text(
            parsed.arguments,
        )?)),
        "ide" => {
            if parsed.arguments.trim().is_empty() {
                Ok(Action::Ide)
            } else if parsed.arguments.trim() == "open" {
                Ok(Action::IdeOpen)
            } else {
                Ok(Action::Message(crate::commands::ide_text(
                    parsed.arguments,
                )?))
            }
        }
        // Wave: commands that were declared in legacy and unreachable here.
        "advisor" => Ok(Action::Message(crate::commands::advisor_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        // `src/commands/remote-setup/index.ts` — registered as `web-setup`.
        "web-setup" => Ok(Action::Message(crate::commands::web_setup_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        "color" => Ok(Action::Message(crate::commands::color_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        "heapdump" => Ok(Action::Message(crate::commands::heapdump_text(
            &wave_state(session_id)?,
        )?)),
        "fuck" => {
            let state = wave_state(session_id)?;
            let outcome = crate::commands::wipe_local_state(&state)?;
            Ok(Action::Message(outcome.message))
        }
        "install-slack-app" => Ok(Action::Message(
            crate::commands::install_slack_app_text(&wave_state(session_id)?)?,
        )),
        "chrome" => Ok(Action::Message(crate::commands::chrome_text(
            &wave_state(session_id)?,
        )?)),
        // Only the canonical name reaches this match: `parsed.name` is what the
        // user typed and `command.name` comes from `DiscoveredCommand::builtin`,
        // which copies the spec's own `name` (`command_registry.rs:60`). So the
        // `ios`/`android` aliases never appear here — they are matched by
        // `lookup_in_with_plugins_from` and arrive as `parsed.name`, which is
        // exactly what `mobile_text` needs to pick the store.
        "mobile" => Ok(Action::Message(crate::commands::mobile_text(
            &wave_state(session_id)?,
            parsed.name,
            parsed.arguments,
        )?)),
        "model-selection" => Ok(Action::Message(
            crate::commands::model_selection_text(&wave_state(session_id)?, parsed.arguments)?,
        )),
        "reload-plugins" => Ok(Action::Message(crate::commands::reload_plugins_text(
            &wave_state(session_id)?,
        )?)),
        "pr-comments" => Ok(prompt_command(
            "pr-comments",
            parsed.arguments,
            &crate::commands::pr_comments_prompt(parsed.arguments),
        )),
        "voice" => Ok(Action::Message(crate::commands::voice_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        "fast" => Ok(Action::Message(crate::commands::fast_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        "extra-usage" => Ok(Action::Message(crate::commands::extra_usage_text(
            &wave_state(session_id)?,
        )?)),
        "agents-platform" => Ok(Action::Message(
            crate::commands::agents_platform_text(&wave_state(session_id)?)?,
        )),
        "privacy-settings" => Ok(Action::Message(
            crate::commands::privacy_settings_text(&wave_state(session_id)?, parsed.arguments)?,
        )),
        "remote-env" => Ok(Action::Message(crate::commands::remote_env_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        "bridge-kick" => Ok(Action::Message(crate::commands::bridge_kick_text(
            parsed.arguments,
        )?)),
        "remote-control" => Ok(Action::Message(crate::commands::remote_control_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        "ultrareview" => Ok(Action::Message(crate::commands::ultrareview_text(
            parsed.arguments,
        )?)),
        "thinkback-play" => Ok(Action::Message(crate::commands::thinkback_play_text(
            &wave_state(session_id)?,
        )?)),
        "think-back" => Ok(Action::Message(crate::commands::think_back_text()?)),
        "install-github-app" => Ok(Action::Message(
            crate::commands::install_github_app_text(&wave_state(session_id)?, parsed.arguments)?,
        )),
        "install" => Ok(Action::Message(crate::commands::install_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        "desktop" => Ok(Action::Message(crate::commands::desktop_text(
            &wave_state(session_id)?,
        )?)),
        "passes" => Ok(Action::Message(crate::commands::passes_text(
            &wave_state(session_id)?,
        )?)),
        "rate-limit-options" => Ok(Action::Message(
            crate::commands::rate_limit_options_text(&wave_state(session_id)?)?,
        )),
        "brief" => Ok(Action::Message(crate::commands::brief_text(
            &wave_state(session_id)?,
        )?)),
        "btw" => {
            let state = wave_state(session_id)?;
            Ok(Action::Message(crate::commands::btw_text(
                &state,
                parsed.arguments,
                crate::commands::side_question_runner().as_deref(),
            )?))
        }
        "ultraplan" => {
            let state = wave_state(session_id)?;
            Ok(Action::Message(crate::commands::ultraplan_text(
                &state,
                parsed.arguments,
                &crate::commands::ultraplan_status(),
                crate::commands::ultraplan_launcher().as_deref(),
            )?))
        }
        "mcp" => {
            let argument = parsed.arguments.trim();
            if argument.is_empty() {
                return Ok(Action::McpMenu);
            }
            let reconnect = argument.strip_prefix("reconnect").filter(|rest| {
                rest.is_empty() || rest.starts_with(char::is_whitespace)
            });
            if let Some(rest) = reconnect {
                let name = rest.trim();
                if name.is_empty() {
                    bail!("usage: /mcp reconnect <NAME>");
                }
                Ok(Action::McpReconnect(name.to_owned()))
            } else if let Some((verb, rest)) = argument.split_once(char::is_whitespace) {
                if verb == "enable" || verb == "disable" {
                    let target = rest.trim();
                    Ok(Action::McpToggle {
                        enabling: verb == "enable",
                        target: (!target.is_empty() && target != "all").then(|| target.to_owned()),
                    })
                } else {
                    Ok(Action::Message(crate::commands::mcp_slash_text(
                        parsed.arguments,
                    )?))
                }
            } else if argument == "enable" || argument == "disable" {
                Ok(Action::McpToggle {
                    enabling: argument == "enable",
                    target: None,
                })
            } else {
                Ok(Action::Message(crate::commands::mcp_slash_text(
                    parsed.arguments,
                )?))
            }
        }
        "plugin" => Ok(Action::Message(crate::commands::plugin_slash_text(
            parsed.arguments,
        )?)),
        "tasks" => Ok(Action::Message(crate::commands::tasks_text(
            parsed.arguments,
        )?)),
        // `/cost` reports the live session's counts, so it is handled where the
        // live `SessionState` exists (`Action::Cost` in `main.rs`), not resolved
        // here against the newest record on disk.
        "cost" => Ok(Action::Cost),
        "stats" => Ok(Action::Message(crate::commands::stats_text(&project)?)),
        // Legacy's command is declared `type: 'prompt'` (`insights.ts:3040`),
        // but its handler already performs every model call itself
        // (`:2814-3014`) and only asks the model to relay the `<message>`. This
        // dispatch runs those calls directly (`rust/insights.rs::generate`), so
        // `/insights` produces the same report without a second, tool-enabled
        // turn. Legacy's `--homespaces` flag is ant-only and ignored by the
        // external build, so arguments are accepted and ignored here too.
        "insights" => Ok(Action::Insights),
        "usage" => Ok(Action::Message(crate::commands::usage_text(
            &wave_state(session_id)?,
        )?)),
        "commit" => {
            let state = wave_state(session_id)?;
            let body = crate::commands::commit_prompt(&project, state.model_override.as_deref())?;
            Ok(prompt_command("commit", parsed.arguments, &body))
        }
        "commit-push-pr" => {
            let state = wave_state(session_id)?;
            let body = crate::commands::commit_push_pr_prompt(
                &project,
                parsed.arguments,
                state.model_override.as_deref(),
            )?;
            Ok(prompt_command("commit-push-pr", parsed.arguments, &body))
        }
        "doctor" => Ok(Action::Doctor),
        // `/logs` opens the TUI's read-only diagnostic pane. Print mode cannot
        // mount a pane, so the command only exists in the interactive surface
        // (the listing advertises it, the textual path answers with its rows).
        "logs" => Ok(Action::Logs),
        // `/sandbox` reports or persists sandbox settings through
        // `rust/sandbox.rs`; on this host the platform gate decides what it
        // prints (legacy src/commands/sandbox-toggle/sandbox-toggle.tsx:14-20).
        "sandbox" => Ok(Action::Message(crate::commands::sandbox_text(
            &wave_state(session_id)?,
            parsed.arguments,
        )?)),
        "agents" => Ok(Action::Agents),
        "memory" if parsed.arguments.trim().is_empty() => Ok(Action::Memory),
        "memory" => Ok(Action::SessionMemory(parsed.arguments.trim().to_owned())),
        "hooks" => Ok(Action::Hooks),
        "config" => Ok(Action::Config(parsed.arguments.trim().to_owned())),
        "session" => Ok(Action::Message(match session_id {
            Some(id) => format!("Rust session: {id}"),
            None => "Rust session persistence is disabled.".into(),
        })),
        _ => bail!("/{} is unavailable: no Rust handler", command.name),
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn command_listing(project: &std::path::Path) -> Result<String> {
    command_listing_with_plugins(project, &[])
}

fn command_listing_with_plugins(
    project: &std::path::Path,
    plugin_dirs: &[std::path::PathBuf],
) -> Result<String> {
    let context = command_registry::CommandContext::current();
    let catalog = command_registry::catalog_with_plugins(project, plugin_dirs);
    let mut lines = vec!["Available slash commands:".to_owned()];
    for command in catalog {
        // Legacy's `/help` drops the `isHidden` commands from both of its
        // sections (`src/components/HelpV2/HelpV2.tsx:60,69`), and this listing
        // is that surface's text counterpart, so it drops them too. The catalog
        // itself stays complete: it is also the SDK `slash_commands` wire list,
        // which legacy filters on `userInvocable` and NOT on `isHidden`
        // (`src/utils/messages/systemInit.ts:70-72`).
        if command.source == "builtin" && context.is_hidden(&command.name) {
            continue;
        }
        let status = match command.availability {
            Availability::Ready => String::new(),
            Availability::Unavailable(reason) => format!(" [unavailable: {reason}]"),
        };
        let aliases = if command.aliases.is_empty() {
            String::new()
        } else {
            format!(
                " (aliases: {})",
                command
                    .aliases
                    .iter()
                    .map(|alias| format!("/{alias}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let source = if command.source == "builtin" {
            "builtin".to_owned()
        } else {
            command.source
        };
        lines.push(format!(
            "  /{} — {}{status}{aliases} ({source})",
            command.name, command.description
        ));
    }
    if lines.len() == 1 {
        lines.push("  (none)".into());
    }
    Ok(lines.join("\n"))
}

/// `registerSkillHooks(...)` at prompt-command dispatch
/// (`processSlashCommand.tsx:871-878`).
///
/// Legacy registers a `prompt`-type command's own `hooks:` frontmatter block
/// where `command.hooks` becomes known — at dispatch — scoped to the invoking
/// session, with `command.skillRoot` forwarded so the executor can expose
/// `CLAUDE_PLUGIN_ROOT`. Every skill this module returns through
/// [`Action::Skill`] is exactly that shape ([`crate::skills::SkillInvocation`]
/// carries both the parsed document and the root), so both are forwarded.
///
/// The registration goes through [`crate::hooks::register_session_hooks`], the
/// single production entry point, with
/// [`crate::hooks::FrontmatterHookSource::skill`] supplying the session scope,
/// the skill root and `is_agent = false`. A block that does not parse registers
/// nothing and never fails the invocation: legacy logs the parse error and keeps
/// the command (`registerSkillHooks.ts:28-35`), the same "drop the block, keep
/// the skill" rule [`crate::skills::load_document`] already applies at load.
///
/// The entries are written into the process-level store
/// ([`crate::hooks::with_session_hooks`], legacy's `AppState.sessionHooks`,
/// `src/state/AppStateStore.ts:231`) rather than into a container this call
/// owns: a store built per call is dropped when the call returns, so the hook
/// set `execute*Hooks` reads would never see the registration.
pub fn register_skill_session_hooks(
    session_id: &str,
    invocation: &crate::skills::SkillInvocation,
) -> crate::hooks::SessionHookRegistration {
    let Some(value) = invocation.hooks.as_ref() else {
        return crate::hooks::SessionHookRegistration::default();
    };
    let Ok(matchers) = crate::hooks::frontmatter_matchers(value) else {
        return crate::hooks::SessionHookRegistration::default();
    };
    let skill_root = invocation
        .skill_root
        .as_ref()
        .map(|root| root.to_string_lossy().into_owned());
    // The store is the process-level one (`crate::hooks::with_session_hooks`,
    // legacy's `AppState.sessionHooks`), so the entries outlive this dispatch:
    // the container is not this call's to drop.
    crate::hooks::with_session_hooks(|store| {
        crate::hooks::register_session_hooks(
            store,
            None,
            Some(&crate::hooks::FrontmatterHookSource::skill(
                session_id,
                &matchers,
                skill_root.as_deref(),
            )),
        )
    })
}

fn dispatch_dynamic(
    input: &str,
    parsed: &Parsed<'_>,
    session_id: Option<&str>,
    project: &std::path::Path,
    plugin_dirs: &[std::path::PathBuf],
    roots: &[std::path::PathBuf],
) -> Result<Action> {
    // An existing absolute file path is valid model input, even with spaces.
    // This is the one fall-through legacy keeps under `--disable-slash-commands`
    // (`processSlashCommand.tsx:333-363`: the unknown-skill branch still sends
    // a non-command-looking input to the model), so it runs before the gate.
    if std::path::Path::new(input.trim()).is_file() {
        return Ok(Action::Prompt(input.trim().to_owned()));
    }
    // `--disable-slash-commands` empties the dynamic surface too: no Markdown
    // command expansion, no disk skill, no plugin skill (`main.tsx:2627-2628`).
    // Every command-looking name lands on the unknown-skill refusal below.
    if crate::commands::slash_disable_slash_commands() {
        bail!("unknown slash command /{}", parsed.name);
    }
    if let Some(expanded) = command_registry::expand_command_with_plugins(
        project,
        parsed.name,
        parsed.arguments,
        plugin_dirs,
        session_id,
    )? {
        // A Markdown/plugin command is a prompt-type command in legacy, so it
        // carries the same breadcrumb (`processSlashCommand.tsx:892-901`).
        return Ok(prompt_command(parsed.name, parsed.arguments, &expanded));
    }
    // Bundled skills (`update-config`, `simplify`, ...) ship in the binary
    // rather than on disk, so `discover(roots)` never sees them. They are
    // prompt commands with the same breadcrumb and hook registration as the
    // disk-skill arm below.
    if let Some(_skill) =
        crate::skills::bundled_skill(parsed.name).filter(|skill| skill.user_invocable)
    {
        let mut invocation = crate::skills::invoke_bundled(parsed.name, parsed.arguments)?;
        if let Some(session_id) = session_id {
            invocation.prompt = invocation
                .prompt
                .replace("${CLAUDE_SESSION_ID}", session_id);
        }
        let shell = match invocation.shell {
            Some(crate::hooks::HookShell::PowerShell) => {
                crate::prompt_shell::PromptShell::PowerShell
            }
            _ => crate::prompt_shell::PromptShell::Bash,
        };
        invocation.prompt = crate::prompt_shell::expand_shell_blocks_with(
            &invocation.prompt,
            &invocation.allowed_tools,
            project,
            shell,
            crate::tools::powershell_tool_enabled_from_process(),
        )
        .map_err(|error| anyhow::anyhow!(error.message))?;
        if let Some(session_id) = session_id {
            register_skill_session_hooks(session_id, &invocation);
        }
        return Ok(Action::Skill(invocation));
    }
    if crate::skills::discover(roots)
        .iter()
        .any(|skill| skill.metadata.name == parsed.name && skill.metadata.user_invocable)
    {
        let mut invocation = crate::skills::invoke(roots, parsed.name, parsed.arguments)?;
        if let Some(session_id) = session_id {
            invocation.prompt = invocation
                .prompt
                .replace("${CLAUDE_SESSION_ID}", session_id);
        }
        let shell = match invocation.shell {
            Some(crate::hooks::HookShell::PowerShell) => {
                crate::prompt_shell::PromptShell::PowerShell
            }
            _ => crate::prompt_shell::PromptShell::Bash,
        };
        invocation.prompt = crate::prompt_shell::expand_shell_blocks_with(
            &invocation.prompt,
            &invocation.allowed_tools,
            project,
            shell,
            crate::tools::powershell_tool_enabled_from_process(),
        )
        .map_err(|error| anyhow::anyhow!(error.message))?;
        // `processSlashCommand.tsx:871-878`, the disk-skill arm of the same
        // registration; see the plugin arm below for where the store lives.
        if let Some(session_id) = session_id {
            register_skill_session_hooks(session_id, &invocation);
        }
        return Ok(Action::Skill(invocation));
    }
    let mut directories = vec![
        project.join(".codeness/plugins"),
        project.join(".claude/plugins"),
    ];
    let existing_directories = directories.clone();
    directories.extend(
        plugin_dirs
            .iter()
            .filter(|directory| {
                !existing_directories
                    .iter()
                    .any(|existing| existing == *directory)
            })
            .cloned(),
    );
    for plugin in crate::plugins::discover(&directories).plugins {
        if let Some(name) = parsed.name.strip_prefix(&format!("{}:", plugin.name)) {
            let mut invocation =
                crate::plugins::invoke_plugin_skill(&plugin, name, parsed.arguments)?;
            if let Some(session_id) = session_id {
                invocation.prompt = invocation
                    .prompt
                    .replace("${CLAUDE_SESSION_ID}", session_id);
            }
            let shell = match invocation.shell {
                Some(crate::hooks::HookShell::PowerShell) => {
                    crate::prompt_shell::PromptShell::PowerShell
                }
                _ => crate::prompt_shell::PromptShell::Bash,
            };
            invocation.prompt = crate::prompt_shell::expand_shell_blocks_with(
                &invocation.prompt,
                &invocation.allowed_tools,
                project,
                shell,
                crate::tools::powershell_tool_enabled_from_process(),
            )
            .map_err(|error| anyhow::anyhow!(error.message))?;
            // `processSlashCommand.tsx:871-878`: the invocation registers its own
            // `hooks:` block as session hooks, skill root included, before its
            // prompt reaches the model. The store is the process-level one
            // (`hooks::with_session_hooks`), so the entries outlive this dispatch
            // and reach the hook runner; the document also rides on
            // `Action::Skill` for the host's live set.
            if let Some(session_id) = session_id {
                register_skill_session_hooks(session_id, &invocation);
            }
            return Ok(Action::Skill(invocation));
        }
    }
    bail!("unknown slash command /{}", parsed.name)
}

/// Explain why a `(MCP)` slash command resolved to nothing.
///
/// Legacy lets an unresolved `(MCP)` input fall through to the model as a plain
/// prompt; this CLI deliberately never does, so the refusal carries the real
/// reason. The seam yields exactly two honest ones: no MCP layer has published
/// any prompt at all, and an MCP layer that publishes prompts, none of which
/// goes by this name.
fn mcp_resolution_prompt(source: Option<&dyn command_registry::McpPromptSource>) -> String {
    let Some(source) = source else {
        return "no MCP client is connected, so no prompt commands are advertised".to_owned();
    };
    if source.prompt_commands().is_empty() {
        "the connected MCP servers advertise no prompt".to_owned()
    } else {
        "no connected MCP server advertises a prompt with this name".to_owned()
    }
}

/// Run an MCP prompt command: ask the source that advertised it for content and
/// dispatch that content as the model input.
///
/// Legacy turns each `prompts/list` entry into a `type: 'prompt'` command whose
/// `getPromptForCommand(args)` (`src/services/mcp/client.ts:2067-2088`) zips the
/// argument words onto the declared `argNames`, fetches the prompt, and returns
/// the messages' transformed content blocks; `processSlashCommand.tsx:869-912`
/// then sends precisely that content as the user message. `Action::Prompt` is
/// the variant every other prompt-expanding command already takes (see
/// `dispatch_dynamic` and `command_registry::expand_skill`), so the fetched text
/// reaches the model through the same path rather than a new one.
///
/// Argument mapping is legacy's, unchanged and unvalidated: the raw argument
/// string is handed to the source, which zips it positionally onto the declared
/// names (`command_registry::McpPromptCommand::argument_pairs`, mirroring
/// `zipObject(argNames, args.split(' '))`), so a missing word becomes `null` and
/// an extra word is dropped. A prompt that declares no arguments takes none.
fn dispatch_mcp_prompt(
    command: &command_registry::DiscoveredCommand,
    source: Option<&dyn command_registry::McpPromptSource>,
    arguments: &str,
) -> Result<Action> {
    let Some(source) = source else {
        // Reachable only if the source was uninstalled between listing and
        // dispatch; the refusal stays as specific as the lookup's.
        bail!(
            "/{} is unavailable: {}",
            command.name,
            mcp_resolution_prompt(None)
        );
    };
    // The advertised entry is re-read from the source instead of rebuilt from
    // the catalog name, because it holds the declared argument names the words
    // are zipped onto. One that is no longer advertised cannot be fetched.
    let Some(prompt) = source.prompt_commands().into_iter().find(|prompt| {
        prompt.slash_name() == command.name
            || prompt.name == command.name
            || command
                .aliases
                .iter()
                .any(|alias| *alias == prompt.slash_name() || *alias == prompt.name)
    }) else {
        bail!(
            "/{} is unavailable: {}",
            command.name,
            mcp_resolution_prompt(Some(source))
        );
    };
    let blocks = source.fetch_prompt(&prompt, arguments).map_err(|error| {
        anyhow::anyhow!(
            "/{} is unavailable: fetching the prompt failed: {error}",
            command.name
        )
    })?;
    // Text blocks become prompt sections, joined the way legacy joins the text
    // blocks it records for a skill invocation. Anything the text path cannot
    // carry (an image, a resource) is named rather than silently dropped, so a
    // short prompt is never mistaken for the whole one.
    let mut sections: Vec<String> = Vec::with_capacity(blocks.len());
    for block in &blocks {
        let kind = block
            .get("type")
            .and_then(|value| value.as_str())
            .unwrap_or("unknown");
        match block.get("text").and_then(|value| value.as_str()) {
            Some(text) if kind == "text" => sections.push(text.to_owned()),
            _ => sections.push(format!(
                "[{kind} content from {} omitted: this slash command sends text]",
                prompt.server
            )),
        }
    }
    if sections.is_empty() {
        bail!(
            "/{} is unavailable: the MCP server returned no prompt content",
            command.name
        );
    }
    Ok(Action::Prompt(sections.join("\n\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--disable-slash-commands` (`src/main.tsx:1012`, help `Disable all skills`)
    /// empties the slash surface the way legacy's `commands = []` does
    /// (`main.tsx:2627-2628` headless, `REPL.tsx:868-869` interactive): no
    /// suggestions, an empty listing, and every command-looking name lands on
    /// the unknown-skill refusal — while the `//` literal escape and an
    /// existing file path keep their fall-through to a prompt.
    ///
    /// The flag rides the thread-local `SlashRuntime`, which `main.rs` installs
    /// from the parsed flag before any dispatch; the guard pattern below
    /// (install + restore) is the only safe way to exercise it in-process.
    #[test]
    fn disable_slash_commands_empties_the_slash_surface() {
        let _env = crate::test_support::process_env_guard();
        let _installed = install_source(None);
        let previous = crate::commands::install_slash_runtime(crate::commands::SlashRuntime {
            disable_slash_commands: true,
            ..Default::default()
        });
        struct Restore(crate::commands::SlashRuntime);
        impl Drop for Restore {
            fn drop(&mut self) {
                crate::commands::install_slash_runtime(self.0.clone());
            }
        }
        let _restore = Restore(previous);

        let project = tempfile::tempdir().unwrap();
        let root = project.path().join("skill-root");
        let skill_dir = root.join("my-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: my-skill\ndescription: a disk skill\nuser-invocable: true\n---\nPrompt body.\n",
        )
        .unwrap();

        // No typeahead candidates.
        assert!(
            suggestions_in(project.path(), "").unwrap().is_empty(),
            "disabled surface must suggest nothing"
        );
        // An empty listing rather than one that advertises disabled commands.
        assert!(
            matches!(dispatch("/?", None).unwrap(), Action::Message(text) if text == "Available slash commands:\n  (none)"),
            "listing must be empty while disabled"
        );
        // Built-ins and disk skills alike refuse as unknown commands.
        for input in ["/help", "/clear", "/my-skill", "/bypass on"] {
            let error = dispatch_in_with_plugins(input, None, project.path(), &[])
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("unknown slash command"),
                "{input} must refuse as unknown while disabled: {error}"
            );
        }
        // The skill body must not even be read through the real roots: dispatch
        // with the fixture roots supplied and assert the skill is still refused.
        let error = dispatch_with_roots("/my-skill", None, project.path(), &[], &[root])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("unknown slash command"),
            "disk skill must stay undiscovered while disabled: {error}"
        );
        // The literal escape is not a command, so it still becomes a prompt.
        assert_eq!(
            dispatch("//clear", None).unwrap(),
            Action::Prompt("/clear".into())
        );
        // An existing file path is model input, not a command (legacy's
        // `looksLikeCommand` fall-through at `processSlashCommand.tsx:333-363`).
        let file = project.path().join("README.md");
        std::fs::write(&file, "hello\n").unwrap();
        assert_eq!(
            dispatch_in_with_plugins(file.to_str().unwrap(), None, project.path(), &[]).unwrap(),
            Action::NotSlash
        );
    }

    /// All three discovery surfaces — `/` dispatch, the command catalog, and the
    /// model-facing `Skill` tool — must agree on which root set they read. The
    /// fixture injects one skill per candidate root and then asks each surface
    /// what it sees, so a root added to (or dropped from) one path and not the
    /// others fails here rather than showing up as a skill the model can name
    /// and `/` cannot run.
    #[test]
    fn every_surface_resolves_the_same_skill_from_the_same_roots() {
        let project = tempfile::tempdir().unwrap();
        let codeness = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let ctx = crate::skills::SkillRootContext {
            project: Some(project.path()),
            codeness_home: Some(codeness.path()),
            config_home: Some(config.path()),
            home: Some(home.path()),
            managed_dir: Some(managed.path()),
            policy_disabled: false,
            git_root: None,
            walk_ancestors: false,
        };
        let roots = crate::skills::skill_roots_for(&ctx);
        assert_eq!(roots.len(), 6);
        // One skill per root, each carrying its root's index as the marker so
        // the winner of a name collision is identifiable without path math.
        for (index, root) in roots.iter().enumerate() {
            crate::skills::tests::write_fixture_skill(root, "shared", &format!("root {index}"));
            crate::skills::tests::write_fixture_skill(root, &format!("only{index}"), "unique");
        }

        // Surface 1 — the command catalog that backs `/` routing and `/skills`.
        let catalog = crate::command_registry::catalog_from(project.path(), &[], &roots);
        let names: Vec<&str> = catalog.iter().map(|c| c.name.as_str()).collect();
        assert!(
            names.contains(&"shared"),
            "catalog lost the skill: {names:?}"
        );
        for index in 0..roots.len() {
            assert!(
                names.contains(&format!("only{index}").as_str()),
                "catalog missed the skill unique to root {index}"
            );
        }

        // Surface 2 — `/shared args` must dispatch as a Skill, and must expand
        // to the winner the catalog advertised (root 0, the policy root).
        let action = dispatch_with_roots("/shared go", None, project.path(), &[], &roots).unwrap();
        let Action::Skill(invocation) = action else {
            panic!("/shared did not dispatch as a skill: {action:?}");
        };
        assert_eq!(invocation.name, "shared");
        assert!(
            invocation.prompt.contains("Marker: root 0"),
            "the highest-precedence root must win: {}",
            invocation.prompt
        );

        // Surface 3 — the model-facing Skill tool, on the same roots.
        let mut sources = crate::tools::SkillSources::new(roots.clone());
        let discovered = sources.list().unwrap();
        let mut tool: Vec<&str> = discovered.iter().map(|s| s.name.as_str()).collect();
        tool.sort_unstable();
        let mut catalog_skills: Vec<String> = roots
            .iter()
            .flat_map(|root| std::fs::read_dir(root).unwrap())
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                entry.path().join("SKILL.md").is_file().then_some(name)
            })
            .collect();
        catalog_skills.sort_unstable();
        catalog_skills.dedup();
        assert_eq!(
            tool, catalog_skills,
            "the Skill tool and `/` must list the same skill identities"
        );

        // The tool's expansion of the collision picks the same winner as `/`.
        let definition = sources
            .resolve("shared")
            .unwrap()
            .expect("shared must resolve for the model too");
        assert_eq!(definition.description, "root 0");
    }

    /// A root that is not in the shared list is invisible to **all three**
    /// surfaces — the bug being fixed was one path seeing `.doge/skills` while
    /// another did not.
    #[test]
    fn an_unlisted_root_is_invisible_to_every_surface() {
        let project = tempfile::tempdir().unwrap();
        // `.doge/skills` at project level: named by no loader in legacy
        // (`loadSkillsDir.ts:253` builds `<ancestor>/.claude/skills` only).
        crate::skills::tests::write_fixture_skill(
            &project.path().join(".doge/skills"),
            "ghost",
            "unlisted",
        );
        let roots = crate::skills::skill_roots_for(&crate::skills::SkillRootContext {
            project: Some(project.path()),
            codeness_home: None,
            config_home: None,
            home: None,
            managed_dir: None,
            policy_disabled: true,
            git_root: None,
            walk_ancestors: false,
        });
        assert!(
            !crate::skills::discover(&roots)
                .iter()
                .any(|d| d.metadata.name == "ghost")
        );
        assert!(
            !crate::command_registry::catalog_from(project.path(), &[], &roots)
                .iter()
                .any(|c| c.name == "ghost")
        );
        let mut sources = crate::tools::SkillSources::new(roots.clone());
        assert!(sources.list().unwrap().iter().all(|s| s.name != "ghost"));
        assert!(matches!(
            dispatch_with_roots("/ghost", None, project.path(), &[], &roots),
            Err(_)
        ));
    }

    #[test]
    fn parses_literal_spaces_and_mcp_marker() {
        assert_eq!(
            parse(" /tool (MCP) x y "),
            Some(Parsed {
                name: "tool",
                arguments: "x y",
                is_mcp: true
            })
        );
        assert_eq!(
            parse("/help  later"),
            Some(Parsed {
                name: "help",
                arguments: " later",
                is_mcp: false
            })
        );
        assert_eq!(parse("/\t"), None);
        assert_eq!(
            parse("\t/help\t"),
            Some(Parsed {
                name: "help",
                arguments: "",
                is_mcp: false
            })
        );
        assert_eq!(parse("hello"), None);
    }

    #[test]
    fn dispatches_only_available_local_handlers() {
        assert_eq!(dispatch("/quit", None).unwrap(), Action::Quit);
        assert_eq!(
            dispatch("//clear", None).unwrap(),
            Action::Prompt("/clear".into())
        );
        assert!(
            matches!(dispatch("/?", None).unwrap(), Action::Message(text) if text.contains("/help"))
        );
        assert_eq!(dispatch("/clear", None).unwrap(), Action::Clear);
        assert_eq!(
            dispatch("/version", None).unwrap(),
            Action::Message(format!("CodeNess {}", env!("CARGO_PKG_VERSION")))
        );
        assert_eq!(
            dispatch("/pwd", None).unwrap(),
            Action::Message(std::env::current_dir().unwrap().display().to_string())
        );
        // The `/commands` listing carries an advertised built-in. `/version` used
        // to be checked here, but legacy registers it only inside
        // `INTERNAL_ONLY_COMMANDS` under `USER_TYPE === 'ant'`
        // (`src/commands.ts:241`, `:351-353`; `src/commands/version.ts:18`), and
        // the probe of `builtInCommandNames()` (95 names, USER_TYPE unset) omits
        // it — so an external build hides it, exactly as it hides the command.
        // `/help` is in that same probed set and always advertised.
        assert!(
            matches!(dispatch("/commands", None).unwrap(), Action::Message(text) if text.contains("/help"))
        );
        assert_eq!(dispatch("/skills", None).unwrap(), Action::Skills);
        assert_eq!(dispatch("/diff", None).unwrap(), Action::Diff);
        // A stray argument on a command whose legacy module declares no
        // argument parameter is dropped instead of refused
        // (`src/utils/processUserInput/processSlashCommand.tsx:669` for
        // `local`, `:609-612` for `local-jsx`; see
        // `command_registry::argument_policy`). Each pair below is therefore the
        // same action with and without the token:
        //   diff   `src/commands/diff/diff.tsx:3` `(onDone, context)`
        //   doctor `src/commands/doctor/doctor.tsx:4` `(onDone, _context, _args)`
        //   agents `src/commands/agents/agents.tsx:6` `(onDone, context)`
        //   hooks  `src/commands/hooks/hooks.tsx:6` `(onDone, context)`
        //   files  `src/commands/files/files.ts:7` `(_args, context)`
        //   cost   `src/commands/cost/cost.ts:6` `()`
        assert_eq!(dispatch("/diff extra", None).unwrap(), Action::Diff);
        assert_eq!(dispatch("/doctor", None).unwrap(), Action::Doctor);
        assert!(
            dispatch("/stickers", None).is_err(),
            "the operator removed /stickers after the vendor returned 403"
        );
        assert_eq!(dispatch("/doctor extra", None).unwrap(), Action::Doctor);
        assert_eq!(dispatch("/agents", None).unwrap(), Action::Agents);
        assert_eq!(dispatch("/agents extra", None).unwrap(), Action::Agents);
        assert_eq!(dispatch("/memory", None).unwrap(), Action::Memory);
        assert_eq!(
            dispatch("/memory path", Some("session-1")).unwrap(),
            Action::SessionMemory("path".into())
        );
        assert_eq!(
            dispatch("/memory list", None).unwrap(),
            Action::SessionMemory("list".into())
        );
        assert_eq!(dispatch("/hooks", None).unwrap(), Action::Hooks);
        assert_eq!(dispatch("/hooks extra", None).unwrap(), Action::Hooks);
        assert_eq!(
            dispatch("/config", None).unwrap(),
            Action::Config(String::new())
        );
        assert_eq!(
            dispatch("/config path", None).unwrap(),
            Action::Config("path".into())
        );
        assert_eq!(dispatch("/files", None).unwrap(), Action::Files);
        assert_eq!(dispatch("/files extra", None).unwrap(), Action::Files);
        // `/cost` is a handled action too: it must dispatch without consulting
        // the session store, because the handler reads the live session.
        assert_eq!(dispatch("/cost", None).unwrap(), Action::Cost);
        assert_eq!(dispatch("/cost extra", None).unwrap(), Action::Cost);
        assert_eq!(
            dispatch("/plan", None).unwrap(),
            Action::Plan(String::new())
        );
        assert_eq!(
            dispatch("/plan open", None).unwrap(),
            Action::Plan("open".into())
        );
        assert_eq!(
            dispatch("/session", Some("id")).unwrap(),
            Action::Message("Rust session: id".into())
        );
        assert!(
            matches!(dispatch("/help", None).unwrap(), Action::Message(text) if text.contains("/clear"))
        );
    }

    #[test]
    fn project_prompt_commands_expand_arguments_and_refresh() {
        let root = tempfile::tempdir().unwrap();
        let commands = root.path().join(".claude/commands");
        std::fs::create_dir_all(&commands).unwrap();
        std::fs::write(commands.join("audit.md"), "Review $ARGUMENTS").unwrap();
        let result = dispatch_in("/audit src/main.rs", None, root.path());
        // A project Markdown command is prompt-type, so legacy prefixes the
        // same `<command-message>/<command-name>` breadcrumb.
        assert_eq!(
            result.unwrap(),
            Action::Prompt(format!(
                "{}\nReview src/main.rs",
                command_loading_metadata("audit", "src/main.rs")
            ))
        );
    }

    #[test]
    fn release_notes_dispatches_cached_project_changelog() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("CHANGELOG.md"),
            "# Changelog\n\n## 2.0.0\n- Cached release note\n",
        )
        .unwrap();
        assert_eq!(
            dispatch_in("/release-notes", None, root.path()).unwrap(),
            Action::Message("Version 2.0.0:\n· Cached release note".into())
        );
    }

    #[test]
    fn init_dispatches_static_analysis_prompt_without_writing_files() {
        let root = tempfile::tempdir().unwrap();
        let result = dispatch_in("/init", None, root.path()).unwrap();
        let Action::Prompt(prompt) = result else {
            panic!("expected /init to dispatch a model prompt");
        };
        assert!(prompt.contains("analyze this codebase"));
        assert!(prompt.contains("CLAUDE.md"));
        assert!(!root.path().join("CLAUDE.md").exists());
        let with_args = dispatch_in("/init extra", None, root.path()).unwrap();
        assert!(
            matches!(with_args, Action::Prompt(prompt) if prompt.contains("analyze this codebase")),
            "/init ignores arguments like legacy"
        );
    }

    #[test]
    fn init_prompt_carries_legacy_command_metadata_prefix() {
        // Legacy probe (`.loop/parity-loop/probes/proto/legacy-slash-init.jsonl`,
        // request blocks 3 and 4): the metadata user message is the 74 B
        // `<command-message>init</command-message>\n<command-name>/init</command-name>`
        // and the API seam joins it to the 1592 B `OLD_INIT_PROMPT` with one
        // `"\n"` (`src/utils/messages.ts:2505-2515`).
        let root = tempfile::tempdir().unwrap();
        let Action::Prompt(prompt) = dispatch_in("/init", None, root.path()).unwrap() else {
            panic!("expected /init to dispatch a model prompt");
        };
        let prefix =
            "<command-message>init</command-message>\n<command-name>/init</command-name>\n";
        assert_eq!(&prompt[..prefix.len()], prefix);
        let body = &prompt[prefix.len()..];
        assert_eq!(body, crate::commands::init_prompt());
        assert_eq!(
            body.len(),
            1592,
            "legacy OLD_INIT_PROMPT is 1592 bytes (legacy-slash-init.jsonl block 4)"
        );
    }

    #[test]
    fn review_and_pr_comments_carry_command_args_metadata() {
        // `formatSlashCommandLoadingMetadata` appends a `<command-args>` line
        // only when the invocation carried arguments
        // (`processSlashCommand.tsx:795`).
        let root = tempfile::tempdir().unwrap();
        let Action::Prompt(review) = dispatch_in("/review 123", None, root.path()).unwrap() else {
            panic!("expected /review to dispatch a model prompt");
        };
        let review_prefix = "<command-message>review</command-message>\n\
            <command-name>/review</command-name>\n\
            <command-args>123</command-args>\n";
        assert_eq!(&review[..review_prefix.len()], review_prefix);

        let Action::Prompt(pr) = dispatch_in("/pr-comments 42", None, root.path()).unwrap() else {
            panic!("expected /pr-comments to dispatch a model prompt");
        };
        let pr_prefix = "<command-message>pr-comments</command-message>\n\
            <command-name>/pr-comments</command-name>\n\
            <command-args>42</command-args>\n";
        assert_eq!(&pr[..pr_prefix.len()], pr_prefix);
    }

    #[test]
    fn review_expands_to_a_pull_request_prompt_without_running_shell() {
        let root = tempfile::tempdir().unwrap();
        let result = dispatch_in("/review 123", None, root.path()).unwrap();
        let Action::Prompt(prompt) = result else {
            panic!("expected /review to dispatch a model prompt");
        };
        assert!(prompt.contains("gh pr diff <number>"));
        assert!(prompt.contains("PR number: 123"));
        assert!(!root.path().join("CLAUDE.md").exists());
    }

    #[test]
    fn security_review_expands_to_a_read_only_security_prompt() {
        let root = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(root.path())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(root.path().join("a.txt"), "a\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["-c", "commit.gpgsign=false", "commit", "-q", "-m", "init"]);
        run(&["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);

        let result = dispatch_in("/security-review", None, root.path()).unwrap();
        let Action::Prompt(prompt) = result else {
            panic!("expected /security-review to dispatch a model prompt");
        };
        assert!(prompt.contains("HIGH-CONFIDENCE"));
        assert!(prompt.contains("GIT STATUS:"));
        assert!(prompt.contains("On branch"));
        assert!(!prompt.contains("!`git status`"));
        assert!(!root.path().join("CLAUDE.md").exists());
        let with_args = dispatch_in("/security-review extra", None, root.path()).unwrap();
        assert!(
            matches!(with_args, Action::Prompt(prompt) if prompt.contains("HIGH-CONFIDENCE")),
            "/security-review ignores arguments like legacy"
        );
    }

    #[test]
    fn security_review_failure_becomes_a_local_command_stderr_action() {
        // Outside a git work tree the prompt's `!`git ...`` expansions fail.
        // Legacy's prompt-command catch turns the thrown `MalformedCommandError`
        // into `<local-command-stderr>Error: Shell command failed for pattern
        // "…": [stderr]\nfatal: not a git repository …</local-command-stderr>`
        // (`.loop/parity-loop/probes/verify/slash/slash-068.legacy.out`), so
        // the dispatcher must carry that text instead of dropping it.
        let root = tempfile::tempdir().unwrap();
        let result = dispatch_in("/security-review", None, root.path()).unwrap();
        let Action::CommandStderr(message) = result else {
            panic!("expected /security-review expansion failure to dispatch CommandStderr");
        };
        assert!(
            message.starts_with("Error: Shell command failed for pattern \"!`git "),
            "unexpected stderr text: {message}"
        );
    }

    #[test]
    fn statusline_expands_to_agent_setup_prompt_without_local_writes() {
        let root = tempfile::tempdir().unwrap();
        let result = dispatch_in(
            "/statusline use a compact git-aware line",
            None,
            root.path(),
        )
        .unwrap();
        let Action::Prompt(prompt) = result else {
            panic!("expected /statusline to dispatch a model prompt");
        };
        assert!(prompt.contains("statusline-setup"));
        assert!(prompt.contains("compact git-aware line"));
        assert!(!root.path().join(".claude/settings.json").exists());
    }

    #[test]
    fn init_verifiers_expands_to_a_verifier_skill_prompt_without_local_writes() {
        let root = tempfile::tempdir().unwrap();
        let result = dispatch_in("/init-verifiers", None, root.path()).unwrap();
        let Action::Prompt(prompt) = result else {
            panic!("expected /init-verifiers to dispatch a model prompt");
        };
        assert!(prompt.contains("verifier"));
        assert!(prompt.contains(".claude/skills"));
        assert!(!root.path().join(".claude/skills").exists());
        let with_args = dispatch_in("/init-verifiers extra", None, root.path()).unwrap();
        assert!(
            matches!(with_args, Action::Prompt(prompt) if prompt.contains("verifier")),
            "/init-verifiers ignores arguments like legacy"
        );
    }

    #[test]
    fn namespaced_plugin_command_dispatches_with_arguments() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join(".codeness/plugins/demo");
        let commands = plugin.join("commands");
        std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(&commands).unwrap();
        std::fs::write(
            plugin.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","commands":"./commands/"}"#,
        )
        .unwrap();
        std::fs::write(commands.join("check.md"), "Check $ARGUMENTS").unwrap();
        // A plugin Markdown command is prompt-type, so it carries the legacy
        // command breadcrumb before the expanded body.
        assert_eq!(
            dispatch_in("/demo:check rust/main.rs", None, root.path()).unwrap(),
            Action::Prompt(format!(
                "{}\nCheck rust/main.rs",
                command_loading_metadata("demo:check", "rust/main.rs")
            ))
        );
        assert!(
            command_listing_with_plugins(root.path(), &[])
                .unwrap()
                .contains("/demo:check")
        );
    }

    /// `/commands` (and `/help`/`/?`, which render the same text) must not list
    /// the commands legacy marks `isHidden`.
    ///
    /// The companion assertion — that each still dispatches — is deliberately
    /// *not* made by invoking the handlers here: `/heapdump` writes two files and
    /// `/rate-limit-options` reads live account state, so running them from a unit
    /// test would be a side-effecting test. Callability is pinned instead through
    /// the resolution step dispatch itself performs, in
    /// `command_registry::tests::legacy_hidden_commands_stay_in_the_catalog_and_resolve`,
    /// and by the `/output-style` case below, whose handler only formats a string.
    #[test]
    fn the_listing_omits_hidden_commands() {
        let listing = command_listing(std::path::Path::new(".")).unwrap();
        for name in crate::command_registry::LEGACY_STATICALLY_HIDDEN {
            assert!(
                !listing.contains(&format!("/{name} ")),
                "/{name} is listed but legacy hides it from help: {listing}"
            );
        }
        // A hidden command still dispatches: `/output-style` is `isHidden: true`
        // (`src/commands/output-style/index.ts:7`) and its handler answers.
        assert!(matches!(
            dispatch("/output-style", None).unwrap(),
            Action::Message(_)
        ));
        // And a visible one is still listed, so the filter is not over-broad.
        assert!(listing.contains("/help "), "{listing}");
        // `/sandbox` is the runtime-constant hidden getter on this Windows-only
        // build (`commands::sandbox_command_hidden`), so it is NOT advertised
        // even though it stays registered and callable.
        assert!(!listing.contains("/sandbox "), "{listing}");
    }

    #[test]
    fn unavailable_and_unknown_commands_never_become_model_prompts() {
        for name in [
            "/resume",
            "/skill",
            "/foo (MCP) bar",
            // `/insights` is no longer in this list: it has a real handler,
            // covered by `slash::insights::tests` and
            // `tests/insights_fixture.rs`.
            "/theme sideways theme name",
            "/mcp explode",
            "/tasks explode",
            "/ide explode",
        ] {
            if name == "/resume" {
                assert_eq!(dispatch(name, None).unwrap(), Action::Resume(None));
            } else {
                let error = dispatch(name, None).unwrap_err().to_string();
                assert!(
                    error.contains("unavailable")
                        || error.contains("unknown slash")
                        || error.contains("does not accept arguments")
                        || error.contains("usage")
                        || error.contains("unknown theme")
                        || error.contains("unknown subcommand")
                        || error.contains("unknown option"),
                    "{name}: {error}"
                );
            }
        }
        // `/clear now` used to sit in the list above; it now ignores the token
        // instead of refusing it, because legacy `/clear` declares no argument
        // parameter (`src/commands/clear/clear.ts:4` is `async (_, context)`)
        // and `processSlashCommand` passes the token anyway
        // (`processSlashCommand.tsx:669`). It is still an action, never a model
        // prompt.
        assert_eq!(dispatch("/clear now", None).unwrap(), Action::Clear);
        assert_eq!(
            dispatch("/config", None).unwrap(),
            Action::Config(String::new())
        );
        assert!(matches!(
            dispatch("/model", None).unwrap(),
            Action::Message(message) if message.contains("/model NAME")
        ));
        assert!(matches!(
            dispatch("/model show", None).unwrap(),
            Action::Message(message) if message.starts_with("Current model:")
        ));
        assert_eq!(
            dispatch("/model claude-sonnet", None).unwrap(),
            Action::SetModel("claude-sonnet".into())
        );
        assert_eq!(
            dispatch("/resume session-id", None).unwrap(),
            Action::Resume(Some("session-id".into()))
        );
        assert_eq!(
            dispatch("/branch feature work", None).unwrap(),
            Action::Branch("feature work".into())
        );
        assert_eq!(
            dispatch("/export notes", None).unwrap(),
            Action::Export("notes".into())
        );
        assert_eq!(
            dispatch("/export", None).unwrap(),
            Action::Export(String::new())
        );
        assert_eq!(
            dispatch("/rename Login cleanup", None).unwrap(),
            Action::Rename("Login cleanup".into())
        );
        assert_eq!(
            dispatch("/rename", None).unwrap(),
            Action::Rename(String::new())
        );
        assert_eq!(dispatch("/copy 2", None).unwrap(), Action::Copy("2".into()));
        assert_eq!(
            dispatch("/provider info", None).unwrap(),
            Action::Provider("info".into())
        );
        assert_eq!(dispatch("/status", None).unwrap(), Action::Status);
        assert_eq!(dispatch("/context", None).unwrap(), Action::Context);
        assert!(
            matches!(dispatch("/release-notes", None).unwrap(), Action::Message(message)
                if message.contains("CHANGELOG.md"))
        );
        assert_eq!(
            dispatch("/output-style", None).unwrap(),
            Action::Message(
                "/output-style has been deprecated. Use /config to change your output style, or set it in your settings file. Changes take effect on the next session.".into()
            )
        );
        // Legacy `/skills` declares no argument parameter
        // (`src/commands/skills/skills.tsx:5` is `call(onDone, context)`), and
        // `processSlashCommand` hands every `local-jsx` handler the argument
        // string regardless (`processSlashCommand.tsx:609-612`), so
        // `/skills extra` runs `/skills` instead of failing.
        assert_eq!(dispatch("/skills extra", None).unwrap(), Action::Skills);
        assert_eq!(
            dispatch("/compact keep the latest task", None).unwrap(),
            Action::Compact("keep the latest task".into())
        );
        assert_eq!(
            dispatch("/effort high", None).unwrap(),
            Action::Effort("high".into())
        );
        assert_eq!(dispatch("/permissions", None).unwrap(), Action::Permissions);
        assert_eq!(
            dispatch("/history second", None).unwrap(),
            Action::History("second".into())
        );
        assert_eq!(
            dispatch("/tag work", None).unwrap(),
            Action::Tag("work".into())
        );
        assert_eq!(
            dispatch("/rewind 2", None).unwrap(),
            Action::Rewind("2".into())
        );
        assert_eq!(
            dispatch("/checkpoint 2", None).unwrap(),
            Action::Rewind("2".into())
        );
    }

    /// The refusal must be reachable through the real dispatch path, not only
    /// through a direct call to the handler. `/mobile`, `/voice` and `/vim`
    /// declare `ArgumentPolicy::HandlerRefusal`
    /// (`command_registry::argument_policy`), so the gate at the top of
    /// `dispatch_with_roots` cannot preempt the message below — this test is
    /// what fails if one of them loses that policy again, which is how the
    /// handlers' source-citing refusals became dead text once already.
    #[test]
    fn argument_refusals_cite_legacy_through_the_dispatch_gate() {
        for input in [
            "/voice on",
            "/voice off",
            "/mobile android",
            "/mobile ios",
            "/vim vim",
            "/vim normal",
        ] {
            let text = dispatch(input, None).unwrap_err().to_string();
            assert!(
                text.contains("does not accept arguments"),
                "{input}: {text}"
            );
            assert!(
                !text.contains("in the Rust CLI"),
                "{input} was refused by the generic gate rather than by its handler, so the \
                 legacy citation never reached the user: {text}"
            );
        }
        // The citation is the whole point of routing these through the handler:
        // the user can tell an intentional refusal from a parsing bug.
        let voice = dispatch("/voice on", None).unwrap_err().to_string();
        assert!(voice.contains("voice.ts:16"), "{voice}");
        let mobile = dispatch("/mobile android", None).unwrap_err().to_string();
        assert!(mobile.contains("mobile.tsx:271"), "{mobile}");
        assert!(mobile.contains("/ios"), "{mobile}");
        let vim = dispatch("/vim vim", None).unwrap_err().to_string();
        assert!(vim.contains("vim.ts:8"), "{vim}");
    }

    /// `/ios` and `/android` are aliases of `/mobile`, so they resolve to the
    /// canonical spec name and must still select the store from what was typed.
    #[test]
    fn mobile_aliases_select_the_store_from_what_the_user_typed() {
        for (alias, expected) in [
            ("/mobile", "Claude mobile app — ios"),
            ("/ios", "Claude mobile app — ios"),
            ("/android", "Claude mobile app — android"),
        ] {
            let message = match dispatch(alias, None).unwrap() {
                Action::Message(message) => message,
                other => panic!("{alias} should print, got {other:?}"),
            };
            assert!(message.contains(expected), "{alias}: {message}");
        }
    }

    #[test]
    fn wave_commands_dispatch_from_the_slash_entry_point() {
        // Reachability proof for the handlers that are pure (no writes, no
        // deletes, no browser): each must produce output or an accurate
        // diagnostic, never the "no Rust handler" fall-through. Commands with
        // real side effects are covered by the sandboxed `commands::wave_tests`
        // plus the registry test, because running them here would touch the
        // developer's own configuration home.
        let stub = "no Rust handler";
        for input in [
            "/advisor",
            "/color",
            "/mobile",
            "/model-selection",
            "/reload-plugins",
            "/voice",
            "/think-back",
            "/thinkback-play",
            "/bridge-kick",
            "/remote-control",
            "/remote-env",
            "/privacy-settings",
            "/ultrareview",
            "/install-github-app",
            "/agents-platform",
            // `/chrome` reads only (an extension scan, one config flag and the
            // WSL marker) and never launches a browser, so it is reachable from
            // here. It renders fully only with a claude.ai bearer; without one
            // it must refuse with its `availability` reason, which the error arm
            // below accepts.
            "/chrome",
        ] {
            match dispatch(input, None) {
                Ok(Action::Message(message)) | Ok(Action::Prompt(message)) => assert!(
                    !message.contains(stub),
                    "{input} fell through to a stub: {message}"
                ),
                Ok(other) => panic!("{input} should print or prompt, got {other:?}"),
                Err(error) => {
                    let text = error.to_string();
                    assert!(!text.contains(stub), "{input} fell through: {text}");
                    assert!(
                        text.contains("unavailable")
                            || text.contains("requires")
                            || text.contains("usage:")
                            || text.contains("Failed"),
                        "{input} refused without explaining: {text}"
                    );
                }
            }
        }
        // `/pr-comments` is a prompt command: it must reach the model as the
        // legacy prompt text, not print a status line.
        let Action::Prompt(prompt) = dispatch("/pr-comments 42", None).unwrap() else {
            panic!("/pr-comments should send a prompt");
        };
        assert!(
            prompt.starts_with(
                "<command-message>pr-comments</command-message>\n\
                 <command-name>/pr-comments</command-name>\n\
                 <command-args>42</command-args>\n\
                 You are an AI assistant integrated into a git-based"
            ),
            "{prompt}"
        );
        assert!(prompt.contains("Additional user input: 42"), "{prompt}");
        // A legacy alias resolves through the same registry entry.
        assert!(!matches!(dispatch("/rc", None), Ok(Action::NotSlash)));
    }

    #[test]
    fn wave_commands_reject_arguments_they_do_not_understand() {
        // `/advisor` takes a model, so this reaches the gate check rather than
        // a silent no-op.
        let error = dispatch("/advisor --explode", None).unwrap_err();
        assert!(
            error.to_string().contains("tengu_sage_compass")
                || error.to_string().contains("Invalid advisor model")
                || error.to_string().contains("cannot be used as an advisor"),
            "{error}"
        );
        // A command that declares no argument parameter now drops a typed
        // token instead of failing on it, which is what legacy does:
        // `heapdump.ts:3` is `async () =>`, `thinkback.tsx:548` is
        // `call(onDone, options?)`, `chrome.tsx:278` is `call(onDone)`, and
        // `src/utils/processUserInput/processSlashCommand.tsx:609-612` hands
        // the argument to every `local-jsx` handler regardless. Dispatch is not
        // exercised for them here — `/heapdump` writes dump files — so the
        // policy is what is pinned; the equivalence-with-the-bare-command pin
        // lives in `stray_arguments_leave_legacy_ignoring_commands_unchanged`.
        for name in ["heapdump", "think-back", "chrome"] {
            assert_eq!(
                command_registry::argument_policy(name),
                command_registry::ArgumentPolicy::Ignored,
                "{name}"
            );
        }
    }

    #[test]
    fn sandbox_dispatches_against_the_real_host() {
        // The legacy command answers the platform question first
        // (src/commands/sandbox-toggle/sandbox-toggle.tsx:14-20): this Windows
        // host gets the unsupported-platform message, a supported host gets the
        // status line and mode menu.
        let Action::Message(message) = dispatch("/sandbox", None).unwrap() else {
            panic!("/sandbox should print a status line or an error");
        };
        if cfg!(windows) {
            assert_eq!(
                message,
                "Error: Sandboxing is currently only supported on macOS, Linux, and WSL2."
            );
            // Arguments reach the same gate, so nothing is written even for the
            // writing subcommands.
            assert_eq!(
                dispatch("/sandbox exclude \"npm run test:*\"", None).unwrap(),
                Action::Message(message.clone())
            );
            assert_eq!(
                dispatch("/sandbox auto-allow", None).unwrap(),
                Action::Message(message.clone())
            );
        } else {
            assert!(
                message.contains("sandbox disabled") || message.contains("sandbox enabled"),
                "{message}"
            );
        }
        // Arguments are accepted (the subcommand parser owns them).
        assert!(dispatch("/sandbox nonsense here", None).is_ok());
    }

    #[test]
    fn color_validates_and_reports_the_missing_renderer() {
        // A bare /color asks for the argument instead of changing anything.
        let bare = dispatch("/color", None).unwrap();
        let Action::Message(bare) = bare else {
            panic!("/color should print");
        };
        assert!(bare.starts_with("Please provide a color."), "{bare}");
        assert!(bare.contains("cyan, default"), "{bare}");
        // An invalid color is reported verbatim.
        let Action::Message(invalid) = dispatch("/color mauve", None).unwrap() else {
            panic!("/color mauve should print");
        };
        assert!(invalid.starts_with("Invalid color \"mauve\""), "{invalid}");
    }

    /// The named main-binary in-edge for `session_jsonl`: the interactive loop
    /// calls `slash::dispatch` (`main.rs`'s `Action::Message` arm prints the
    /// result), `"color"` reaches `commands::color_text`, and that handler
    /// appends the real `agent-color` transcript line through
    /// `session_jsonl::append_entry`. Driving dispatch (rather than the handler)
    /// is the point: it proves the module is reachable from the command surface,
    /// not only from `session.rs` internals.
    #[test]
    fn color_dispatch_appends_the_session_jsonl_line() {
        let _env = crate::test_support::process_env_guard();
        let codeness = tempfile::tempdir().unwrap();
        let session_id = "f47ac10b-58cc-4372-a567-0e02b2c3d479";
        let previous = crate::commands::install_slash_runtime(crate::commands::SlashRuntime {
            session_id: Some(session_id.to_owned()),
            model: None,
            non_interactive: false,
            disable_slash_commands: false,
            config_home_override: Some(codeness.path().to_path_buf()),
            chrome_flag: None,
            session_bypass_permissions: false,
        });
        struct Restore(crate::commands::SlashRuntime);
        impl Drop for Restore {
            fn drop(&mut self) {
                crate::commands::install_slash_runtime(self.0.clone());
            }
        }
        let _restore = Restore(previous);

        let Action::Message(message) = dispatch("/color red", None).unwrap() else {
            panic!("/color red should print");
        };
        assert!(
            message.starts_with("Session color set to: red"),
            "{message}"
        );

        let transcript = crate::session::legacy_project_dir(
            &codeness.path().join("data"),
            &std::env::current_dir().unwrap(),
        )
        .join(format!("{session_id}.jsonl"));
        let written = std::fs::read_to_string(&transcript)
            .unwrap_or_else(|error| panic!("{}: {error}", transcript.display()));
        assert!(written.ends_with('\n'), "{written:?}");
        assert!(
            written.contains("\"type\":\"agent-color\""),
            "the dispatch must append the legacy entry kind: {written}"
        );
        assert!(
            written.contains("\"agentColor\":\"red\""),
            "the dispatch must persist the resolved color: {written}"
        );
        assert!(
            written.contains(&format!("\"sessionId\":\"{session_id}\"")),
            "the line must be scoped to the active session: {written}"
        );

        // Read it back through the same legacy reader the resume path uses.
        let parsed = crate::session_jsonl::read_transcript(&transcript).unwrap();
        assert!(parsed.quarantine.is_empty(), "{:?}", parsed.quarantine);
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(
            parsed.entries[0].kind,
            crate::session_jsonl::EntryKind::AgentColor
        );
        assert_eq!(parsed.metadata.agent_color.as_deref(), Some("red"));
        assert_eq!(parsed.metadata.session_id.as_deref(), Some(session_id));
    }

    #[test]
    fn newly_wired_commands_dispatch_real_output() {
        // /theme with no argument lists the picker options from the real
        // configuration without writing anything.
        let theme = dispatch("/theme", None).unwrap();
        let Action::Message(theme) = theme else {
            panic!("expected /theme to return a message");
        };
        assert!(theme.starts_with("Current theme: "), "{theme}");
        for name in [
            "auto",
            "dark",
            "light",
            "dark-daltonized",
            "light-daltonized",
            "dark-ansi",
            "light-ansi",
        ] {
            assert!(theme.contains(name), "{name} missing from {theme}");
        }

        // /login is the ConsoleOAuthFlow dialog (`src/commands/login/login.tsx`):
        // dispatch names the action, `run_console_login` in commands.rs drives
        // the state machine. Only the dispatch is asserted here — the dialog
        // reads stdin and must never run under a test.
        let login = dispatch("/login", None).unwrap();
        assert_eq!(login, Action::Login);

        // DISABLE_LOGIN_COMMAND removes /login in legacy
        // (`src/commands/login/index.ts:11`); the Rust dispatcher must
        // refuse it the same way rather than starting the dialog.
        let old = std::env::var_os("DISABLE_LOGIN_COMMAND");
        unsafe { std::env::set_var("DISABLE_LOGIN_COMMAND", "1") };
        let gated = dispatch("/login", None);
        match old {
            Some(value) => unsafe { std::env::set_var("DISABLE_LOGIN_COMMAND", value) },
            None => unsafe { std::env::remove_var("DISABLE_LOGIN_COMMAND") },
        }
        let gated = gated.unwrap_err();
        assert!(
            gated.to_string().contains("DISABLE_LOGIN_COMMAND"),
            "{gated}"
        );

        // /logout is never invoked here because it deletes persisted credentials.

        // `/upgrade` takes no argument parameter (`upgrade.tsx:9` is
        // `call(onDone, context)`) and legacy hands the token to it anyway
        // (`src/utils/processUserInput/processSlashCommand.tsx:609-612`), so
        // `--open` is dropped rather than refused; the piped dispatch refuses
        // the launch, not the argument. The seam-level URL assertions live in
        // commands.rs.
        let upgrade = dispatch("/upgrade", None).unwrap_err();
        assert!(
            upgrade.to_string().contains("non-interactive session"),
            "{upgrade}"
        );
        let upgrade_flagged = dispatch("/upgrade --open", None).unwrap_err();
        assert!(
            upgrade_flagged
                .to_string()
                .contains("non-interactive session"),
            "{upgrade_flagged}"
        );

        // `/usage` is `availability: ['claude-ai']`
        // (`src/commands/usage/index.ts:7`): the dispatch-level test below
        // runs hermetically in the wave_tests sandbox where the gate is
        // pinned; here the real host state decides, so this asserts the
        // *gate* holds rather than assuming this host is signed in.
        let usage = dispatch("/usage", None);
        match usage {
            Ok(Action::Message(message)) => assert!(message.contains("Signed in: ")),
            Err(error) => assert!(
                error
                    .to_string()
                    .contains("requires a claude.ai subscription"),
                "{error}"
            ),
            Ok(other) => panic!("expected /usage to print or refuse, got {other:?}"),
        }

        let stats = dispatch("/stats", None).unwrap();
        let Action::Message(stats) = stats else {
            panic!("expected /stats to return a message");
        };
        assert!(stats.contains("CodeNess usage statistics"), "{stats}");

        let feedback = dispatch("/feedback tool crashed", None).unwrap();
        let Action::Message(feedback) = feedback else {
            panic!("expected /feedback to return a message");
        };
        assert!(
            feedback.contains("https://github.com/anthropics/claude-code/issues/new"),
            "{feedback}"
        );
        assert!(feedback.contains("title: tool crashed"), "{feedback}");

        // /plugin with no subcommand prints the real subcommand help.
        let plugin = dispatch("/plugin", None).unwrap();
        let Action::Message(plugin) = plugin else {
            panic!("expected /plugin to return a message");
        };
        assert!(plugin.contains("/plugin marketplace add"), "{plugin}");

        // /tasks --json always renders the background registry as JSON.
        let tasks = dispatch("/tasks --json", None).unwrap();
        let Action::Message(tasks) = tasks else {
            panic!("expected /tasks --json to return a message");
        };
        assert!(tasks.trim_start().starts_with('['), "{tasks}");

        // /ide --json always renders the discovered lock files as JSON.
        let ide = dispatch("/ide --json", None).unwrap();
        let Action::Message(ide) = ide else {
            panic!("expected /ide --json to return a message");
        };
        assert!(ide.trim_start().starts_with('['), "{ide}");

        // /terminal-setup --status reports the detected terminal facts.
        let setup = dispatch("/terminal-setup --status", None).unwrap();
        let Action::Message(setup) = setup else {
            panic!("expected /terminal-setup --status to return a message");
        };
        assert!(setup.contains("Terminal setup status"), "{setup}");
        assert!(setup.contains("terminal: "), "{setup}");

        // /keybindings is gated by the preview flag; when the flag is off it
        // must not create a file and must say so.
        if !crate::commands::keybinding_customization_enabled() {
            let keybindings = dispatch("/keybindings", None).unwrap();
            let Action::Message(keybindings) = keybindings else {
                panic!("expected /keybindings to return a message");
            };
            assert!(
                keybindings.contains("Keybinding customization is not enabled"),
                "{keybindings}"
            );
        }
    }

    #[test]
    fn add_dir_validates_and_refuses_to_claim_unwired_session_access() {
        let root = crate::test_support::tempdir();
        let directory = root.path().join("extra");
        std::fs::create_dir_all(&directory).unwrap();

        // Session-scoped granting needs a runtime workspace hook, so the
        // default form fails loudly instead of claiming access it did not grant.
        let argument = format!("/add-dir {}", directory.display());
        let error = dispatch(&argument, None).unwrap_err().to_string();
        assert!(
            error.contains("cannot grant session-scoped access"),
            "{error}"
        );
        assert!(error.contains("--remember"), "{error}");

        let missing = dispatch("/add-dir /definitely/not/here", None).unwrap_err();
        assert!(missing.to_string().contains("was not found"), "{missing}");

        let usage = dispatch("/add-dir", None).unwrap_err();
        assert!(usage.to_string().contains("usage: /add-dir"), "{usage}");

        let unknown = dispatch("/add-dir /tmp --explode", None).unwrap_err();
        assert!(
            unknown.to_string().contains("unknown /add-dir option"),
            "{unknown}"
        );

        // The working directory itself is already accessible.
        let current = std::env::current_dir().unwrap();
        let inside = dispatch(&format!("/add-dir {} --remember", current.display()), None)
            .unwrap_err()
            .to_string();
        assert!(inside.contains("already accessible"), "{inside}");
    }

    #[test]
    fn btw_and_ultraplan_dispatch_without_a_stub_fallthrough() {
        // Reachability proof for the two new handlers: each must produce
        // output or an accurate diagnostic naming the missing remote leg,
        // never the "no Rust handler" fall-through. Both are `local-jsx`, and
        // this test process has no runner/launcher installed, so they either
        // print (usage / already-active / gate text) or refuse with a reason.
        for input in [
            "/btw",
            "/btw what is a mutex",
            "/ultraplan",
            "/ultraplan plan it",
        ] {
            match dispatch(input, None) {
                Ok(Action::Message(message)) => assert!(
                    !message.contains("no Rust handler"),
                    "{input} fell through to a stub: {message}"
                ),
                Ok(other) => panic!("{input} should print or refuse, got {other:?}"),
                Err(error) => {
                    let text = error.to_string();
                    assert!(!text.contains("no Rust handler"), "{input}: {text}");
                    assert!(
                        text.contains("non-interactive")
                            || text.contains("side-question runner")
                            || text.contains("CODENESS_ULTRAPLAN_ENABLED")
                            || text.contains("remote session"),
                        "{input} refused without explaining: {text}"
                    );
                }
            }
        }
        // Both parse the argument string and declare no refusal, so the gate
        // never fires for them (`command_registry::argument_policy`).
        for name in ["btw", "ultraplan"] {
            assert_eq!(
                command_registry::argument_policy(name),
                command_registry::ArgumentPolicy::Consumed,
                "{name}"
            );
        }
    }

    /// Every built-in the old `accepts_arguments` gate refused now ignores an
    /// unexpected argument instead of failing on it. Legacy has no argument
    /// gate: `processSlashCommand` hands `args` to the handler unconditionally
    /// (`src/utils/processUserInput/processSlashCommand.tsx:669` for `local`,
    /// `:609-612` for `local-jsx`), and each module named below declares no
    /// argument parameter, so an argument is unreachable there. `/vim`,
    /// `/voice` and `/mobile` are the documented exception, asserted here so
    /// the `Ignored` list cannot absorb them by accident: their handlers refuse
    /// the argument and cite the legacy signature
    /// (`src/commands/vim/vim.ts:8`, `src/commands/voice/voice.ts:16`,
    /// `src/commands/mobile/mobile.tsx:271`).
    #[test]
    fn legacy_ignored_commands_no_longer_refuse_a_stray_argument() {
        for name in [
            "hooks",
            "cost",
            "agents",
            "usage",
            "stats",
            "extra-usage",
            "login",
            "clear",
            "help",
            "doctor",
            "keybindings",
            "upgrade",
            "desktop",
            "brief",
            "passes",
            "fuck",
            "reload-plugins",
            "exit",
            "logout",
            "skills",
            "files",
            "diff",
            "session",
            "release-notes",
            "version",
            "pwd",
            "commands",
            "heapdump",
            "install-slack-app",
            "chrome",
            "agents-platform",
            "rate-limit-options",
            "thinkback-play",
            "think-back",
        ] {
            assert_eq!(
                command_registry::argument_policy(name),
                command_registry::ArgumentPolicy::Ignored,
                "{name}"
            );
        }
        for name in ["vim", "voice", "mobile"] {
            assert_eq!(
                command_registry::argument_policy(name),
                command_registry::ArgumentPolicy::HandlerRefusal,
                "{name}"
            );
        }
    }

    /// The dispatch-level half of the same contract: for the commands that
    /// legacy runs anyway, a stray argument must leave the outcome byte for
    /// byte unchanged. `/fuck` (wipes local auth, config and history) and
    /// `/heapdump` (writes a dump) are pinned only by the policy assertion
    /// above rather than being executed twice; `/keybindings`, `/logout` and
    /// `/stats` mutate or scan state a temp config home cannot fully isolate
    /// and are pinned there too.
    #[test]
    fn stray_arguments_leave_legacy_ignoring_commands_unchanged() {
        let _env = crate::test_support::process_env_guard();
        let _installed = install_source(None);
        let config_home = tempfile::tempdir().unwrap();
        let previous = crate::commands::install_slash_runtime(crate::commands::SlashRuntime {
            config_home_override: Some(config_home.path().to_path_buf()),
            ..Default::default()
        });
        struct Restore(crate::commands::SlashRuntime);
        impl Drop for Restore {
            fn drop(&mut self) {
                crate::commands::install_slash_runtime(self.0.clone());
            }
        }
        let _restore = Restore(previous);

        for name in [
            "exit",
            "clear",
            "cost",
            "doctor",
            "hooks",
            "agents",
            "help",
            "commands",
            "skills",
            "login",
            "version",
            "pwd",
            "files",
            "diff",
            "session",
            "release-notes",
            "upgrade",
            "desktop",
            "passes",
            "brief",
            "extra-usage",
            "reload-plugins",
            "usage",
        ] {
            let bare = dispatch(&format!("/{name}"), None);
            let stray = dispatch(&format!("/{name} legacy-ignored-argument"), None);
            match (bare, stray) {
                (Ok(bare), Ok(stray)) => assert_eq!(bare, stray, "/{name} changed"),
                (Err(bare), Err(stray)) => {
                    assert_eq!(bare.to_string(), stray.to_string(), "/{name} changed");
                }
                (bare, stray) => panic!("/{name}: {bare:?} vs {stray:?}"),
            }
        }
    }

    /// The refusals the gate removal must not touch: a command whose handler
    /// owns an argument contract still answers with its usage text, and one
    /// that rejects an unusable value still rejects it.
    #[test]
    fn commands_that_require_an_argument_still_answer_with_their_usage_text() {
        let reconnect = dispatch("/mcp reconnect", None).unwrap_err().to_string();
        assert_eq!(reconnect, "usage: /mcp reconnect <NAME>");

        let add_dir = dispatch("/add-dir", None).unwrap_err().to_string();
        assert!(add_dir.contains("usage: /add-dir"), "{add_dir}");

        let unknown = dispatch("/add-dir /tmp --explode", None)
            .unwrap_err()
            .to_string();
        assert!(unknown.contains("unknown /add-dir option"), "{unknown}");
    }

    #[test]
    fn commit_prompt_inlines_real_git_context() {
        let root = crate::test_support::tempdir();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .current_dir(root.path())
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        assert!(
            git(&["config", "user.email", "codeness@example.test"])
                .status
                .success()
        );
        assert!(git(&["config", "user.name", "CodeNess"]).status.success());
        std::fs::write(root.path().join("tracked.txt"), "before\n").unwrap();
        assert!(git(&["add", "tracked.txt"]).status.success());
        assert!(git(&["commit", "-qm", "initial commit"]).status.success());
        std::fs::write(root.path().join("tracked.txt"), "after\n").unwrap();

        let prompt = crate::commands::commit_prompt(root.path(), None).unwrap();
        assert!(prompt.contains("## Git Safety Protocol"));
        // Legacy interpolates plain `!`git status``, which is the long form, not
        // porcelain: a modified tracked file shows up as "modified:  <path>".
        assert!(prompt.contains("modified:"), "{prompt}");
        assert!(prompt.contains("tracked.txt"), "{prompt}");
        assert!(prompt.contains("-before"), "{prompt}");
        assert!(prompt.contains("+after"), "{prompt}");
        assert!(prompt.contains("initial commit"), "{prompt}");
        assert!(!prompt.contains("@@STATUS@@"), "{prompt}");

        let outside = crate::test_support::tempdir();
        let error = crate::commands::commit_prompt(outside.path(), None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Shell command failed for pattern"),
            "{error}"
        );
    }

    // --- MCP prompt slash commands ---------------------------------------
    //
    // The prompt source is a process-wide slot (the dispatcher has no registry
    // of its own to thread through), so every test here holds a lock for as long
    // as it needs the slot and restores what it found via `Drop`. Nothing
    // manufactures a default source: a test either installs a fake one or
    // explicitly empties the slot.

    static MCP_SOURCE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn mcp_source_guard() -> std::sync::MutexGuard<'static, ()> {
        MCP_SOURCE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn prompt_command(
        server: &str,
        native_name: &str,
        arg_names: &[&str],
    ) -> command_registry::McpPromptCommand {
        command_registry::McpPromptCommand {
            name: format!("mcp__{server}__{native_name}"),
            server: server.to_owned(),
            native_name: native_name.to_owned(),
            description: format!("{native_name} description"),
            has_user_specified_description: true,
            arg_names: arg_names.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    /// A prompt source that answers from a fixed list and records the argument
    /// zip it was handed. It is the only way a test can prove the dispatcher
    /// reached a server rather than inventing text of its own.
    struct FakePromptSource {
        prompts: Vec<command_registry::McpPromptCommand>,
        failing: bool,
        fetched: std::sync::Mutex<Vec<(String, Vec<(String, Option<String>)>)>>,
    }

    impl FakePromptSource {
        fn new(prompts: Vec<command_registry::McpPromptCommand>) -> Self {
            Self {
                prompts,
                failing: false,
                fetched: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn failing(prompts: Vec<command_registry::McpPromptCommand>) -> Self {
            Self {
                failing: true,
                ..Self::new(prompts)
            }
        }

        fn fetched(&self) -> Vec<(String, Vec<(String, Option<String>)>)> {
            self.fetched
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    impl command_registry::McpPromptSource for FakePromptSource {
        fn prompt_commands(&self) -> Vec<command_registry::McpPromptCommand> {
            self.prompts.clone()
        }

        fn fetch_prompt(
            &self,
            command: &command_registry::McpPromptCommand,
            arguments: &str,
        ) -> Result<Vec<serde_json::Value>> {
            if self.failing {
                bail!("server said no");
            }
            // The positional zip lives here, exactly where legacy keeps it:
            // inside `getPromptForCommand` (`client.ts:2067-2074`), not in the
            // caller. Recording the pairs lets a test assert the contract.
            let pairs = command.argument_pairs(arguments);
            let rendered = pairs
                .iter()
                .map(|(name, value)| {
                    format!("{name}={}", value.clone().unwrap_or_else(|| "null".into()))
                })
                .collect::<Vec<_>>()
                .join(",");
            self.fetched
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((command.slash_name(), pairs));
            Ok(vec![
                serde_json::json!({"type": "text", "text": format!("prompt {}", command.native_name)}),
                serde_json::json!({"type": "text", "text": format!("args[{rendered}]")}),
            ])
        }
    }

    /// Install `source` for one test and put the slot back when it ends.
    struct InstalledSource {
        previous: Option<std::sync::Arc<dyn command_registry::McpPromptSource>>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for InstalledSource {
        fn drop(&mut self) {
            command_registry::set_mcp_prompt_source(self.previous.take());
        }
    }

    fn install_source(
        source: Option<std::sync::Arc<dyn command_registry::McpPromptSource>>,
    ) -> InstalledSource {
        let guard = mcp_source_guard();
        InstalledSource {
            previous: command_registry::set_mcp_prompt_source(source),
            _guard: guard,
        }
    }

    /// A fake source plus the concrete handle the test asserts through.
    fn fake(
        source: FakePromptSource,
    ) -> (
        std::sync::Arc<FakePromptSource>,
        std::sync::Arc<dyn command_registry::McpPromptSource>,
    ) {
        let concrete = std::sync::Arc::new(source);
        let erased: std::sync::Arc<dyn command_registry::McpPromptSource> = concrete.clone();
        (concrete, erased)
    }

    #[test]
    fn an_mcp_prompt_command_dispatches_the_fetched_text_as_a_prompt() {
        let project = tempfile::tempdir().unwrap();
        let (source, erased) = fake(FakePromptSource::new(vec![prompt_command(
            "srv",
            "p",
            &["who", "tone"],
        )]));
        let _installed = install_source(Some(erased));

        let listing = command_listing_with_plugins(project.path(), &[]).unwrap();
        assert!(
            listing.contains("/srv:p (MCP) — p description"),
            "the advertised prompt is missing from the listing: {listing}"
        );

        let action =
            dispatch_in_with_plugins("/srv:p (MCP) ada dry", None, project.path(), &[]).unwrap();
        let Action::Prompt(prompt) = action else {
            panic!("an MCP prompt command should reach the model as a prompt, got {action:?}");
        };
        // The blocks are joined into model input, not printed as a status line.
        assert_eq!(prompt, "prompt p\n\nargs[who=ada,tone=dry]");
        assert_eq!(
            source.fetched(),
            vec![(
                "srv:p (MCP)".to_owned(),
                vec![
                    ("who".to_owned(), Some("ada".to_owned())),
                    ("tone".to_owned(), Some("dry".to_owned())),
                ]
            )]
        );
    }

    #[test]
    fn mcp_prompt_arguments_zip_positionally_and_drop_what_does_not_fit() {
        let project = tempfile::tempdir().unwrap();
        let (_source, erased) = fake(FakePromptSource::new(vec![
            prompt_command("srv", "three", &["a", "b", "c"]),
            prompt_command("srv", "one", &["a"]),
        ]));
        let _installed = install_source(Some(erased));

        // Fewer words than names: the remaining names are still sent, as the
        // `null` value legacy's `zipObject` produces.
        let Action::Prompt(prompt) =
            dispatch_in_with_plugins("/srv:three (MCP) x y", None, project.path(), &[]).unwrap()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(prompt, "prompt three\n\nargs[a=x,b=y,c=null]");

        // More words than names: the extra word is dropped, never appended.
        let Action::Prompt(prompt) =
            dispatch_in_with_plugins("/srv:one (MCP) x y", None, project.path(), &[]).unwrap()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(prompt, "prompt one\n\nargs[a=x]");

        // The wire name resolves too, through the catalog alias legacy keeps.
        let Action::Prompt(prompt) =
            dispatch_in_with_plugins("/mcp__srv__one x", None, project.path(), &[]).unwrap()
        else {
            panic!("expected a prompt");
        };
        assert!(prompt.starts_with("prompt one"), "{prompt}");
    }

    #[test]
    fn an_mcp_prompt_with_no_declared_arguments_still_dispatches() {
        let project = tempfile::tempdir().unwrap();
        let (source, erased) = fake(FakePromptSource::new(vec![prompt_command(
            "srv",
            "bare",
            &[],
        )]));
        let _installed = install_source(Some(erased));

        let action =
            dispatch_in_with_plugins("/srv:bare (MCP)", None, project.path(), &[]).unwrap();
        let Action::Prompt(prompt) = action else {
            panic!("a no-argument prompt should still dispatch, got {action:?}");
        };
        assert_eq!(prompt, "prompt bare\n\nargs[]");
        assert_eq!(
            source.fetched(),
            vec![("srv:bare (MCP)".to_owned(), Vec::new())]
        );

        // Words for a prompt that declared none reach the server as none,
        // because legacy zips onto the declared names and there are none.
        let Action::Prompt(prompt) =
            dispatch_in_with_plugins("/srv:bare (MCP) ignored", None, project.path(), &[]).unwrap()
        else {
            panic!("expected a prompt");
        };
        assert_eq!(prompt, "prompt bare\n\nargs[]");
    }

    #[test]
    fn a_prompt_command_whose_fetch_failed_refuses_rather_than_prompting() {
        let project = tempfile::tempdir().unwrap();
        let (_source, erased) = fake(FakePromptSource::failing(vec![prompt_command(
            "srv",
            "p",
            &["who"],
        )]));
        let _installed = install_source(Some(erased));
        let error = dispatch_in_with_plugins("/srv:p (MCP) ada", None, project.path(), &[])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "/srv:p (MCP) is unavailable: fetching the prompt failed: server said no"
            ),
            "{error}"
        );
    }

    #[test]
    fn an_unresolved_marker_refuses_with_the_reason_and_never_prompts() {
        let project = tempfile::tempdir().unwrap();

        // No source installed at all: nothing is advertised, so the refusal says
        // that, and the input never reaches the model as a plain prompt.
        let _installed = install_source(None);
        assert!(
            command_listing_with_plugins(project.path(), &[])
                .unwrap()
                .contains("/help")
        );
        let error = dispatch_in_with_plugins("/srv:p (MCP) x", None, project.path(), &[])
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "/srv:p (MCP) is unavailable: no MCP client is connected, so no prompt commands are advertised"
        );
        assert!(
            !matches!(
                dispatch_in_with_plugins("/srv:p (MCP) x", None, project.path(), &[]),
                Ok(Action::Prompt(_))
            ),
            "an unresolved marker must never become a model prompt"
        );

        // A source that connects but publishes no prompt says so distinctly.
        // The slot is already held by this test's guard, so later phases swap it
        // directly (a second `install_source` would deadlock on it) and drop the
        // previous source; `InstalledSource::drop` still restores the original.
        let (_empty, erased) = fake(FakePromptSource::new(Vec::new()));
        drop(command_registry::set_mcp_prompt_source(Some(erased)));
        let error = dispatch_in_with_plugins("/srv:p (MCP) x", None, project.path(), &[])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("the connected MCP servers advertise no prompt"),
            "{error}"
        );

        // A source with other prompts, none of them this one, says that too.
        let (_other, erased) = fake(FakePromptSource::new(vec![prompt_command(
            "srv",
            "known",
            &[],
        )]));
        command_registry::set_mcp_prompt_source(Some(erased));
        let error = dispatch_in_with_plugins("/srv:p (MCP) x", None, project.path(), &[])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("no connected MCP server advertises a prompt with this name"),
            "{error}"
        );
        // The prompt that IS advertised still resolves while the others refuse.
        assert!(matches!(
            dispatch_in_with_plugins("/srv:known (MCP)", None, project.path(), &[]),
            Ok(Action::Prompt(_))
        ));
    }

    /// The interactive loop installs `SlashRuntime` before it hands control to
    /// `tty::run_with_plugins_and_models`, which is where every `/command`
    /// dispatch happens. This pins the contract it relies on: the wave commands
    /// (`/advisor` included) see the session id the loop installed when the
    /// dispatcher passes none, an explicit dispatch argument still wins
    /// (legacy `sessionId ?? getSessionId()`), and restoring the previous
    /// runtime removes both facts again.
    #[test]
    fn wave_commands_read_the_runtime_installed_for_the_interactive_loop() {
        let _env = crate::test_support::process_env_guard();
        let codeness = tempfile::tempdir().unwrap();
        let previous = crate::commands::install_slash_runtime(crate::commands::SlashRuntime {
            session_id: Some("runtime-session".to_owned()),
            model: Some("claude-opus-4-6".to_owned()),
            non_interactive: false,
            disable_slash_commands: false,
            config_home_override: Some(codeness.path().to_path_buf()),
            chrome_flag: None,
            session_bypass_permissions: false,
        });
        let from_runtime = wave_state(None).unwrap();
        let explicit = wave_state(Some("explicit-session")).unwrap();
        crate::commands::install_slash_runtime(previous);

        assert_eq!(
            from_runtime.model_override.as_deref(),
            Some("claude-opus-4-6"),
            "the wave commands must resolve the model the loop installed"
        );
        assert_eq!(
            from_runtime.session_id.as_deref(),
            Some("runtime-session"),
            "a new interactive session must reach the wave commands"
        );
        assert_eq!(
            from_runtime.config_home,
            codeness.path().to_path_buf(),
            "the installed configuration home must win over the real one"
        );
        assert_eq!(
            explicit.session_id.as_deref(),
            Some("explicit-session"),
            "the dispatcher argument precedes the installed session id"
        );

        let restored = wave_state(None).unwrap();
        assert!(
            restored.model_override.is_none() && restored.session_id.is_none(),
            "restoring the previous runtime must remove the loop's facts"
        );
    }
}

/// The two public entry points the terminal frontends call — `tty.rs:207`
/// dispatches through [`dispatch_with_plugins`] and `:209` completes through
/// [`suggestions_in_with_plugins`] — with the session-only plugin directories
/// that the rest of the suite never passes.
///
/// `main.rs:1564`/`:1752` take the same entry for the non-interactive path.
/// `command_registry.rs` already pins catalog discovery with plugin directories;
/// this test proves the directories survive the two wrappers between that
/// catalog and the REPL.
#[cfg(test)]
mod plugin_dir_entry_tests {
    use super::*;

    fn plugin_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("session-plugins");
        let plugin = parent.join("demo");
        std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(plugin.join("commands")).unwrap();
        std::fs::create_dir_all(plugin.join("skills/review")).unwrap();
        std::fs::write(
            plugin.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","commands":"./commands/","skills":"./skills/"}"#,
        )
        .unwrap();
        std::fs::write(
            plugin.join("commands/check.md"),
            "---\ndescription: Check files\n---\nCheck $ARGUMENTS",
        )
        .unwrap();
        std::fs::write(
            plugin.join("skills/review/SKILL.md"),
            "---\nname: review\ndescription: Review files\n---\nReview $ARGUMENTS",
        )
        .unwrap();
        (root, parent)
    }

    #[test]
    fn session_plugin_dirs_reach_dispatch_and_suggestions_through_the_public_entries() {
        let (root, parent) = plugin_fixture();
        let plugin_dirs = [parent];

        let action = dispatch_with_plugins("/demo:check src", None, &plugin_dirs).unwrap();
        match action {
            Action::Prompt(prompt) => assert_eq!(
                prompt,
                format!(
                    "{}\nCheck src",
                    command_loading_metadata("demo:check", "src")
                )
            ),
            other => panic!("plugin markdown command must expand to a prompt: {other:?}"),
        }

        let action = dispatch_with_plugins("/demo:review lib.rs", None, &plugin_dirs).unwrap();
        match action {
            Action::Skill(invocation) => {
                assert_eq!(invocation.name, "demo:review");
                assert!(
                    invocation.prompt.contains("Review lib.rs"),
                    "plugin skill body must substitute $ARGUMENTS: {}",
                    invocation.prompt
                );
            }
            other => panic!("plugin skill must dispatch as a skill: {other:?}"),
        }

        let mut names: Vec<String> =
            suggestions_in_with_plugins(root.path(), "demo:", &plugin_dirs)
                .unwrap()
                .into_iter()
                .map(|command| command.name)
                .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["demo:check".to_owned(), "demo:review".to_owned()],
            "the typeahead entry must see the same session plugin directory"
        );
    }

    #[test]
    fn ide_open_is_a_structured_action_for_the_tui_picker() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            dispatch_in("/ide open", None, root.path()).unwrap(),
            Action::IdeOpen
        );
        assert_eq!(dispatch_in("/ide", None, root.path()).unwrap(), Action::Ide);
    }

    #[test]
    fn mcp_reconnect_is_a_structured_action() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            dispatch_in("/mcp reconnect alpha", None, root.path()).unwrap(),
            Action::McpReconnect("alpha".to_owned())
        );
        assert!(matches!(
            dispatch_in("/mcp list", None, root.path()).unwrap(),
            Action::Message(_)
        ));
        assert!(
            dispatch_in("/mcp reconnect", None, root.path())
                .unwrap_err()
                .to_string()
                .contains("usage: /mcp reconnect")
        );
    }
    /// `registerSkillHooks` at dispatch (`processSlashCommand.tsx:871-878`)
    /// registers into legacy's `AppState.sessionHooks`
    /// (`src/state/AppStateStore.ts:231`), which outlives the call. This is the
    /// regression guard for the store being built per call and dropped: the
    /// entry must be readable from the process store AFTER the call returned, a
    /// repeat must not duplicate it, and the process clear must remove it.
    #[test]
    fn skill_hook_registration_reaches_the_process_store() {
        let _guard = crate::hooks::lock_session_hooks_store();
        crate::hooks::clear_session_hooks_process();

        let invocation = crate::skills::SkillInvocation {
            name: "hooked".into(),
            prompt: "body".into(),
            allowed_tools: Vec::new(),
            shell: None,
            hooks: Some(serde_json::json!({
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "skill-pre.sh" }] }],
            })),
            skill_root: Some(std::path::PathBuf::from("/skills/hooked")),
        };

        let first = register_skill_session_hooks("session-slash", &invocation);
        assert_eq!(first.registered, 1);
        assert_eq!(first.already_present, 0);

        // Read back in a separate closure: a store this call owned would be gone.
        let stored = crate::hooks::with_session_hooks(|store| {
            store.get_session_hooks("session-slash", Some(crate::hooks::HookEvent::PreToolUse))
        });
        let matchers = &stored[&crate::hooks::HookEvent::PreToolUse];
        assert_eq!(matchers.len(), 1, "one matcher entry must reach the store");
        assert_eq!(matchers[0].matcher, "Bash");
        assert_eq!(matchers[0].hooks.len(), 1, "and it must hold the hook");
        assert_eq!(
            matchers[0].skill_root.as_deref(),
            Some("/skills/hooked"),
            "the skill root must survive so CLAUDE_PLUGIN_ROOT can be exposed"
        );

        // Second dispatch of the same skill: no duplicate.
        let second = register_skill_session_hooks("session-slash", &invocation);
        assert_eq!(second.registered, 0, "a repeat must not register again");
        assert_eq!(second.already_present, 1);
        assert_eq!(
            crate::hooks::with_session_hooks(|store| store
                .get_session_hooks("session-slash", Some(crate::hooks::HookEvent::PreToolUse))
                [&crate::hooks::HookEvent::PreToolUse][0]
                .hooks
                .len()),
            1,
            "a repeated registration must not duplicate the entry"
        );

        crate::hooks::clear_session_hooks_process();
        assert!(
            crate::hooks::with_session_hooks(|store| store
                .get_session_hooks("session-slash", None)
                .is_empty()),
            "clearing the process store must remove the registered entries"
        );
    }
}
