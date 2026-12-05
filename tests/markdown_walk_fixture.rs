//! Real-tree proof for `src/utils/markdownConfigLoader.ts`.
//!
//! ## What this file drives, and why in two ways
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so an integration test
//! cannot `use codeness::markdown_config::…`. The ancestor walk and the
//! frontmatter normalisers are therefore exercised by mounting the shipped
//! module verbatim (`#[path = "../rust/markdown_config.rs"]`) — not a copy —
//! over a real temp home/cwd/ancestor tree. The two loaders that consume it are
//! exercised through the shipped binary:
//!
//! - commands — the real `initialize` control response to a piped
//!   `--input-format stream-json` session, which returns
//!   `SDKControlInitializeResponse.commands` from the complete interactive
//!   command catalog (`rust/main.rs` `SystemInitFacts::collect`); headless `-p`
//!   intentionally advertises only `HEADLESS_SLASH_COMMANDS`.
//! - agents — `codeness agents`, the listing `rust/agents.rs::print_agents`
//!   renders from `load_agents_from`.
//!
//! No mocked file lists: every path asserted below is a file written into the
//! fixture, or a directory the walk must not reach.
//!
//! ## Tree the fixture builds
//!
//! ```text
//! <tmp>/home/                         USERPROFILE — the user root, never a project dir
//!   .claude/commands/home-only.md     must NOT be listed as a project command
//!   .claude/agents/home-agent.md      home agent (user root; excluded with --setting-sources project)
//!   work/                             above the repository
//!     .claude/commands/above.md       must NOT be walked to
//!     .claude/agents/above-agent.md   must NOT be walked to
//!     repo/                           git boundary (contains .git/)
//!       .claude/commands/repo.md
//!       .codeness/commands/repo-rust.md
//!       .claude/commands/dup.md       shallow duplicate, must LOSE to the deeper one
//!       .claude/agents/repo-agent.md
//!       .claude/agents/dup-agent.md   shallow duplicate, WINS the agent tie (legacy last-wins)
//!       sub/
//!         .claude/commands/ancestor.md
//!         .claude/agents/ancestor-agent.md
//!         deeper/                     cwd
//!           .claude/commands/deep.md
//!           .claude/commands/dup.md   deep duplicate, must WIN (legacy first-wins for commands)
//!           .claude/agents/deep-agent.md
//!           .claude/agents/dup-agent.md
//!       vendor/nested/pkg/            nested repo inside the session project
//!   plain/a/b/                        no git anywhere below home
//! ```
//!
//! The r142 tests add four more real trees, built inside each test:
//!
//! ```text
//! temp/legacy/commands, temp/managed/.claude/commands,
//! temp/rust/commands                managed and user command roots
//! temp/legacy/commands/team/shared.md   hard link to
//! temp/repo/.claude/commands/shared.md  the same physical file
//! temp/main/.git                     a manually built but structurally exact
//! temp/wt/.git                       linked worktree: gitdir file, commondir,
//!                                    and the worktree git dir backlink
//! temp/legacy/{commands,agents,output-styles,skills,workflows}
//! temp/managed/.claude/commands      the file-suggestion config source
//! ```

#[path = "../rust/tty/file_suggestions.rs"]
mod file_suggestions;
/// Structural copy of `rust/settings_sync.rs:950-1007` (`normalizeGitRemoteUrl`,
/// `src/utils/git.ts:283-327`), mounted because `markdown_config` now delegates
/// its canonical-root resolution to `rust/git_state.rs`, which imports the
/// canonical normalizer from the binary crate. Production always calls the real
/// `settings_sync` function; this fixture never asserts the shim's return value.
mod settings_sync {
    pub fn normalize_git_remote_url(url: &str) -> Option<String> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix("git@")
            && let Some((host, path)) = rest.split_once(':')
        {
            let path = path.strip_suffix(".git").unwrap_or(path);
            return Some(format!("{host}/{path}").to_ascii_lowercase());
        }
        for scheme in ["https://", "http://", "ssh://"] {
            if let Some(rest) = trimmed.strip_prefix(scheme) {
                let (authority, path) = rest.split_once('/')?;
                let host = authority.rsplit('@').next().unwrap_or(authority);
                let path = path.strip_suffix(".git").unwrap_or(path);
                let hostname = if let Some(end) = host.find("]:") {
                    &host[..end + 1]
                } else if host.starts_with('[') {
                    host
                } else {
                    host.split(':').next().unwrap_or(host)
                };
                let local_host = matches!(hostname, "127.0.0.1" | "localhost" | "[::1]");
                if local_host && let Some(proxy_path) = path.strip_prefix("git/") {
                    let segments: Vec<&str> = proxy_path.split('/').collect();
                    if segments.len() >= 3 && segments[0].contains('.') {
                        return Some(proxy_path.to_ascii_lowercase());
                    }
                    if segments.len() == 2 {
                        return Some(format!("github.com/{proxy_path}").to_ascii_lowercase());
                    }
                }
                return Some(format!("{host}/{path}").to_ascii_lowercase());
            }
        }
        None
    }
}

#[path = "../rust/git_state.rs"]
mod git_state;
#[path = "../rust/markdown_config.rs"]
mod markdown_config;

use markdown_config::{
    FrontmatterField, MarkdownRootInputs, MarkdownSource, MarkdownSourceGates,
    config_markdown_files, extract_description_from_markdown, file_identity, first_sighting,
    frontmatter_field, get_project_dirs_up_to_home_in, managed_and_user_roots,
    parse_agent_tools_from_frontmatter, parse_slash_command_tools_from_frontmatter,
    project_subdir_groups, resolve_stop_boundary_in,
};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// One temp root plus the fixture tree described in the module docs.
struct WalkTree {
    temp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    deeper: PathBuf,
}

impl WalkTree {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let repo = home.join("work").join("repo");
        let deeper = repo.join("sub").join("deeper");
        std::fs::create_dir_all(&deeper).unwrap();
        // A directory named `.git` is enough: `findGitRoot` accepts a directory
        // or a file (`src/utils/git.ts:40-48`) and canonical resolution is a
        // no-op for a normal checkout.
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("vendor/nested/pkg")).unwrap();
        std::fs::create_dir_all(repo.join("vendor/nested/.git")).unwrap();
        std::fs::create_dir_all(home.join("plain/a/b")).unwrap();
        let tree = Self {
            temp,
            home,
            repo,
            deeper,
        };

        tree.write(
            "home/.claude/commands/home-only.md",
            &command("Home command"),
        );
        tree.write(
            "home/.claude/agents/home-agent.md",
            &agent("home-agent", "Home agent"),
        );
        tree.write(
            "home/work/.claude/commands/above.md",
            &command("Above command"),
        );
        tree.write(
            "home/work/.claude/agents/above-agent.md",
            &agent("above-agent", "Above agent"),
        );

        tree.write(
            "home/work/repo/.claude/commands/repo.md",
            &command("Repo command"),
        );
        tree.write(
            "home/work/repo/.codeness/commands/repo-rust.md",
            &command("Rust generation command"),
        );
        tree.write(
            "home/work/repo/.claude/agents/repo-agent.md",
            &agent("repo-agent", "Repo agent"),
        );
        tree.write(
            "home/work/repo/.claude/commands/dup.md",
            &command("Shallow duplicate"),
        );
        tree.write(
            "home/work/repo/.claude/agents/dup-agent.md",
            &agent_with_model("dup-agent", "Shallow duplicate agent", "opus"),
        );

        tree.write(
            "home/work/repo/sub/.claude/commands/ancestor.md",
            &command("Ancestor command"),
        );
        tree.write(
            "home/work/repo/sub/.claude/agents/ancestor-agent.md",
            &agent_with_model("ancestor-agent", "Ancestor agent", "haiku"),
        );

        tree.write(
            "home/work/repo/sub/deeper/.claude/commands/deep.md",
            &command("Deep command"),
        );
        tree.write(
            "home/work/repo/sub/deeper/.claude/commands/dup.md",
            &command("Deep duplicate"),
        );
        tree.write(
            "home/work/repo/sub/deeper/.claude/agents/deep-agent.md",
            &agent("deep-agent", "Deep agent"),
        );
        tree.write(
            "home/work/repo/sub/deeper/.claude/agents/dup-agent.md",
            &agent_with_model("dup-agent", "Deep duplicate agent", "sonnet"),
        );

        tree.write(
            "home/work/repo/vendor/nested/.claude/commands/vendored.md",
            &command("Vendored command"),
        );
        tree.write(
            "home/work/repo/vendor/nested/pkg/.claude/commands/pkg.md",
            &command("Nested pkg command"),
        );

        tree.write(
            "home/plain/a/.claude/commands/plain.md",
            &command("Plain command"),
        );
        tree
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.temp.path().join(relative)
    }

    fn write(&self, relative: &str, body: &str) {
        let path = self.path(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn codeness(&self, cwd: &Path) -> Command {
        codeness(
            &self.home,
            &self.path("home/.doge"),
            &self.path("home/.codeness"),
            cwd,
        )
    }
}

fn codeness(home: &Path, legacy_home: &Path, rust_home: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for key in ["PATH", "PATHEXT", "SystemRoot", "WINDIR", "ComSpec"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let temp = home.join("Temp");
    std::fs::create_dir_all(&temp).unwrap();
    command
        .current_dir(cwd)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("APPDATA", home.join("AppData/Roaming"))
        .env("LOCALAPPDATA", home.join("AppData/Local"))
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("CLAUDE_CONFIG_DIR", legacy_home)
        .env("CODENESS_CONFIG_DIR", rust_home)
        .env("CLAUDE_CODE_DISABLE_POLICY_SKILLS", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env("NO_PROXY", "localhost,127.0.0.1,::1");
    command
}

#[derive(Debug, serde::Deserialize)]
struct CatalogCommand {
    name: String,
    description: String,
}

/// The SDK's stdin initialization returns the full catalog when `-p` is absent.
/// The control frame is the only input and EOF ends the session without a turn.
fn command_catalog(command: &mut Command) -> Vec<CatalogCommand> {
    let mut child = command
        .env("CODENESS_API_KEY", "markdown-walk-fixture")
        .args([
            "--api-format",
            "openai",
            "--model",
            "fixture",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--input-format=stream-json",
            "--output-format=stream-json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = serde_json::json!({
        "type": "control_request", "request_id": "markdown-walk", "request": {"subtype": "initialize"}
    });
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut response = stdout
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|frame| {
            frame["type"] == "control_response"
                && frame["response"]["request_id"] == request["request_id"]
        })
        .unwrap_or_else(|| panic!("missing initialize response: {stdout}"));
    assert_eq!(response["response"]["subtype"], "success", "{response}");
    serde_json::from_value(response["response"]["response"]["commands"].take())
        .expect("initialize must return command names and descriptions")
}

fn write_file(root: &Path, relative: &str, body: &str) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, body).unwrap();
    path
}

/// A linked worktree at `worktree` of the repository whose `.git` directory is
/// `git_dir`, in the exact shape `git worktree add` writes: a `gitdir:` file
/// pointing at `<git_dir>/worktrees/<name>`, a `commondir` back to `git_dir`,
/// and the worktree git dir's `gitdir` backlink. `canonical_git_root` validates
/// all three, so this is the same structure a real worktree has, without
/// spawning git.
fn write_linked_worktree(worktree: &Path, git_dir: &Path, name: &str) {
    let worktree_git_dir = git_dir.join("worktrees").join(name);
    std::fs::create_dir_all(&worktree_git_dir).unwrap();
    std::fs::create_dir_all(worktree).unwrap();
    std::fs::write(worktree_git_dir.join("commondir"), "../..\n").unwrap();
    let dot_git = worktree.join(".git");
    std::fs::write(
        &worktree_git_dir.join("gitdir"),
        format!("{}\n", dot_git.display()),
    )
    .unwrap();
    std::fs::write(
        &dot_git,
        format!("gitdir: {}\n", worktree_git_dir.display()),
    )
    .unwrap();
}

fn command(description: &str) -> String {
    format!("---\ndescription: {description}\n---\nPrompt body for {description}\n")
}

fn agent(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\nAgent body for {name}\n")
}

fn agent_with_model(name: &str, description: &str, model: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: {description}\nmodel: {model}\n---\nAgent body for {name}\n"
    )
}

fn catalog_command<'a>(commands: &'a [CatalogCommand], name: &str) -> Option<&'a CatalogCommand> {
    commands.iter().find(|command| command.name == name)
}

#[test]
fn config_directories_match_the_legacy_list() {
    // `CLAUDE_CONFIG_DIRECTORIES` (`markdownConfigLoader.ts:29-36`); `templates`
    // is behind a bundler feature flag this build does not enable.
    assert_eq!(
        markdown_config::CLAUDE_CONFIG_DIRECTORIES,
        ["commands", "agents", "output-styles", "skills", "workflows"]
    );
}

#[test]
fn project_walk_is_deepest_first_and_stops_at_the_git_root() {
    let tree = WalkTree::new();
    let dirs = get_project_dirs_up_to_home_in("commands", &tree.deeper, Some(&tree.home), None);

    assert_eq!(
        dirs,
        vec![
            tree.path("home/work/repo/sub/deeper/.claude/commands"),
            tree.path("home/work/repo/sub/.claude/commands"),
            tree.path("home/work/repo/.claude/commands"),
        ],
        "deepest first, and the git root itself is probed"
    );
    assert!(
        dirs.iter().all(|dir| dir.starts_with(&tree.repo)),
        "nothing above the repository may be probed: {dirs:?}"
    );
    assert!(
        !dirs
            .iter()
            .any(|dir| dir.starts_with(tree.home.join(".claude"))),
        "home is the user root, never a project directory: {dirs:?}"
    );

    // The port's `.codeness` generation is grouped with its ancestor, after the
    // legacy `.claude` directory of the same directory and before the parent.
    let groups = project_subdir_groups(
        &[".codeness", ".claude"],
        "commands",
        &tree.deeper,
        Some(&tree.home),
        None,
    );
    assert_eq!(groups.len(), 3, "{groups:?}");
    assert_eq!(
        groups[2],
        vec![
            tree.path("home/work/repo/.codeness/commands"),
            tree.path("home/work/repo/.claude/commands"),
        ],
        "one ancestor's generations stay together, `.codeness` first"
    );
}

#[test]
fn project_walk_never_probes_home_and_stops_there_without_a_repo() {
    let tree = WalkTree::new();
    let cwd = tree.home.join("plain/a/b");
    // `home/.claude/commands` exists in this fixture. If the walk ignored its
    // home boundary it would be returned here.
    let dirs = get_project_dirs_up_to_home_in("commands", &cwd, Some(&tree.home), None);
    assert_eq!(
        dirs,
        vec![tree.path("home/plain/a/.claude/commands")],
        "the walk must stop before home, even with no git boundary"
    );
}

#[test]
fn nested_repository_widens_the_boundary_to_the_session_root() {
    let tree = WalkTree::new();
    let nested = tree.repo.join("vendor/nested");
    // A nested repo is a different canonical repository inside the session's
    // project tree, so the boundary jumps past it to the session root
    // (`markdownConfigLoader.ts:197-216`).
    assert_eq!(
        resolve_stop_boundary_in(&nested.join("pkg"), &tree.repo),
        Some(tree.repo.clone())
    );
    let dirs = get_project_dirs_up_to_home_in(
        "commands",
        &nested.join("pkg"),
        Some(&tree.home),
        Some(&tree.repo),
    );
    assert_eq!(
        dirs,
        vec![
            nested.join("pkg/.claude/commands"),
            nested.join(".claude/commands"),
            tree.repo.join(".claude/commands"),
        ],
        "the nested repo's own root is probed, and the session root is the stop boundary"
    );

    // Inside the session's own repo the nearest `.git` is the boundary.
    assert_eq!(
        resolve_stop_boundary_in(&tree.deeper, &tree.repo),
        Some(tree.repo.clone())
    );
}

#[test]
fn tool_lists_match_the_legacy_normalizer() {
    // `parseToolListFromCLI` (`permissionSetup.ts:813-870`): commas and spaces
    // separate tools, `(...)` keeps them together.
    let scalar = frontmatter_field(
        "---\ntools: Bash(git add:*) Edit Read,Write\n---\nbody",
        "tools",
    )
    .unwrap();
    assert_eq!(
        parse_agent_tools_from_frontmatter(Some(&scalar)).unwrap(),
        ["Bash(git add:*)", "Edit", "Read", "Write"]
    );

    // A YAML block list is the other accepted shape
    // (`markdownConfigLoader.ts:88-95`).
    let block = frontmatter_field("---\ntools:\n  - Read\n  - Edit\n---\nbody", "tools").unwrap();
    assert_eq!(
        block,
        FrontmatterField::List(vec!["Read".into(), "Edit".into()])
    );
    assert_eq!(
        parse_slash_command_tools_from_frontmatter(Some(&block)),
        ["Read", "Edit"]
    );

    // Flow lists, quoted items, and parens that contain a comma.
    let flow = frontmatter_field(
        "---\nallowed-tools: [\"Bash(git add, commit:*)\", Read, Edit]\n---\nbody",
        "allowed-tools",
    )
    .unwrap();
    assert_eq!(
        parse_slash_command_tools_from_frontmatter(Some(&flow)),
        ["Bash(git add, commit:*)", "Read", "Edit"]
    );

    // `*` means all tools: `None` for an agent (all), `["*"]` for a command.
    let star = frontmatter_field("---\ntools: \"*\"\n---\nbody", "tools").unwrap();
    assert_eq!(parse_agent_tools_from_frontmatter(Some(&star)), None);
    assert_eq!(
        parse_slash_command_tools_from_frontmatter(Some(&star)),
        ["*"]
    );

    // Missing vs empty is the distinction the two consumers invert:
    // `parseAgentToolsFromFrontmatter` (`markdownConfigLoader.ts:113-126`) and
    // `parseSlashCommandToolsFromFrontmatter` (`:132-140`).
    assert_eq!(parse_agent_tools_from_frontmatter(None), None);
    assert_eq!(
        parse_slash_command_tools_from_frontmatter(None),
        Vec::<String>::new()
    );
    let empty = frontmatter_field("---\ntools:\n---\nbody", "tools").unwrap();
    assert_eq!(empty, FrontmatterField::Scalar(String::new()));
    assert_eq!(
        parse_agent_tools_from_frontmatter(Some(&empty)),
        Some(Vec::new())
    );
    let empty_list = frontmatter_field("---\ntools: []\n---\nbody", "tools").unwrap();
    assert_eq!(
        parse_agent_tools_from_frontmatter(Some(&empty_list)),
        Some(Vec::new())
    );
}

#[test]
fn descriptions_match_the_legacy_extractor() {
    // `extractDescriptionFromMarkdown` (`markdownConfigLoader.ts:52-69`).
    assert_eq!(
        extract_description_from_markdown("\n\n# Review changes\nbody", "Custom command"),
        "Review changes"
    );
    assert_eq!(
        extract_description_from_markdown("  plain first line  \nsecond", "Custom command"),
        "plain first line"
    );
    assert_eq!(
        // A marker-only line is not skipped: the regex needs `\s+(.+)` after
        // the hashes, so the trimmed line "##" is the description.
        extract_description_from_markdown("## \n\n### Real title", "Custom command"),
        "##"
    );
    assert_eq!(
        extract_description_from_markdown("### Real title", "Custom command"),
        "Real title"
    );
    assert_eq!(
        extract_description_from_markdown("   \n\t\n", "Custom item"),
        "Custom item"
    );
    let long = "x".repeat(120);
    let truncated = extract_description_from_markdown(&long, "Custom item");
    assert_eq!(truncated, format!("{}...", "x".repeat(97)));
    let exactly_100 = "y".repeat(100);
    assert_eq!(
        extract_description_from_markdown(&exactly_100, "Custom item"),
        exactly_100,
        "100 units is not truncated"
    );
}

#[test]
fn ancestor_commands_reach_the_shipped_slash_listing() {
    let tree = WalkTree::new();
    let commands = command_catalog(&mut tree.codeness(&tree.deeper));
    for (name, description) in [
        ("deep", "Deep command"),
        ("ancestor", "Ancestor command"),
        ("repo", "Repo command"),
        ("repo-rust", "Rust generation command"),
    ] {
        let command = catalog_command(&commands, name)
            .unwrap_or_else(|| panic!("/{name} is missing from the listing: {commands:?}"));
        assert_eq!(command.description, description, "/{name}");
    }

    // Name dedupe: the deepest project directory wins (legacy first-wins over
    // the most-specific-first list, `src/commands.ts:700`).
    let duplicates: Vec<_> = commands
        .iter()
        .filter(|entry| entry.name == "dup")
        .map(|entry| entry.description.as_str())
        .collect();
    assert_eq!(duplicates, ["Deep duplicate"], "{commands:?}");
    assert!(
        commands
            .iter()
            .all(|entry| entry.description != "Shallow duplicate"),
        "{commands:?}"
    );
    assert!(
        catalog_command(&commands, "above").is_none(),
        "a command above the git root leaked in: {commands:?}"
    );
    // `home/.claude/commands` is a USER root in this port (the same `~/.claude`
    // compatibility generation the agent loader reads), so it appears while the
    // user source is enabled. It is not a project directory: with the project
    // source alone it must disappear.
    assert!(
        catalog_command(&commands, "home-only").is_some(),
        "the user root is enabled by default and must load home-only: {commands:?}"
    );
    let project_only = command_catalog(
        tree.codeness(&tree.deeper)
            .args(["--setting-sources", "project"]),
    );
    assert!(
        catalog_command(&project_only, "deep").is_some(),
        "{project_only:?}"
    );
    assert!(
        catalog_command(&project_only, "home-only").is_none(),
        "--setting-sources project must withhold the user root: {project_only:?}"
    );
}

#[test]
fn ancestor_agents_reach_the_shipped_agents_listing() {
    let tree = WalkTree::new();
    let output = tree
        .codeness(&tree.deeper)
        .args(["agents", "--setting-sources", "project"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(stdout.contains("Project agents:"), "{stdout}");
    assert!(
        stdout.contains("ancestor-agent · fast tier"),
        "the ancestor agent and its frontmatter model are missing:\n{stdout}"
    );
    assert!(stdout.contains("repo-agent"), "{stdout}");
    assert!(stdout.contains("deep-agent"), "{stdout}");
    assert!(
        !stdout.contains("above-agent"),
        "an agent above the git root leaked in:\n{stdout}"
    );
    assert!(
        !stdout.contains("home-agent"),
        "--setting-sources project must not load the user root:\n{stdout}"
    );
}

// ---------------------------------------------------------------------------
// managed/user roots, file identity, worktrees, config-directory consumer
// ---------------------------------------------------------------------------

fn roots_inputs<'a>(
    subdir: &'a str,
    cwd: &'a Path,
    home: &'a Path,
    legacy_home: &'a Path,
    rust_home: &'a Path,
    managed: &'a Path,
    gates: MarkdownSourceGates,
) -> MarkdownRootInputs<'a> {
    MarkdownRootInputs {
        subdir,
        generations: &[".codeness", ".claude"],
        cwd,
        home: Some(home),
        legacy_home: Some(legacy_home),
        rust_home: Some(rust_home),
        managed_base: Some(managed),
        session_root: Some(cwd),
        gates,
    }
}

#[test]
fn managed_and_user_roots_follow_the_legacy_combine_order() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let legacy_home = temp.path().join("legacy");
    let rust_home = temp.path().join("rust");
    let managed = temp.path().join("managed");
    let repo = home.join("work/repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join(".claude/commands")).unwrap();

    let inputs = roots_inputs(
        "commands",
        &repo,
        &home,
        &legacy_home,
        &rust_home,
        &managed,
        MarkdownSourceGates::ALL,
    );
    let roots = managed_and_user_roots(&inputs);
    assert_eq!(
        roots
            .iter()
            .map(|root| (root.source, root.path.clone()))
            .collect::<Vec<_>>(),
        vec![
            // Managed is first and unconditional (`markdownConfigLoader.ts:339`).
            (
                MarkdownSource::Managed,
                managed.join(".claude").join("commands"),
            ),
            // This port's `.codeness` home wins the user tie, matching the
            // project-level generation order and `skills::skill_roots_for`.
            (MarkdownSource::User, rust_home.join("commands")),
            (
                MarkdownSource::User,
                rust_home.join(".claude").join("commands"),
            ),
            // Legacy's single authoritative user root.
            (MarkdownSource::User, legacy_home.join("commands")),
            // The home generations keep the project walk's generation order:
            // `.codeness` before `.claude`.
            (
                MarkdownSource::User,
                home.join(".codeness").join("commands"),
            ),
            (MarkdownSource::User, home.join(".claude").join("commands")),
        ]
    );

    // The project walk is appended after managed and user, and only when its
    // gate is on.
    let all = markdown_config::markdown_roots(&inputs);
    assert_eq!(
        all.last().unwrap(),
        &markdown_config::MarkdownRoot {
            path: repo.join(".claude/commands"),
            source: MarkdownSource::Project,
        }
    );
    let withheld = roots_inputs(
        "commands",
        &repo,
        &home,
        &legacy_home,
        &rust_home,
        &managed,
        MarkdownSourceGates {
            managed: true,
            user: false,
            project: false,
        },
    );
    assert_eq!(
        managed_and_user_roots(&withheld)
            .iter()
            .map(|root| root.path.clone())
            .collect::<Vec<_>>(),
        vec![managed.join(".claude").join("commands")],
        "a disabled user gate drops every user root"
    );
}

#[test]
fn file_identity_matches_hardlinks_and_separates_copies() {
    let temp = tempfile::tempdir().unwrap();
    let original = write_file(temp.path(), "a/shared.md", "same bytes");
    let link = temp.path().join("b/shared.md");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::fs::hard_link(&original, &link).unwrap();
    let copy = write_file(temp.path(), "c/copied.md", "same bytes");

    let original_id = file_identity(&original).expect("a real file has an identity");
    assert_eq!(
        file_identity(&link),
        Some(original_id.clone()),
        "a hard link is the same physical file"
    );
    assert_ne!(
        file_identity(&copy),
        Some(original_id.clone()),
        "a byte copy is a different physical file"
    );

    // Legacy's fail-open first-wins rule (`markdownConfigLoader.ts:391-407`).
    let mut seen = HashSet::new();
    assert!(first_sighting(&original, &mut seen));
    assert!(!first_sighting(&link, &mut seen));
    assert!(first_sighting(&copy, &mut seen));
}

#[test]
fn user_and_managed_command_roots_reach_the_shipped_listing() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let legacy_home = temp.path().join("legacy");
    let rust_home = temp.path().join("rust");
    let managed = temp.path().join("managed");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    write_file(
        &repo,
        ".claude/commands/project.md",
        &command("Project command"),
    );
    write_file(
        &legacy_home,
        "commands/legacy-user.md",
        &command("Legacy user command"),
    );
    write_file(
        &rust_home,
        "commands/rust-user.md",
        &command("Rust user command"),
    );
    write_file(
        &managed,
        ".claude/commands/managed.md",
        &command("Managed command"),
    );

    // `CLAUDE_CODE_MANAGED_SETTINGS_PATH` is honoured only for `USER_TYPE=ant`
    // (legacy `managedPath.ts:8-13`), and that is the only way a test can point
    // the admin-owned managed root at a temp directory.
    let fixture_cli = || {
        let mut cli = codeness(&home, &legacy_home, &rust_home, &repo);
        cli.env("USER_TYPE", "ant")
            .env("CLAUDE_CODE_MANAGED_SETTINGS_PATH", &managed);
        cli
    };
    let commands = command_catalog(&mut fixture_cli());
    for (name, description) in [
        ("project", "Project command"),
        ("legacy-user", "Legacy user command"),
        ("rust-user", "Rust user command"),
        ("managed", "Managed command"),
    ] {
        let entry = catalog_command(&commands, name)
            .unwrap_or_else(|| panic!("/{name} is missing from the listing: {commands:?}"));
        assert_eq!(entry.description, description, "/{name}");
    }
    let policy_only = command_catalog(fixture_cli().args(["--setting-sources", ""]));
    assert!(
        catalog_command(&policy_only, "managed").is_some(),
        "{policy_only:?}"
    );
    for name in ["project", "rust-user", "legacy-user"] {
        assert!(
            catalog_command(&policy_only, name).is_none(),
            "/{name}: {policy_only:?}"
        );
    }
}

#[test]
fn hardlinked_duplicate_command_loads_once_from_the_first_root() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let legacy_home = temp.path().join("legacy");
    let rust_home = temp.path().join("rust");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // The same physical file is `team:shared` through the user root and
    // `shared` through the project root; identity dedupe must keep the user
    // root's name only (managed > user > project, first wins).
    let shared = write_file(
        &legacy_home,
        "commands/team/shared.md",
        &command("Shared by identity"),
    );
    let project_copy = repo.join(".claude/commands/shared.md");
    std::fs::create_dir_all(project_copy.parent().unwrap()).unwrap();
    std::fs::hard_link(&shared, &project_copy).unwrap();
    assert_eq!(file_identity(&shared), file_identity(&project_copy));

    let commands = command_catalog(&mut codeness(&home, &legacy_home, &rust_home, &repo));
    let shared_rows: Vec<_> = commands
        .iter()
        .filter(|entry| entry.name == "team:shared")
        .map(|entry| entry.description.as_str())
        .collect();
    assert_eq!(shared_rows, ["Shared by identity"], "{commands:?}");
    assert!(
        catalog_command(&commands, "shared").is_none(),
        "the hard-linked project copy must not become a second command: {commands:?}"
    );
}

#[test]
fn hardlinked_duplicate_agent_is_listed_once() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let legacy_home = temp.path().join("legacy");
    let rust_home = temp.path().join("rust");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    let shared = write_file(
        &legacy_home,
        "agents/dup-agent.md",
        &agent("dup-agent", "Shared agent identity"),
    );
    let project_copy = repo.join(".claude/agents/dup-agent.md");
    std::fs::create_dir_all(project_copy.parent().unwrap()).unwrap();
    std::fs::hard_link(&shared, &project_copy).unwrap();

    let output = codeness(&home, &legacy_home, &rust_home, &repo)
        .arg("agents")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let occurrences = stdout.matches("dup-agent").count();
    assert_eq!(
        occurrences, 1,
        "the hard-linked agent file must be parsed once:\n{stdout}"
    );
    assert!(stdout.contains("User agents:"), "{stdout}");
}

#[test]
fn linked_worktree_reads_the_main_repository_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let main = temp.path().join("main");
    std::fs::create_dir_all(main.join(".git")).unwrap();
    write_file(
        &main,
        ".claude/commands/main-only.md",
        &command("Main fallback command"),
    );
    write_file(
        &main,
        ".codeness/commands/main-rust.md",
        &command("Main Rust fallback"),
    );
    write_file(
        &main,
        ".claude/agents/main-agent.md",
        &agent("main-agent", "Main fallback agent"),
    );

    let worktree = temp.path().join("wt");
    write_linked_worktree(&worktree, &main.join(".git"), "wt");

    // The walk stops at the worktree root, so only the fallback can reach the
    // main repository (`markdownConfigLoader.ts:307-335`). The legacy twin
    // reads only `.claude`; the port's two-generation form adds `.codeness` too.
    let dirs = get_project_dirs_up_to_home_in("commands", &worktree, Some(&home), Some(&worktree));
    assert!(
        dirs.contains(&main.join(".claude/commands")),
        "the main `.claude/commands` fallback is missing: {dirs:?}"
    );
    let port_dirs = markdown_config::project_dirs_with_subdir(
        &[".codeness", ".claude"],
        "commands",
        &worktree,
        Some(&home),
        Some(&worktree),
    );
    assert!(
        port_dirs.contains(&main.join(".codeness/commands")),
        "the main `.codeness/commands` fallback is missing: {port_dirs:?}"
    );
    assert!(
        port_dirs.contains(&main.join(".claude/commands")),
        "the main `.claude/commands` fallback is missing: {port_dirs:?}"
    );

    let fixture_cli =
        |cwd: &Path| codeness(&home, &home.join(".doge"), &home.join(".codeness"), cwd);
    let commands = command_catalog(&mut fixture_cli(&worktree));
    assert!(
        catalog_command(&commands, "main-only").is_some(),
        "{commands:?}"
    );
    assert!(
        catalog_command(&commands, "main-rust").is_some(),
        "{commands:?}"
    );

    let agents = fixture_cli(&worktree)
        .args(["agents", "--setting-sources", "project"])
        .output()
        .unwrap();
    assert!(
        agents.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&agents.stderr)
    );
    let agents_stdout = String::from_utf8_lossy(&agents.stdout);
    assert!(
        agents_stdout.contains("main-agent"),
        "the worktree fallback must also feed the agent roster:\n{agents_stdout}"
    );

    // A worktree that has its own `.claude/commands` does NOT also load the
    // main repository's copy; loading both would duplicate every command
    // (legacy `#29599`, `#28182`, `#26992`).
    let full = temp.path().join("full");
    write_linked_worktree(&full, &main.join(".git"), "full");
    write_file(
        &full,
        ".claude/commands/worktree-only.md",
        &command("Worktree command"),
    );
    let commands = command_catalog(&mut fixture_cli(&full));
    assert!(
        catalog_command(&commands, "worktree-only").is_some(),
        "{commands:?}"
    );
    assert!(
        catalog_command(&commands, "main-only").is_none(),
        "a worktree with its own commands must not duplicate the main copy: {commands:?}"
    );
}

#[test]
fn config_directories_feed_the_at_file_suggestions() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let legacy_home = temp.path().join("legacy");
    let rust_home = temp.path().join("rust");
    let managed = temp.path().join("managed");
    let project = temp.path().join("project");
    write_file(&project, "src/main.rs", "fn main() {}");

    // One file per `CLAUDE_CONFIG_DIRECTORIES` entry, all real files.
    write_file(&legacy_home, "commands/user.md", "user command");
    write_file(&legacy_home, "agents/agent.md", "agent");
    write_file(&legacy_home, "output-styles/style.md", "style");
    write_file(&legacy_home, "skills/demo/SKILL.md", "skill");
    write_file(&legacy_home, "workflows/flow.md", "workflow");
    write_file(
        &managed,
        ".claude/commands/managed-only.md",
        "managed command",
    );

    let inputs = roots_inputs(
        "commands",
        &project,
        &home,
        &legacy_home,
        &rust_home,
        &managed,
        MarkdownSourceGates::ALL,
    );
    let files = config_markdown_files(&inputs);
    for expected in [
        legacy_home.join("commands/user.md"),
        legacy_home.join("agents/agent.md"),
        legacy_home.join("output-styles/style.md"),
        legacy_home.join("skills/demo/SKILL.md"),
        legacy_home.join("workflows/flow.md"),
        managed.join(".claude/commands/managed-only.md"),
    ] {
        assert!(
            files.contains(&expected),
            "{} is missing from {files:?}",
            expected.display()
        );
    }

    // `getClaudeConfigFiles` + index merge (`fileSuggestions.ts:445-455,535-543`).
    let found = file_suggestions::candidates_with_config_roots(
        &project,
        "user.md",
        file_suggestions::MAX_SUGGESTIONS,
        &inputs,
    );
    assert!(
        found
            .iter()
            .any(|candidate| !candidate.directory && candidate.path.ends_with("commands/user.md")),
        "{found:?}"
    );
    let managed_found = file_suggestions::candidates_with_config_roots(
        &project,
        "managed-only",
        file_suggestions::MAX_SUGGESTIONS,
        &inputs,
    );
    assert!(
        managed_found
            .iter()
            .any(|candidate| candidate.path.ends_with("commands/managed-only.md")),
        "{managed_found:?}"
    );

    // Legacy's empty-query branch lists the root's own entries
    // (`fileSuggestions.ts:736-740`), so no config file appears there.
    let empty = file_suggestions::candidates_with_config_roots(
        &project,
        "",
        file_suggestions::MAX_SUGGESTIONS,
        &inputs,
    );
    assert!(
        empty
            .iter()
            .all(|candidate| !candidate.path.ends_with(".md")),
        "{empty:?}"
    );
}
