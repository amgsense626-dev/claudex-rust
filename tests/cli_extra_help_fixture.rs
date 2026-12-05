//! Per-subcommand help for the ten legacy-NAMED verbs that the legacy build
//! used for parity does not register and that this CLI implements itself --
//! lane r92-helpver.
//!
//! The four verb families in this repo now have four kinds of help contract:
//!
//! * the eight verbs the legacy build REGISTERS (`agents`, `auth`, `doctor`,
//!   `install`, `mcp`, `plugin|plugins`, `setup-token`, `update|upgrade`) --
//!   byte equality against captured legacy output, in
//!   `tests/cli_subcommand_help_fixture.rs`, `tests/cli_fixture.rs` and
//!   `tests/cli_plugin_fixture.rs`;
//! * the nine Rust-only extension verbs -- authored blocks that disclose the
//!   extension, in `tests/cli_extension_help_fixture.rs`;
//! * the ten verbs here -- legacy names, absent from the runnable legacy
//!   build, so there is nothing to be byte-equal TO; and
//! * `provider`/`compact` and `remote-control`/`remote`, whose `--help` cannot
//!   reach the renderer at all (see the note at the end of this file).
//!
//! ## Provenance of the classification (measured 2026-11-04)
//!
//! From the main checkout, `bun run ./src/bootstrap-entry.ts <verb> --help` was
//! run for `server ssh open auto-mode up rollback log error export task
//! completion`, plus controls `zzz-not-a-verb` and `status`. Every one exited
//! 0 with 8491 bytes / 67 lines on stdout -- byte-identical to the TOP-LEVEL
//! help -- and empty stderr. That is commander's unknown-command fallback, so
//! the legacy build registers none of these names. The captures live under
//! `target/r92-helpver/legacy-<verb>.txt` in the lane's worktree and the route
//! is recorded in `.loop/r92-helpver/LANE-NOTE.md`.
//!
//! The blocks are authored here and mirrored in `rust/commands.rs`, written
//! with explicit `\n` escapes rather than multi-line literals: this repo checks
//! sources out with CRLF and an untracked golden under that setting is not
//! something a byte comparison should depend on (same form as the auth goldens
//! and the r55b/r55c fixtures).

use std::process::Command;

const VERBS: [(&str, &str); 10] = [
    ("server", SERVER_HELP),
    ("ssh", SSH_HELP),
    ("open", OPEN_HELP),
    ("auto-mode", AUTO_MODE_HELP),
    ("up", UP_HELP),
    ("log", LOG_HELP),
    ("error", ERROR_HELP),
    ("export", EXPORT_HELP),
    ("task", TASK_HELP),
    ("completion", COMPLETION_HELP),
];

/// Each verb answers both flag spellings with its authored block on stdout at
/// rc 0, where it previously printed clap's generic
/// `Usage: codeness.exe <verb> [ARGS]...` stub.
///
/// This is the gate for the `disable_help_flag = true` attributes on `Server`,
/// `Ssh`, `Open`, `AutoMode`, `Up`, `Log`, `Error`, `Export`, `Task` and
/// `Completion` (`rust/cli_args.rs`) and for their arms in
/// `subcommand_help_text` (`rust/commands.rs`). Drop one attribute and that
/// verb fails here with clap's stub in `left`; the in-process tests in
/// `rust/commands.rs` cannot see that because they call the function directly.
#[test]
fn ten_extra_verbs_print_authored_help_on_both_flag_spellings() {
    let dir = tempfile::tempdir().unwrap();
    for (verb, wanted) in VERBS {
        for spelling in ["--help", "-h"] {
            let out = run(dir.path(), &[verb, spelling]);
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(
                out.status.code(),
                Some(0),
                "`codeness {verb} {spelling}` exited {:?}, stderr={stderr:?}",
                out.status.code()
            );
            assert_eq!(
                stdout, wanted,
                "`codeness {verb} {spelling}` printed the wrong bytes"
            );
            assert!(
                !stdout.contains("[ARGS]..."),
                "clap still intercepted the help flag for `{verb} {spelling}`: {stdout:?}"
            );
            assert!(
                stderr.is_empty(),
                "`codeness {verb} {spelling}` also wrote to stderr: {stderr:?}"
            );
        }
    }
}

/// The `rollback` alias shares `up`'s variant, so it must share its bytes.
/// Left to clap, the alias path would print `Usage: codeness.exe rollback
/// [ARGS]...` while `up --help` printed the authored block -- the same split
/// the `plugins` and `upgrade` aliases had to be fixed for.
#[test]
fn rollback_alias_shares_up_help_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let alias =
        String::from_utf8_lossy(&run(dir.path(), &["rollback", "--help"]).stdout).into_owned();
    let canonical =
        String::from_utf8_lossy(&run(dir.path(), &["up", "--help"]).stdout).into_owned();
    assert_eq!(alias, UP_HELP, "`rollback --help` diverged from the block");
    assert_eq!(
        alias, canonical,
        "`rollback --help` and `up --help` disagree"
    );
}

/// Every block discloses that it describes this CLI's own implementation and
/// none borrows commander's `Display help for command` wording or claims the
/// legacy program name. A block that did would look like a legacy capture to
/// the next reader while actually being authored here -- the same failure mode
/// `tests/cli_extension_help_fixture.rs` guards against.
#[test]
fn every_block_discloses_the_extension_and_mimics_no_legacy_wording() {
    for (verb, wanted) in VERBS {
        assert!(
            wanted.contains("CodeNess (Rust) extension"),
            "`{verb}` help does not disclose that it is a CodeNess extension: {wanted:?}"
        );
        assert!(
            !wanted.contains("Display help for command"),
            "`{verb}` help reuses commander's exact help-row wording: {wanted:?}"
        );
        assert!(
            !wanted.contains("Usage: codeness-legacy"),
            "`{verb}` help claims the legacy program name it never ran: {wanted:?}"
        );
        assert!(
            wanted.contains("8491 bytes"),
            "`{verb}` help must state the measured legacy fallback: {wanted:?}"
        );
    }
}

/// Help wins over the tokens a verb would otherwise reject, uniformly with the
/// five legacy verbs and the nine extension verbs: the shared
/// `subcommand_help_text` scan walks every token after the verb.
#[test]
fn help_flag_anywhere_after_the_verb_prints_the_block() {
    let dir = tempfile::tempdir().unwrap();
    for (verb, wanted) in VERBS {
        for argv in [vec![verb, "--help", "extra"], vec![verb, "extra", "--help"]] {
            let out = run(dir.path(), &argv);
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(
                out.status.code(),
                Some(0),
                "`codeness {}` exited {:?}, stderr={stderr:?}",
                argv.join(" "),
                out.status.code()
            );
            assert_eq!(
                stdout,
                wanted,
                "`codeness {}` did not print the pinned block",
                argv.join(" ")
            );
        }
    }
}

/// `disable_help_flag` widens what reaches the handlers, so a verb whose real
/// action silently BECAME a help print would pass every test above. These are
/// the refusal/usage paths of the ten verbs, asserted positively, plus the two
/// implemented actions that do not need a session.
#[test]
fn the_ten_verbs_keep_their_non_help_behaviour() {
    let dir = tempfile::tempdir().unwrap();

    for verb in ["up", "log", "error", "task"] {
        let out = run(dir.path(), &[verb]);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(
            out.status.code(),
            Some(1),
            "bare `{verb}` must still refuse, stderr={stderr:?}"
        );
        assert!(
            stderr.contains("service is unavailable in this build"),
            "bare `{verb}` lost its refusal: {stderr:?}"
        );
        assert!(
            !String::from_utf8_lossy(&out.stdout).starts_with("Usage: codeness"),
            "bare `{verb}` printed help instead of refusing"
        );
    }

    for (verb, needle) in [
        ("server", "usage: codeness server"),
        ("ssh", "usage: codeness ssh"),
        ("open", "usage: codeness open"),
    ] {
        let out = run(dir.path(), &[verb]);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(
            out.status.code(),
            Some(1),
            "bare `{verb}` must still report its usage, stderr={stderr:?}"
        );
        assert!(
            stderr.contains(needle),
            "bare `{verb}` lost its usage line: {stderr:?}"
        );
    }

    let auto_mode = run(dir.path(), &["auto-mode"]);
    assert_eq!(
        auto_mode.status.code(),
        Some(2),
        "bare `auto-mode` must still exit 2"
    );
    assert!(
        String::from_utf8_lossy(&auto_mode.stderr).contains("usage: codeness auto-mode"),
        "bare `auto-mode` lost its usage line: {:?}",
        String::from_utf8_lossy(&auto_mode.stderr)
    );

    let defaults = run(dir.path(), &["auto-mode", "defaults"]);
    assert_eq!(
        defaults.status.code(),
        Some(0),
        "`auto-mode defaults` must still print the rule set"
    );
    assert!(
        String::from_utf8_lossy(&defaults.stdout).contains("\"allow\""),
        "`auto-mode defaults` stopped printing rules: {:?}",
        String::from_utf8_lossy(&defaults.stdout)
    );

    let completion = run(dir.path(), &["completion", "bash"]);
    assert_eq!(
        completion.status.code(),
        Some(0),
        "`completion bash` must still emit a script"
    );
    assert!(
        !completion.stdout.is_empty(),
        "`completion bash` emitted nothing"
    );
    let bad_shell = run(dir.path(), &["completion", "not-a-shell"]);
    assert_eq!(
        bad_shell.status.code(),
        Some(1),
        "`completion not-a-shell` must still be refused"
    );
}

/// The bare word `help` is NOT a help request on these verbs -- it is a
/// positional and each handler refuses it. (`export help` reaches the handler
/// with no session to export in a fresh temp dir; `server help` is an unknown
/// subcommand; `auto-mode help` is unknown; `completion help` is an unsupported
/// shell.) The point of the assertion is that none of them prints a help block
/// on stdout at rc 0.
#[test]
fn bare_help_word_still_refuses_rather_than_printing_help() {
    let dir = tempfile::tempdir().unwrap();
    for (verb, _) in VERBS {
        let out = run(dir.path(), &[verb, "help"]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_ne!(
            out.status.code(),
            Some(0),
            "`codeness {verb} help` was accepted; stdout={stdout:?}"
        );
        assert!(
            !stdout.contains("Usage: codeness"),
            "`codeness {verb} help` printed a help block instead of refusing: {stdout:?}"
        );
    }
}

/// A global `--help` placed BEFORE the verb is this CLI's top-level help, never
/// a verb's own block. The interception lives downstream of clap's global
/// flag, so this asserts the ten attributes did not let a subcommand block leak
/// into the global-help path.
#[test]
fn global_help_before_the_verb_does_not_print_a_subcommand_block() {
    let dir = tempfile::tempdir().unwrap();
    for (verb, _) in VERBS {
        let out = run(dir.path(), &["--help", verb]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            out.status.code(),
            Some(0),
            "`codeness --help {verb}` must exit 0"
        );
        for (block_verb, block) in VERBS {
            assert!(
                !stdout.contains(block),
                "`codeness --help {verb}` leaked the `{block_verb}` help block into the top-level help"
            );
        }
    }
}

/// Four verbs are NOT covered above and this pins why: their `--help` never
/// reaches `commands::subcommand_help_text`, because another layer claims the
/// argv first. `provider`/`compact` are intercepted in `rust/main.rs` before
/// dispatch (`main.rs` lines ~281-285), so clap's stub is still what prints.
/// `remote-control`/`remote` are claimed by the bootstrap fast path
/// (`rust/bootstrap.rs:279-282`), so `--help` reaches the transport handler and
/// exits 1 with the transport message -- which is not a help block either.
///
/// This lane does not own `main.rs` or `bootstrap.rs`. If a later lane routes
/// those four, this test goes red and should be REPLACED by real assertions
/// over the new blocks, not deleted-and-forgotten: the stale-stub assertion is
/// here so the gap cannot silently look finished.
#[test]
fn four_verbs_still_bypass_the_help_renderer_pending_main_and_bootstrap() {
    let dir = tempfile::tempdir().unwrap();

    // `provider` and `compact` were the two stale-stub cases this test used to
    // pin. `main.rs` now routes both, so per this test's own instruction the
    // assertion is REPLACED with real ones over the new blocks rather than
    // deleted. Each still has to be a genuine help block that exits 0, and each
    // still has to describe itself as this build's own surface.
    let provider = run(dir.path(), &["provider", "--help"]);
    let provider_stdout = String::from_utf8_lossy(&provider.stdout).into_owned();
    assert_eq!(
        provider.status.code(),
        Some(0),
        "provider --help must exit 0"
    );
    assert!(
        provider_stdout.starts_with("Usage: codeness provider"),
        "provider --help must be its real usage block, not clap's stub: {provider_stdout:?}"
    );
    assert!(
        provider_stdout.contains("List, inspect and edit the configured API providers"),
        "provider --help lost its description: {provider_stdout:?}"
    );

    let compact = run(dir.path(), &["compact", "--help"]);
    let compact_stdout = String::from_utf8_lossy(&compact.stdout).into_owned();
    assert_eq!(compact.status.code(), Some(0), "compact --help must exit 0");
    assert!(
        compact_stdout.starts_with("Usage: codeness compact"),
        "compact --help must be its real usage block, not clap's stub: {compact_stdout:?}"
    );
    assert!(
        compact_stdout.contains("Compact the most recent Rust-native session"),
        "compact --help lost its description: {compact_stdout:?}"
    );

    for verb in ["remote-control", "remote"] {
        // Round 100 wired the bridge host: `--help` now reaches the real
        // handler (`dispatch_remote_control` → legacy help text, exit 0).
        let out = run(dir.path(), &[verb, "--help"]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            out.status.code(),
            Some(0),
            "`codeness {verb} --help` must exit 0 with legacy help: stderr={:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("Remote Control - Connect your local environment"),
            "`codeness {verb} --help` missing legacy help: {stdout:?}"
        );
    }
}

/// `assistant` is clap's alias on the `remote-control` variant. The five
/// bootstrap fast-path spellings (`remote-control rc remote sync bridge`,
/// `rust/bootstrap.rs:279-282`) render the bridge host's own help before clap
/// ever parses, but `assistant` is NOT in that set, so it used to reach clap:
/// measured, `codeness assistant --help` printed
/// `Usage: codeness.exe remote-control [ARGS]...` — clap's stub, advertising an
/// `[ARGS]...` positional this verb does not honour. `disable_help_flag` on the
/// variant now lets the token fall through: `dispatch_command` names the variant
/// `remote-control` (`rust/commands.rs:558`), `subcommand_help_text` has no
/// `remote-control` arm, so `service_notice` reaches `remote_control_command`
/// (`rust/commands.rs:6952`), which prints the family's own connect usage at rc 1
/// — the same honest notice every other argv of this family gets. Legacy's own
/// `assistant --help` cannot be mirrored here: it crashes in this restored tree
/// (`error: Cannot find package 'commander' …`, rc 1, 162 B on stderr, measured),
/// so there are no legacy bytes to be equal to and the assertion is the absence
/// of a clap stub, not a byte match.
#[test]
fn assistant_alias_no_longer_prints_a_clap_stub() {
    let dir = tempfile::tempdir().unwrap();
    for spelling in ["--help", "-h"] {
        let out = run(dir.path(), &["assistant", spelling]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            !stdout.contains("[ARGS]...") && !stdout.contains("Usage: codeness.exe"),
            "`codeness assistant {spelling}` still printed clap's stub: stdout={stdout:?}"
        );
        assert!(
            stdout.is_empty(),
            "`codeness assistant {spelling}` wrote the stub to stdout: {stdout:?}"
        );
        assert!(
            stderr.contains("usage: codeness remote-control connect"),
            "`codeness assistant {spelling}` lost the family usage: stderr={stderr:?}"
        );
    }

    // The five fast-path spellings still reach the bridge host's own help,
    // unaffected by the alias attribute change.
    for verb in ["remote-control", "rc", "remote", "sync", "bridge"] {
        let out = run(dir.path(), &[verb, "--help"]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            out.status.code(),
            Some(0),
            "`codeness {verb} --help` must exit 0, stderr={:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("Remote Control - Connect your local environment"),
            "`codeness {verb} --help` lost the bridge host help: {stdout:?}"
        );
    }
}

fn run(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-absent"))
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        .args(args)
        .output()
        .expect("the codeness binary runs")
}

// Mirrors of the `rust/commands.rs` blocks, written with explicit `\n` escapes
// rather than multi-line literals. Editing production help silently is
// impossible: it has to be changed in both places deliberately.

const SERVER_HELP: &str = concat!(
    "Usage: codeness server create <URL> [--auth-token TOKEN] [--cwd PATH]\n",
    "                               [--dangerously-skip-permissions]\n",
    "       codeness server connect <WS_URL|cc+unix://SOCKET|SESSION_ID> <PROMPT>\n",
    "                              [--auth-token TOKEN] [--dangerously-skip-permissions]\n",
    "       codeness server list\n",
    "       codeness server forget <SESSION_ID>\n",
    "\n",
    "Manage direct-connect sessions against a codeness server (rust/commands.rs,\n",
    "server_command). `create` POSTs to <URL>/sessions, requires an http(s) URL with\n",
    "no embedded credentials and an existing --cwd directory (default: the current\n",
    "directory), and records the returned session_id/ws_url in the local server\n",
    "index, printing that record as JSON. `connect` opens the control plane for a\n",
    "ws(s):// URL, a local cc+unix:// socket (Unix hosts only), or a session id from\n",
    "the index, and sends PROMPT. `list` prints the index as JSON; `forget` removes\n",
    "one session id. A bearer token comes from --auth-token, else\n",
    "CLAUDE_CODE_OAUTH_TOKEN / ANTHROPIC_AUTH_TOKEN, else the config's oauth.json.\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension: the legacy build used for parity\n",
    "does not register `server` -- `codeness-legacy server --help` answers the\n",
    "top-level help (8491 bytes, measured). This text describes the Rust implementation.\n",
);

const SSH_HELP: &str = concat!(
    "Usage: codeness ssh <HOST> [DIR] -p <PROMPT> [--model MODEL]\n",
    "       [--resume VALUE] [--permission-mode MODE] [--continue|-c]\n",
    "       [--dangerously-skip-permissions]\n",
    "\n",
    "Run `codeness -p PROMPT` on HOST through the system ssh client\n",
    "(rust/commands.rs, ssh_command), optionally after `cd DIR`. --model, --resume\n",
    "and --permission-mode are forwarded to the remote codeness together with\n",
    "--continue/-c and --dangerously-skip-permissions. HOST and DIR are validated\n",
    "before the spawn: HOST may not contain whitespace, quotes, or control\n",
    "characters, and DIR must be nonempty and NUL-free. Interactive ssh mode is not\n",
    "migrated, so -p is required.\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension: the legacy build used for parity\n",
    "does not register `ssh` -- `codeness-legacy ssh --help` answers the top-level\n",
    "help (8491 bytes, measured). This text describes the Rust implementation.\n",
);

const OPEN_HELP: &str = concat!(
    "Usage: codeness open <cc://|http(s)://|ws(s)://|cc+unix://...> -p <PROMPT>\n",
    "       [--auth-token TOKEN] [--output-format text]\n",
    "       [--dangerously-skip-permissions]\n",
    "\n",
    "Open a direct-connect session and send PROMPT over its websocket control plane\n",
    "(rust/commands.rs, open_command). An http(s):// or cc:// target first creates a\n",
    "session and connects to the returned ws URL; ws(s):// connects directly;\n",
    "cc+unix:// uses a local Unix socket (Unix hosts only). `cc://host` is rewritten\n",
    "to https://host, and authToken/auth_token/token query parameters become the\n",
    "bearer token. Only --output-format text is supported so far, and a -p prompt is\n",
    "required; interactive mode is not migrated.\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension: the legacy build used for parity\n",
    "does not register `open` -- `codeness-legacy open --help` answers the top-level\n",
    "help (8491 bytes, measured). This text describes the Rust implementation.\n",
);

const AUTO_MODE_HELP: &str = concat!(
    "Usage: codeness auto-mode <defaults|config|critique [--model <MODEL>]>\n",
    "\n",
    "Inspect the auto-mode classifier rules (rust/auto_mode.rs).\n",
    "  defaults  print the built-in default rule set as JSON.\n",
    "  config    print the effective rules after merging the enabled settings sources\n",
    "            (--setting-sources filters the layers).\n",
    "  critique  requires the classifier provider; this build exits 5 with a message\n",
    "            instead of reviewing the rules.\n",
    "\n",
    "With no subcommand it prints this usage on stderr and exits 2, and so does an\n",
    "unknown subcommand.\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension: the legacy build used for parity\n",
    "does not register `auto-mode` -- `codeness-legacy auto-mode --help` answers the\n",
    "top-level help (8491 bytes, measured). This text describes the Rust implementation.\n",
);

const UP_HELP: &str = concat!(
    "Usage: codeness up\n",
    "\n",
    "Reserved verb. The `up` (alias `rollback`) service is not implemented in this\n",
    "build: invoking it exits 1 with `codeness: CodeNess up service is unavailable in\n",
    "this build` (rust/commands.rs, service_notice).\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension placeholder: the legacy build used\n",
    "for parity registers neither `up` nor `rollback` -- both --help spellings answer\n",
    "the top-level help (8491 bytes, measured) -- and the Rust handler is a refusal,\n",
    "so there are no legacy bytes to match.\n",
);

const LOG_HELP: &str = concat!(
    "Usage: codeness log\n",
    "\n",
    "Reserved verb. The `log` service is not implemented in this build: invoking it\n",
    "exits 1 with `codeness: CodeNess log service is unavailable in this build`\n",
    "(rust/commands.rs, service_notice).\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension placeholder: the legacy build used\n",
    "for parity does not register `log` -- `codeness-legacy log --help` answers the\n",
    "top-level help (8491 bytes, measured) -- and the Rust handler is a refusal, so\n",
    "there are no legacy bytes to match.\n",
);

const ERROR_HELP: &str = concat!(
    "Usage: codeness error\n",
    "\n",
    "Reserved verb. The `error` service is not implemented in this build: invoking it\n",
    "exits 1 with `codeness: CodeNess error service is unavailable in this build`\n",
    "(rust/commands.rs, service_notice).\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension placeholder: the legacy build used\n",
    "for parity does not register `error` -- `codeness-legacy error --help` answers the\n",
    "top-level help (8491 bytes, measured) -- and the Rust handler is a refusal, so\n",
    "there are no legacy bytes to match.\n",
);

const EXPORT_HELP: &str = concat!(
    "Usage: codeness export [OUTPUT]\n",
    "       codeness export SESSION_ID OUTPUT\n",
    "       codeness export [--session SESSION_ID] [--output PATH | --stdout] [--json]\n",
    "\n",
    "Render a Rust-native session as text and write it to a file, or print it with\n",
    "--stdout (rust/commands.rs, export_command). With no SESSION_ID it uses the most\n",
    "recent session for the current directory. The output path is confined to the\n",
    "current directory: absolute paths and `..` components are refused. With --json,\n",
    "a successful file write prints {session_id,path,bytes}; --stdout and --json\n",
    "cannot be combined.\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension: the legacy build used for parity\n",
    "does not register `export` -- `codeness-legacy export --help` answers the\n",
    "top-level help (8491 bytes, measured). This text describes the Rust implementation.\n",
);

const TASK_HELP: &str = concat!(
    "Usage: codeness task\n",
    "\n",
    "Reserved verb. The `task` service is not implemented in this build: invoking it\n",
    "exits 1 with `codeness: CodeNess task service is unavailable in this build`\n",
    "(rust/commands.rs, service_notice).\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension placeholder: the legacy build used\n",
    "for parity does not register `task` -- `codeness-legacy task --help` answers the\n",
    "top-level help (8491 bytes, measured) -- and the Rust handler is a refusal, so\n",
    "there are no legacy bytes to match.\n",
);

const COMPLETION_HELP: &str = concat!(
    "Usage: codeness completion [bash|zsh|fish|powershell]\n",
    "\n",
    "Print a shell completion script for the named shell (default: bash) covering\n",
    "the commands and flags this build advertises (rust/commands.rs,\n",
    "completion_command). More than one argument, or an unsupported shell, is\n",
    "refused with the same usage line.\n",
    "\n",
    "Options:\n",
    "  -h, --help  Show help for this command\n",
    "\n",
    "This subcommand is a CodeNess (Rust) extension: the legacy build used for parity\n",
    "does not register `completion` -- `codeness-legacy completion --help` answers the\n",
    "top-level help (8491 bytes, measured). This text describes the Rust implementation.\n",
);
