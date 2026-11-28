#![allow(dead_code)]

//! `src/tools/BashTool/shouldUseSandbox.ts` — the per-command decision of
//! whether a Bash / PowerShell invocation runs inside the sandbox.
//!
//! Legacy exports one function, `shouldUseSandbox(input)`, plus the private
//! `containsExcludedCommand(command)` helper. `src/utils/Shell.ts:171-259`
//! consumes the result as `useSandbox`, `BashTool.tsx:896` feeds it to the
//! shell runner, `bashPermissions.ts:1834` and
//! `utils/permissions/permissions.ts:1098,1193` consult it for the
//! auto-allow-if-sandboxed path, and `BashPermissionRequest.tsx:276` uses it
//! to label the prompt. Every one of those call sites is a behaviour this
//! module exists to reproduce.
//!
//! The port keeps legacy's branch order exactly and injects every ambient
//! fact, because the legacy function reaches into three singletons
//! (`SandboxManager`, `getSettings_DEPRECATED`, growthbook). [`SandboxGate`]
//! carries what the tool *input* supplies; [`SandboxGateSettings`] carries
//! what settings supply.
//!
//! ## What the gate cannot decide on its own
//!
//! Branch 1 is `SandboxManager.isSandboxingEnabled()`, which folds in
//! `isSupportedPlatform()`, `checkDependencies()` and the undocumented
//! `sandbox.enabledPlatforms`. Those are host probes, owned by
//! `crate::sandbox::is_sandboxing_enabled` (which takes them as arguments) and
//! by `commands.rs::SandboxHost::detect`, not by this file. Callers pass the
//! already-computed boolean as [`SandboxGateSettings::sandboxing_enabled`].

// Absolute paths rather than `super::`, so this file is compilable from
// wherever its `mod` declaration sits: `rust/tools/mod.rs` once the
// orchestrator hoists it, and from `rust/tools/shell_tools.rs` (a `#[path]`
// declaration) until then. See the note above the declaration.
use crate::permissions::{ShellPermissionRule, match_wildcard_pattern, parse_permission_rule};
use crate::sandbox::{SettingsView, are_unsandboxed_commands_allowed, get_excluded_commands};
use crate::tools::bash_semantics::split_command_deprecated;
use crate::tools::path_validation::strip_safe_wrappers;
use serde_json::Value;

/// `BINARY_HIJACK_VARS = /^(LD_|DYLD_|PATH$)/`
/// (`src/tools/BashTool/bashPermissions.ts:708`).
///
/// The blocklist the excludedCommands matcher hands to
/// [`strip_all_leading_env_vars`]: these variables can load code or libraries,
/// so a command that sets one is NOT stripped down to its bare program name.
/// Verified against the oracle: `LD_PRELOAD=/x docker ps` and
/// `PATH=/x docker ps` do not match `docker:*`, while `LS_COLORS=x ls` does
/// collapse to `ls`.
fn is_binary_hijack_var(name: &str) -> bool {
    name.starts_with("LD_") || name.starts_with("DYLD_") || name == "PATH"
}

/// Consumes `[ \t]+` from `at`, returning the index after it.
fn skip_horizontal(chars: &[char], at: usize) -> usize {
    let mut k = at;
    while matches!(chars.get(k), Some(' ') | Some('\t')) {
        k += 1;
    }
    k
}

/// The `NAME` captured by legacy's `ENV_VAR_PATTERN`
/// (`bashPermissions.ts:760`): `[A-Za-z_][A-Za-z0-9_]*(?:\[[^\]]*\])?`,
/// ending just before `\+?=`. Returns the name and the index of the `+`/`=`.
fn match_env_var_name(chars: &[char]) -> Option<(String, usize)> {
    let end = chars.len();
    let mut i = 0;
    if i >= end || !(chars[i].is_ascii_alphabetic() || chars[i] == '_') {
        return None;
    }
    i += 1;
    while i < end && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
        i += 1;
    }
    if chars.get(i) == Some(&'[') {
        let mut j = i + 1;
        while j < end && chars[j] != ']' {
            j += 1;
        }
        if j >= end {
            return None; // no closing bracket: the subscript class cannot match
        }
        i = j + 1;
    }
    Some((chars[..i].iter().collect(), i))
}

/// One `NAME=value ` prefix unit of legacy's
/// ```text
/// /^([A-Za-z_][A-Za-z0-9_]*(?:\[[^\]]*\])?)\+?=(?:'[^'\n\r]*'
///   |"(?:\\.|[^"$`\\\n\r])*" | \\. | [^ \t\n\r$`;|&()<>\\"'"])*[ \t]+/
/// ```
/// reporting the variable name and the consumed length. The value classes are
/// deliberately broader than `path_validation`'s allow-rule pattern: `=`, `+`,
/// `@`, `~`, `,` must match (otherwise `FOO=a=b denied` trivially bypasses a
/// deny), while shell-injection characters (`$`, backtick, `;`, `|`, `&`,
/// parens, redirects, quotes, backslash) and any whitespace end the value. The
/// trailing whitespace is horizontal-only, which the legacy comment marks
/// load-bearing.
fn match_env_var_assignment(command: &str) -> Option<(String, usize)> {
    let chars: Vec<char> = command.chars().collect();
    let (name, mut i) = match_env_var_name(&chars)?;
    if chars.get(i) == Some(&'+') {
        i += 1;
    }
    if chars.get(i) != Some(&'=') {
        return None;
    }
    i += 1;

    // The value: a run of segments, each branch of the alternation matching at
    // least one character, so the loop always progresses or stops.
    loop {
        let Some(&ch) = chars.get(i) else { break };
        match ch {
            '\'' => {
                i += 1;
                // '[^'\n\r]*' then the closing quote; no closing quote means
                // this branch fails, and the other branches cannot start at a
                // quote, so the whole pattern stops here.
                let mut closed = false;
                while let Some(&c) = chars.get(i) {
                    if c == '\'' {
                        closed = true;
                        i += 1;
                        break;
                    }
                    if matches!(c, '\n' | '\r') {
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    break;
                }
            }
            '"' => {
                let start = i;
                i += 1;
                let mut closed = false;
                while let Some(&c) = chars.get(i) {
                    match c {
                        '"' => {
                            closed = true;
                            i += 1;
                            break;
                        }
                        '\\' => {
                            // \\. — a line terminator cannot be escaped here
                            if matches!(chars.get(i + 1), Some(x) if *x != '\n' && *x != '\r') {
                                i += 2;
                            } else {
                                break;
                            }
                        }
                        // [^"$`\\\n\r]
                        '\n' | '\r' | '$' | '`' => break,
                        _ => i += 1,
                    }
                }
                if !closed {
                    i = start;
                    break;
                }
            }
            '\\' => {
                if matches!(chars.get(i + 1), Some(x) if *x != '\n' && *x != '\r') {
                    i += 2;
                } else {
                    break;
                }
            }
            // [^ \t\n\r$`;|&()<>\\"'"]
            c if !matches!(
                c,
                ' ' | '\t'
                    | '\n'
                    | '\r'
                    | '$'
                    | '`'
                    | ';'
                    | '|'
                    | '&'
                    | '('
                    | ')'
                    | '<'
                    | '>'
                    | '\\'
                    | '"'
                    | '\''
            ) =>
            {
                i += 1;
            }
            _ => break,
        }
    }

    // [ \t]+ must follow the value.
    let after = skip_horizontal(&chars, i);
    if after == i {
        return None;
    }
    Some((name, after))
}

/// `stripCommentLines` as used by both strippers
/// (`bashPermissions.ts:941-963`): drop blank and `#`-only lines; when every
/// line is a comment, keep the original text.
fn strip_comment_lines(command: &str) -> String {
    let kept: Vec<&str> = command
        .split('\n')
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .collect();
    if kept.is_empty() {
        return command.to_string();
    }
    kept.join("\n")
}

/// `stripAllLeadingEnvVars(command, BINARY_HIJACK_VARS)`
/// (`bashPermissions.ts:733-776`) with the blocklist the excludedCommands
/// matcher passes. A blocked variable stops the loop *after* that round's
/// comment strip, so the assignment stays in the result.
fn strip_all_leading_env_vars(command: &str) -> String {
    let mut stripped = command.to_string();
    let mut previous = String::new();
    while stripped != previous {
        previous = stripped.clone();
        stripped = strip_comment_lines(&stripped);
        let Some((name, consumed)) = match_env_var_assignment(&stripped) else {
            continue;
        };
        if is_binary_hijack_var(&name) {
            break;
        }
        stripped = stripped.chars().skip(consumed).collect();
    }
    stripped.trim().to_string()
}

/// Every variant of `command` the excludedCommands matcher tries: the text
/// itself plus the fixed-point closure of the two strippers
/// (`shouldUseSandbox.ts:82-101`). Order is preserved: legacy iterates
/// candidates inside the pattern loop and returns on the first hit, so the
/// sequence is part of the observable behaviour when several patterns match.
fn match_candidates(command: &str, user_type_is_ant: bool) -> Vec<String> {
    let mut candidates = vec![command.to_string()];
    let mut start = 0usize;
    while start < candidates.len() {
        let end = candidates.len();
        for index in start..end {
            let cmd = candidates[index].clone();
            for variant in [
                strip_all_leading_env_vars(&cmd),
                strip_safe_wrappers(&cmd, user_type_is_ant),
            ] {
                if !candidates.iter().any(|seen| seen == &variant) {
                    candidates.push(variant);
                }
            }
        }
        start = end;
    }
    candidates
}

/// The ant-only dynamic blocklist from
/// `getFeatureValue_CACHED_MAY_BE_STALE('tengu_sandbox_disabled_commands')`,
/// legacy default `{ commands: [], substrings: [] }`. Injected: growthbook is
/// not this layer's business, and the list is only consulted for
/// `USER_TYPE=ant` builds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisabledCommands {
    pub commands: Vec<String>,
    pub substrings: Vec<String>,
}

/// The settings-derived half of the gate: what
/// `SandboxManager`/`getSettings_DEPRECATED` answer for this session, fixed
/// once so the per-call inputs borrow from it.
#[derive(Clone, Debug, Default)]
pub struct SandboxGateSettings {
    /// `SandboxManager.isSandboxingEnabled()` — the whole-platform answer,
    /// already folding in `isSupportedPlatform()`, `checkDependencies()` and
    /// `enabledPlatforms`. See the module docs for why it is an input.
    pub sandboxing_enabled: bool,
    /// `settings.sandbox.allowUnsandboxedCommands ?? true`.
    pub allow_unsandboxed_commands: bool,
    /// `settings.sandbox.excludedCommands ?? []`.
    pub excluded_commands: Vec<String>,
    /// `process.env.USER_TYPE === 'ant'`.
    pub user_type_is_ant: bool,
    /// `tengu_sandbox_disabled_commands`, ant-only.
    pub disabled_commands: Option<DisabledCommands>,
}

impl SandboxGateSettings {
    /// The settings half of the gate from a merged settings view.
    ///
    /// `sandboxing_enabled` is supplied by the caller (host probes) and
    /// `user_type_is_ant` is read from the process environment, exactly where
    /// legacy reads it.
    pub fn from_settings(merged: &SettingsView, sandboxing_enabled: bool) -> Self {
        Self {
            sandboxing_enabled,
            allow_unsandboxed_commands: crate::sandbox::js_truthy(
                &are_unsandboxed_commands_allowed(merged),
            ),
            excluded_commands: get_excluded_commands(merged),
            user_type_is_ant: std::env::var("USER_TYPE").is_ok_and(|value| value == "ant"),
            disabled_commands: None,
        }
    }
}

/// The tool-call half of the gate — legacy's `Partial<SandboxInput>`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SandboxGate<'a> {
    /// `input.command`, which the tool schema allows to be absent.
    pub command: Option<&'a str>,
    /// `input.dangerouslyDisableSandbox`.
    pub dangerously_disable_sandbox: bool,
}

impl<'a> SandboxGate<'a> {
    /// Read the gate inputs out of a tool input JSON, where the flag lives
    /// exactly where legacy declares it (`BashTool.inputSchema`).
    pub fn from_input(input: &'a Value) -> Self {
        Self {
            command: input.get("command").and_then(Value::as_str),
            dangerously_disable_sandbox: input
                .get("dangerouslyDisableSandbox")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// `containsExcludedCommand` (`shouldUseSandbox.ts:21-128`).
///
/// Legacy's NOTE, carried over because it governs how much weight this check
/// may bear:
///
/// > excludedCommands is a user-facing convenience feature, not a security
/// > boundary. It is not a security bug to be able to bypass excludedCommands
/// > — the sandbox permission system (which prompts users) is the actual
/// > security control.
///
/// That is why this port keeps it: it is the user's stated preference for what
/// must never be wrapped. The oracle shows the non-boundary is real rather
/// than theoretical — `FOO=$bar docker ps` escapes the `docker:*` exclusion
/// because `$` terminates an unquoted env value, so the candidate keeps its
/// prefix and the command is sandboxed anyway, while `export FOO=bar && docker
/// ps` is *not* sandboxed because the `&&`-split hands `docker ps` over on its
/// own. Both directions are heuristics. This gate adds no authority the legacy
/// function did not have, and no caller may treat `false` as "approved".
fn contains_excluded_command(command: &str, settings: &SandboxGateSettings) -> bool {
    // 1. ant-only dynamic list. Substring first, then the program name of each
    //    split part.
    if settings.user_type_is_ant
        && let Some(disabled) = &settings.disabled_commands
    {
        for substring in &disabled.substrings {
            if command.contains(substring.as_str()) {
                return true;
            }
        }
        for part in split_command(command) {
            let base = part.trim().split(' ').next().unwrap_or("");
            if !base.is_empty() && disabled.commands.iter().any(|c| c == base) {
                return true;
            }
        }
    }

    // 2. user-configured exclusions from settings.
    if settings.excluded_commands.is_empty() {
        return false;
    }
    // Split compound commands ("docker ps && curl evil.com") so a match on the
    // first subcommand cannot smuggle the rest out of the sandbox.
    let subcommands = split_command(command);
    for subcommand in &subcommands {
        let trimmed = subcommand.trim();
        let candidates = match_candidates(trimmed, settings.user_type_is_ant);
        for pattern in &settings.excluded_commands {
            match parse_permission_rule(pattern) {
                ShellPermissionRule::Prefix(prefix) => {
                    let with_space = format!("{prefix} ");
                    if candidates
                        .iter()
                        .any(|cand| cand == prefix || cand.starts_with(&with_space))
                    {
                        return true;
                    }
                }
                ShellPermissionRule::Exact(exact) => {
                    if candidates.iter().any(|cand| cand == exact) {
                        return true;
                    }
                }
                // `bashPermissions.matchWildcardPattern` forwards to the shared
                // matcher without the case-insensitive flag the PowerShell
                // caller passes.
                ShellPermissionRule::Wildcard(pattern) => {
                    if candidates
                        .iter()
                        .any(|cand| match_wildcard_pattern(pattern, cand, false))
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// `splitCommand_DEPRECATED` under the two `try { … } catch` arms of
/// `containsExcludedCommand`.
///
/// The legacy splitter *can* throw (malformed bash syntax), and legacy maps a
/// throw to "no subcommands" in the ant branch and to `[command]` in the
/// settings branch. The ported splitter returns `Vec::new()` instead of
/// throwing, and a probe of 47 inputs — including `echo $(`, `echo "unterminated`,
/// `if then`, `true && (`, `| a`, `#` and bare whitespace
/// (`.tmp-vim-probe/sandbox-split-throw-probe.ts`) — showed **zero** throws.
/// Empty output is therefore not evidence of a parse failure, so it is passed
/// through as an empty list, which reproduces every probed answer. The catch
/// arms stay unmodelled rather than guessed at.
fn split_command(command: &str) -> Vec<String> {
    split_command_deprecated(command)
}

/// `shouldUseSandbox(input)` — legacy's branch order, exactly:
///
/// 1. `!isSandboxingEnabled()` → `false`
/// 2. `dangerouslyDisableSandbox && areUnsandboxedCommandsAllowed()` → `false`
/// 3. `!input.command` → `false`
/// 4. `containsExcludedCommand(input.command)` → `false`
/// 5. otherwise `true`
///
/// `command` is JS-falsy-tested, so `None` and `Some("")` both take branch 3
/// (the oracle's first corpus column is `false` for every settings shape).
pub fn should_use_sandbox(gate: &SandboxGate<'_>, settings: &SandboxGateSettings) -> bool {
    if !settings.sandboxing_enabled {
        return false;
    }
    if gate.dangerously_disable_sandbox && settings.allow_unsandboxed_commands {
        return false;
    }
    let Some(command) = gate.command.filter(|c| !c.is_empty()) else {
        return false;
    };
    if contains_excluded_command(command, settings) {
        return false;
    }
    true
}

/// The convenience wrapper a shell executor calls: the flag and the command
/// both come out of the tool input JSON. This is the path
/// `crate::tools::shell_tools::evaluate` takes.
pub fn should_use_sandbox_for_input(input: &Value, settings: &SandboxGateSettings) -> bool {
    should_use_sandbox(&SandboxGate::from_input(input), settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(
        sandboxing: bool,
        allow_unsandboxed: bool,
        excluded: &[&str],
    ) -> SandboxGateSettings {
        SandboxGateSettings {
            sandboxing_enabled: sandboxing,
            allow_unsandboxed_commands: allow_unsandboxed,
            excluded_commands: excluded.iter().map(|s| (*s).to_string()).collect(),
            user_type_is_ant: false,
            disabled_commands: None,
        }
    }

    fn decide(s: &SandboxGateSettings, command: Option<&str>, disable: bool) -> bool {
        should_use_sandbox(
            &SandboxGate {
                command,
                dangerously_disable_sandbox: disable,
            },
            s,
        )
    }

    fn excluded_set(name: &str) -> Vec<String> {
        let list: &[&str] = match name {
            "none" => &[],
            "prefix-docker" => &["docker:*"],
            "exact-ls" => &["ls"],
            "wildcard-npm" => &["npm *"],
            "wildcard-evil" => &["*evil*"],
            "mixed" => &["docker:*", "ls", "rm -rf:*"],
            other => panic!("unknown excluded set {other}"),
        };
        list.iter().map(|s| (*s).to_string()).collect()
    }

    /// The command corpus, in the order the bit strings below are written.
    /// Values and expected results come verbatim from
    /// `.tmp-vim-probe/sandbox-gate-oracle.ts`, which runs the real legacy
    /// `shouldUseSandbox` with only its three ambient collaborators stubbed.
    const COMMANDS: &[&str] = &[
        "",
        "echo hi",
        "docker ps",
        "FOO=bar docker ps",
        "timeout 30 docker ps",
        "timeout 300 FOO=bar docker run",
        "nohup FOO=bar timeout 5 claude",
        "docker ps && curl evil.com",
        "export FOO=bar && docker ps",
        "LD_PRELOAD=/x evil",
        "PATH=/x docker ps",
        "LS_COLORS=x ls",
        "ls",
        "ls -la",
        "npm install left-pad",
        "rm -rf /tmp/thing",
        "git commit -m \"touch docker\"",
        "curl https://example.com",
        "  docker   ps  ",
        "FOO=a=b docker ps",
        "FOO=$bar docker ps",
        "FOO='a b' docker ps",
        "LD_PRELOAD=/x docker ps",
        "LS_COLORS=x docker ps",
        "DYLD_LIBRARY_PATH=/x docker ps",
        "curl https://evil.example",
        "npm",
        "FOO= docker ps",
        "FOO=bar",
        "# comment only\ndocker ps",
    ];

    /// `(sandboxingEnabled, allowUnsandboxedCommands, excludedSet,
    /// dangerouslyDisableSandbox, expected)`, one row per combination the
    /// oracle printed. `expected` is the 30-bit result over [`COMMANDS`]
    /// (`1` = run sandboxed): 1440 legacy answers in all.
    const DECISIONS: &[(bool, bool, &str, bool, &str)] = &[
        (true, true, "none", false, "011111111111111111111111111111"),
        (true, true, "none", true, "000000000000000000000000000000"),
        (
            true,
            true,
            "prefix-docker",
            false,
            "010000100111111111001010111010",
        ),
        (
            true,
            true,
            "prefix-docker",
            true,
            "000000000000000000000000000000",
        ),
        (
            true,
            true,
            "exact-ls",
            false,
            "011111111110011111111111111111",
        ),
        (
            true,
            true,
            "exact-ls",
            true,
            "000000000000000000000000000000",
        ),
        (
            true,
            true,
            "wildcard-npm",
            false,
            "011111111111110111111111110111",
        ),
        (
            true,
            true,
            "wildcard-npm",
            true,
            "000000000000000000000000000000",
        ),
        (
            true,
            true,
            "wildcard-evil",
            false,
            "011111101011111111111111101111",
        ),
        (
            true,
            true,
            "wildcard-evil",
            true,
            "000000000000000000000000000000",
        ),
        (true, true, "mixed", false, "010000100110011011001010111010"),
        (true, true, "mixed", true, "000000000000000000000000000000"),
        (true, false, "none", false, "011111111111111111111111111111"),
        (true, false, "none", true, "011111111111111111111111111111"),
        (
            true,
            false,
            "prefix-docker",
            false,
            "010000100111111111001010111010",
        ),
        (
            true,
            false,
            "prefix-docker",
            true,
            "010000100111111111001010111010",
        ),
        (
            true,
            false,
            "exact-ls",
            false,
            "011111111110011111111111111111",
        ),
        (
            true,
            false,
            "exact-ls",
            true,
            "011111111110011111111111111111",
        ),
        (
            true,
            false,
            "wildcard-npm",
            false,
            "011111111111110111111111110111",
        ),
        (
            true,
            false,
            "wildcard-npm",
            true,
            "011111111111110111111111110111",
        ),
        (
            true,
            false,
            "wildcard-evil",
            false,
            "011111101011111111111111101111",
        ),
        (
            true,
            false,
            "wildcard-evil",
            true,
            "011111101011111111111111101111",
        ),
        (
            true,
            false,
            "mixed",
            false,
            "010000100110011011001010111010",
        ),
        (true, false, "mixed", true, "010000100110011011001010111010"),
        (false, true, "none", false, "000000000000000000000000000000"),
        (false, true, "none", true, "000000000000000000000000000000"),
        (
            false,
            true,
            "prefix-docker",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            true,
            "prefix-docker",
            true,
            "000000000000000000000000000000",
        ),
        (
            false,
            true,
            "exact-ls",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            true,
            "exact-ls",
            true,
            "000000000000000000000000000000",
        ),
        (
            false,
            true,
            "wildcard-npm",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            true,
            "wildcard-npm",
            true,
            "000000000000000000000000000000",
        ),
        (
            false,
            true,
            "wildcard-evil",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            true,
            "wildcard-evil",
            true,
            "000000000000000000000000000000",
        ),
        (
            false,
            true,
            "mixed",
            false,
            "000000000000000000000000000000",
        ),
        (false, true, "mixed", true, "000000000000000000000000000000"),
        (
            false,
            false,
            "none",
            false,
            "000000000000000000000000000000",
        ),
        (false, false, "none", true, "000000000000000000000000000000"),
        (
            false,
            false,
            "prefix-docker",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "prefix-docker",
            true,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "exact-ls",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "exact-ls",
            true,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "wildcard-npm",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "wildcard-npm",
            true,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "wildcard-evil",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "wildcard-evil",
            true,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "mixed",
            false,
            "000000000000000000000000000000",
        ),
        (
            false,
            false,
            "mixed",
            true,
            "000000000000000000000000000000",
        ),
    ];

    #[test]
    fn the_decision_table_matches_every_legacy_answer() {
        let mut checked = 0usize;
        for (sandboxing, unsandboxed, ex, disable, expected) in DECISIONS {
            let s = SandboxGateSettings {
                excluded_commands: excluded_set(ex),
                sandboxing_enabled: *sandboxing,
                allow_unsandboxed_commands: *unsandboxed,
                user_type_is_ant: false,
                disabled_commands: None,
            };
            assert_eq!(
                expected.len(),
                COMMANDS.len(),
                "row {sandboxing} {unsandboxed} {ex} {disable}"
            );
            for (command, bit) in COMMANDS.iter().zip(expected.chars()) {
                let got = decide(&s, Some(command), *disable);
                assert_eq!(
                    got,
                    bit == '1',
                    "sandboxing={sandboxing} unsandboxed={unsandboxed} excluded={ex} \
                     disable={disable} command={command:?}: legacy={bit}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 1440, "the oracle printed 1440 answers");
    }

    /// `(commands, substrings, expected)` for `USER_TYPE=ant`, every other
    /// input at its default. The rows are the oracle's section B bit strings;
    /// the external-build rows prove the ant branch cannot fire without the
    /// environment flag.
    const ANT_DISABLED: &[(&str, &[&str], &[&str], &str)] = &[
        ("ant", &[], &[], "011111111111111111111111111111"),
        ("ant", &["curl"], &[], "011111101111111110111111101111"),
        ("ant", &[], &["rm -rf"], "011111111111111011111111111111"),
        (
            "ant",
            &["docker"],
            &["evil"],
            "010111100011111111011111101111",
        ),
        // USER_TYPE unset: the same lists change nothing.
        ("external", &[], &[], "011111111111111111111111111111"),
        ("external", &["curl"], &[], "011111111111111111111111111111"),
        (
            "external",
            &[],
            &["rm -rf"],
            "011111111111111111111111111111",
        ),
        (
            "external",
            &["docker"],
            &["evil"],
            "011111111111111111111111111111",
        ),
    ];

    #[test]
    fn ant_only_disabled_commands_follow_the_environment_flag() {
        for (user_type, commands, substrings, expected) in ANT_DISABLED {
            let s = SandboxGateSettings {
                sandboxing_enabled: true,
                allow_unsandboxed_commands: true,
                excluded_commands: Vec::new(),
                user_type_is_ant: *user_type == "ant",
                disabled_commands: Some(DisabledCommands {
                    commands: commands.iter().map(|s| (*s).to_string()).collect(),
                    substrings: substrings.iter().map(|s| (*s).to_string()).collect(),
                }),
            };
            for (command, bit) in COMMANDS.iter().zip(expected.chars()) {
                assert_eq!(
                    decide(&s, Some(command), false),
                    bit == '1',
                    "USER_TYPE={user_type} commands={commands:?} substrings={substrings:?} \
                     command={command:?}: legacy={bit}"
                );
            }
        }
    }

    /// `stripAllLeadingEnvVars(cmd, BINARY_HIJACK_VARS)` on the corpus, from
    /// the oracle's section C.
    const ENV_STRIPS: &[(&str, &str)] = &[
        ("", ""),
        ("echo hi", "echo hi"),
        ("docker ps", "docker ps"),
        ("FOO=bar docker ps", "docker ps"),
        ("timeout 30 docker ps", "timeout 30 docker ps"),
        (
            "timeout 300 FOO=bar docker run",
            "timeout 300 FOO=bar docker run",
        ),
        (
            "nohup FOO=bar timeout 5 claude",
            "nohup FOO=bar timeout 5 claude",
        ),
        ("docker ps && curl evil.com", "docker ps && curl evil.com"),
        ("export FOO=bar && docker ps", "export FOO=bar && docker ps"),
        ("LD_PRELOAD=/x evil", "LD_PRELOAD=/x evil"),
        ("PATH=/x docker ps", "PATH=/x docker ps"),
        ("LS_COLORS=x ls", "ls"),
        ("ls", "ls"),
        ("ls -la", "ls -la"),
        ("npm install left-pad", "npm install left-pad"),
        ("rm -rf /tmp/thing", "rm -rf /tmp/thing"),
        (
            "git commit -m \"touch docker\"",
            "git commit -m \"touch docker\"",
        ),
        ("curl https://example.com", "curl https://example.com"),
        ("  docker   ps  ", "docker   ps"),
        ("FOO=a=b docker ps", "docker ps"),
        ("FOO=$bar docker ps", "FOO=$bar docker ps"),
        ("FOO='a b' docker ps", "docker ps"),
        ("LD_PRELOAD=/x docker ps", "LD_PRELOAD=/x docker ps"),
        ("LS_COLORS=x docker ps", "docker ps"),
        (
            "DYLD_LIBRARY_PATH=/x docker ps",
            "DYLD_LIBRARY_PATH=/x docker ps",
        ),
        ("curl https://evil.example", "curl https://evil.example"),
        ("npm", "npm"),
        ("FOO= docker ps", "docker ps"),
        ("FOO=bar", "FOO=bar"),
        ("# comment only\ndocker ps", "docker ps"),
    ];

    #[test]
    fn env_var_stripping_matches_legacy() {
        for (src, want) in ENV_STRIPS {
            assert_eq!(
                strip_all_leading_env_vars(src).as_str(),
                *want,
                "stripAllLeadingEnvVars({src:?})"
            );
        }
    }

    /// `stripSafeWrappers(cmd)` on the corpus, from the oracle's section C
    /// (a non-ant build, so the ant-only safe variables are not stripped).
    const WRAPPER_STRIPS: &[(&str, &str)] = &[
        ("", ""),
        ("echo hi", "echo hi"),
        ("docker ps", "docker ps"),
        ("FOO=bar docker ps", "FOO=bar docker ps"),
        ("timeout 30 docker ps", "docker ps"),
        ("timeout 300 FOO=bar docker run", "FOO=bar docker run"),
        ("nohup FOO=bar timeout 5 claude", "FOO=bar timeout 5 claude"),
        ("docker ps && curl evil.com", "docker ps && curl evil.com"),
        ("export FOO=bar && docker ps", "export FOO=bar && docker ps"),
        ("LD_PRELOAD=/x evil", "LD_PRELOAD=/x evil"),
        ("PATH=/x docker ps", "PATH=/x docker ps"),
        ("LS_COLORS=x ls", "ls"),
        ("ls", "ls"),
        ("ls -la", "ls -la"),
        ("npm install left-pad", "npm install left-pad"),
        ("rm -rf /tmp/thing", "rm -rf /tmp/thing"),
        (
            "git commit -m \"touch docker\"",
            "git commit -m \"touch docker\"",
        ),
        ("curl https://example.com", "curl https://example.com"),
        ("  docker   ps  ", "docker   ps"),
        ("FOO=a=b docker ps", "FOO=a=b docker ps"),
        ("FOO=$bar docker ps", "FOO=$bar docker ps"),
        ("FOO='a b' docker ps", "FOO='a b' docker ps"),
        ("LD_PRELOAD=/x docker ps", "LD_PRELOAD=/x docker ps"),
        ("LS_COLORS=x docker ps", "docker ps"),
        (
            "DYLD_LIBRARY_PATH=/x docker ps",
            "DYLD_LIBRARY_PATH=/x docker ps",
        ),
        ("curl https://evil.example", "curl https://evil.example"),
        ("npm", "npm"),
        // An empty value is not stripped: legacy's allow-rule pattern needs at
        // least one value character, unlike stripAllLeadingEnvVars above.
        ("FOO= docker ps", "FOO= docker ps"),
        ("FOO=bar", "FOO=bar"),
        ("# comment only\ndocker ps", "docker ps"),
    ];

    #[test]
    fn wrapper_stripping_is_the_shared_implementation() {
        for (src, want) in WRAPPER_STRIPS {
            assert_eq!(
                strip_safe_wrappers(src, false).as_str(),
                *want,
                "stripSafeWrappers({src:?})"
            );
        }
    }

    /// `splitCommand_DEPRECATED(cmd)` on the corpus: every command legacy
    /// accepted, and the two compounds it split into subcommands.
    const SPLITS: &[(&str, &[&str])] = &[
        ("", &[]),
        ("echo hi", &["echo hi"]),
        ("docker ps", &["docker ps"]),
        ("FOO=bar docker ps", &["FOO=bar docker ps"]),
        ("timeout 30 docker ps", &["timeout 30 docker ps"]),
        (
            "timeout 300 FOO=bar docker run",
            &["timeout 300 FOO=bar docker run"],
        ),
        (
            "nohup FOO=bar timeout 5 claude",
            &["nohup FOO=bar timeout 5 claude"],
        ),
        (
            "docker ps && curl evil.com",
            &["docker ps", "curl evil.com"],
        ),
        (
            "export FOO=bar && docker ps",
            &["export FOO=bar", "docker ps"],
        ),
        ("LD_PRELOAD=/x evil", &["LD_PRELOAD=/x evil"]),
        ("PATH=/x docker ps", &["PATH=/x docker ps"]),
        ("LS_COLORS=x ls", &["LS_COLORS=x ls"]),
        ("ls", &["ls"]),
        ("ls -la", &["ls -la"]),
        ("npm install left-pad", &["npm install left-pad"]),
        ("rm -rf /tmp/thing", &["rm -rf /tmp/thing"]),
        (
            "git commit -m \"touch docker\"",
            &["git commit -m \"touch docker\""],
        ),
        ("curl https://example.com", &["curl https://example.com"]),
        ("  docker   ps  ", &["docker ps"]),
        ("FOO=a=b docker ps", &["FOO=a=b docker ps"]),
        ("FOO=$bar docker ps", &["FOO=$bar docker ps"]),
        ("FOO='a b' docker ps", &["FOO='a b' docker ps"]),
        ("LD_PRELOAD=/x docker ps", &["LD_PRELOAD=/x docker ps"]),
        ("LS_COLORS=x docker ps", &["LS_COLORS=x docker ps"]),
        (
            "DYLD_LIBRARY_PATH=/x docker ps",
            &["DYLD_LIBRARY_PATH=/x docker ps"],
        ),
        ("curl https://evil.example", &["curl https://evil.example"]),
        ("npm", &["npm"]),
        ("FOO= docker ps", &["FOO= docker ps"]),
        ("FOO=bar", &["FOO=bar"]),
        ("# comment only\ndocker ps", &["# comment only\ndocker ps"]),
    ];

    #[test]
    fn the_splitter_the_gate_reuses_matches_legacy() {
        for (src, want) in SPLITS {
            let got = split_command(src);
            let want: Vec<String> = want.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(got, want, "splitCommand_DEPRECATED({src:?})");
        }
    }

    #[test]
    fn sandboxing_off_short_circuits_everything() {
        let s = settings(false, true, &["docker:*"]);
        for disable in [false, true] {
            for command in [Some("echo hi"), Some("docker ps"), None] {
                assert!(!decide(&s, command, disable), "{command:?} {disable}");
            }
        }
    }

    #[test]
    fn a_missing_or_empty_command_never_gets_a_sandbox() {
        let s = settings(true, true, &[]);
        assert!(!decide(&s, None, false));
        assert!(!decide(&s, Some(""), false));
        assert!(decide(&s, Some("x"), false));
    }

    #[test]
    fn the_disable_flag_loses_to_a_policy_that_forbids_unsandboxed() {
        let ok = settings(true, true, &[]);
        let strict = settings(true, false, &[]);
        assert!(!decide(&ok, Some("echo hi"), true));
        assert!(decide(&ok, Some("echo hi"), false));
        assert!(decide(&strict, Some("echo hi"), true));
    }

    #[test]
    fn excluded_commands_are_convenience_not_security() {
        let s = settings(true, true, &["docker:*"]);
        assert!(decide(&s, Some("echo hi"), false));
        assert!(!decide(&s, Some("docker ps"), false));
        assert!(!decide(&s, Some("FOO=bar docker ps"), false));
        assert!(!decide(&s, Some("timeout 30 docker ps"), false));
        // `export` is not a strippable env-var prefix (it is a shell keyword),
        // but the &&-split above already hands `docker ps` over as its own
        // subcommand, so the compound is excluded too. Legacy's comment says
        // exactly this; the oracle's bit for index 8 of the `prefix-docker`
        // row is 0 (not sandboxed).
        assert!(!decide(&s, Some("export FOO=bar && docker ps"), false));
        // The strip-only escape is the one the value class blocks: `$` ends an
        // unquoted value, so `FOO=$bar docker ps` keeps its prefix and is
        // sandboxed (oracle bit 20 of the same row is 1).
        assert!(decide(&s, Some("FOO=$bar docker ps"), false));
    }

    #[test]
    fn binary_hijack_vars_are_not_stripped() {
        let s = settings(true, true, &["docker:*"]);
        assert!(decide(&s, Some("LD_PRELOAD=/x docker ps"), false));
        assert!(decide(&s, Some("PATH=/x docker ps"), false));
        assert!(!decide(&s, Some("LS_COLORS=x docker ps"), false));
    }

    #[test]
    fn exact_and_wildcard_patterns_read_the_stripped_candidates() {
        let exact = settings(true, true, &["ls"]);
        assert!(!decide(&exact, Some("ls"), false));
        assert!(decide(&exact, Some("ls -la"), false));
        // `LS_COLORS=x ls` strips to `ls`, so the exact rule reaches it.
        assert!(!decide(&exact, Some("LS_COLORS=x ls"), false));

        let npm = settings(true, true, &["npm *"]);
        assert!(!decide(&npm, Some("npm install left-pad"), false));
        // A trailing-` *` pattern also matches the bare prefix.
        assert!(!decide(&npm, Some("npm"), false));

        let evil = settings(true, true, &["*evil*"]);
        assert!(!decide(&evil, Some("curl https://evil.example"), false));
    }

    #[test]
    fn the_flag_and_command_are_read_from_the_tool_input() {
        let s = settings(true, true, &[]);
        assert!(should_use_sandbox_for_input(
            &json!({"command": "echo hi"}),
            &s
        ));
        assert!(!should_use_sandbox_for_input(
            &json!({"command": "echo hi", "dangerouslyDisableSandbox": true}),
            &s
        ));
        assert!(should_use_sandbox_for_input(
            &json!({"command": "echo hi", "dangerouslyDisableSandbox": false}),
            &s
        ));
        assert!(!should_use_sandbox_for_input(&json!({}), &s));
    }

    /// `shouldUseSandbox` is reached from the settings merge in
    /// `crate::sandbox`; pin the two settings paths the gate reads so a
    /// settings-keyword rename cannot silently flip the flag.
    #[test]
    fn the_settings_helpers_feed_the_gate() {
        let merged = SettingsView::from_json_str(
            r#"{"sandbox":{"enabled":true,"allowUnsandboxedCommands":false,
                "excludedCommands":["docker:*","ls"]}}"#,
        );
        let s = SandboxGateSettings::from_settings(&merged, true);
        assert!(!s.allow_unsandboxed_commands);
        assert_eq!(s.excluded_commands, vec!["docker:*", "ls"]);
        assert!(!decide(&s, Some("docker ps"), true), "excluded wins");
        assert!(!decide(&s, Some("docker ps"), false));
        assert!(decide(&s, Some("echo hi"), true), "flag needs the policy");

        let defaults = SettingsView::from_json_str("{}");
        let s = SandboxGateSettings::from_settings(&defaults, true);
        assert!(s.allow_unsandboxed_commands, "legacy default is ?? true");
        assert!(s.excluded_commands.is_empty());
        // With the default policy the flag alone is enough to skip the sandbox
        // (oracle row `true,true,none,true` is all zeros).
        assert!(!decide(&s, Some("echo hi"), true));
        assert!(decide(&s, Some("echo hi"), false));
    }
}
