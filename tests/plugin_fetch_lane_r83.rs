//! Lane r83 / PLUGIN-FETCH — remote plugin sources are fetched, not bailed.
//!
//! ## What was measured before this lane
//!
//! `rust/plugins.rs` refused every source kind other than `directory` and
//! `file` with `plugin {name} source '{kind}' requires a fetch step that is not
//! implemented`, and `remote_plugin_sources_are_explicitly_unsupported` pinned
//! that string. That test was a pin on a **gap**, not on legacy behaviour:
//! legacy clones `github`/`url` sources
//! (`src/utils/plugins/pluginLoader.ts:645-678` → `gitClone` at `:536-643`;
//! `url` reaches the same clone at `:947-948`), installs `npm` (`:492-526`) and
//! refuses `pip` by name (`:959-960`). The lane replaced the pin with an
//! implementation and a test of the new behaviour; the unit half lives in
//! `rust/plugins.rs` and `rust/commands.rs`.
//!
//! ## The oracle used here, and what it is not
//!
//! These are **end-to-end** tests against the real `codeness` binary. A
//! `github` source can only reach github.com over the network, so the
//! successful-fetch cases use a `url` source — the only git spelling
//! `PluginSourceSchema` has (`schemas.ts:1107-1119`) — pointed at a **file://**
//! URL of a repository created inside the cargo target directory. That exercises
//! the same code path (`fetch_plugin_source` → `clone_plugin_repository`) the
//! `github` arm uses after URL synthesis; the synthesis itself is asserted by
//! unit tests in `plugins.rs`, not here.
//!
//! Nothing here touches `~/.codeness`, `~/.doge`, the network, or the real
//! `%USERPROFILE%`. Roots live under `CARGO_TARGET_TMPDIR`, because this host's
//! sandbox denies the OS temp dir for a cwd-scoped process.
//!
//! ## Git is a hard prerequisite, and its absence failures are asserted
//!
//! `git` must be on `PATH` (`/e/tools/mingit/cmd` in the bash shell,
//! `E:\app\Git\cmd` in cmd on this box). If it is missing, every success case
//! fails loudly rather than skipping — a skipped fetch test is worse than none,
//! and the "git is not on PATH" case below is the one that proves the named
//! refusal rather than an incidental clone error.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn root(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("plugin_fetch_lane_r83")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("test root");
    dir
}

/// Run the real binary with an isolated config home.
fn run(config_home: &Path, cwd: &Path, argv: &[&str], path_override: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(cwd)
        .env("CODENESS_CONFIG_DIR", config_home)
        .env("CLAUDE_CONFIG_DIR", config_home.join("legacy-absent"))
        // Inherited session env changes output shape (see the recorded session
        // env distortion); neither of these may decide a result here.
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        // The content root honours this override; a developer's shell must not.
        .env_remove("CLAUDE_CODE_PLUGIN_CACHE_DIR")
        .env_remove("CLAUDE_CODE_USE_COWORK_PLUGINS")
        .env_remove("CLAUDE_CODE_PLUGIN_USE_ZIP_CACHE")
        .env_remove("CODENESS_PLUGIN_GIT_EXE")
        .args(argv);
    if let Some(path) = path_override {
        command.env("PATH", path);
    }
    command.output().expect("the codeness binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A git repository under `directory` with one commit.
///
/// `git` is invoked with a pinned identity so the commit succeeds on a host
/// with no global git config, and with `-c protocol.file.allow=always` because
/// three of these repos are cloned back out over `file://` (git's default
/// `protocol.file.allow=user` covers a direct clone, but being explicit keeps
/// older git versions — and the `--recurse-submodules` clone this port runs —
/// from turning the fixture into a failure that looks like a code bug).
fn git(directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(directory)
        .args(["-c", "protocol.file.allow=always"])
        .args(["-c", "user.name=plugin-fetch-lane"])
        .args(["-c", "user.email=plugin-fetch@test.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} could not run ({error}); is git on PATH?"));
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        directory.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Build a repository holding `plugin.json` with `manifest_body`, plus a marker
/// file so the tree is not mistaken for an empty clone.
fn plugin_repository(directory: &Path, manifest_body: &str) -> PathBuf {
    let repo = directory.join("repo");
    fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    let manifest_dir = repo.join(".claude-plugin");
    fs::create_dir_all(&manifest_dir).expect("manifest dir");
    fs::write(
        manifest_dir.join("plugin.json"),
        format!("{{{manifest_body}}}"),
    )
    .expect("plugin manifest");
    fs::write(repo.join("README.md"), "fixture\n").expect("marker");
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "-m", "fixture"]);
    repo
}

/// `file://` URL for a local directory, spelled the way git accepts on Windows.
///
/// `Url::from_file_path` renders `file:///E:/…`, and git-for-windows cannot
/// clone that: it strips the scheme and hands the transport `/E:/…`, which no
/// drive owns (measured: exit 128 from mingit 2.51 and git 2.56 alike, with and
/// without MSYS argument conversion in play). Legacy passes the marketplace's
/// url string to git verbatim (`pluginLoader.ts:560-567`), so the fixture must
/// carry the spelling git itself accepts — two slashes, drive letter in the
/// authority slot. It still parses as a `file:` URL, which is all
/// `validateGitUrl` requires (`pluginLoader.ts:468-490`). On a POSIX host the
/// same construction yields the ordinary three-slash form, because the drive
/// part is the leading `/` of an absolute path.
fn file_url(path: &Path) -> String {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let text = canonical.to_string_lossy();
    // `\\?\E:\dir\repo` (what canonicalize returns) or `E:\dir\repo`, or a
    // plain `/dir/repo` on POSIX; forward slashes are what git's transport
    // wants either way.
    let drive_path = text.trim_start_matches(r"\\?\").replace('\\', "/");
    let url = format!("file://{drive_path}");
    // Keep the fixture's own invariant honest: the string must still be a file
    // URL, or the success cases below would test validateGitUrl's refusal
    // instead of the clone.
    reqwest::Url::parse(&url).expect("the fixture URL parses as a file URL");
    url
}

/// Write a marketplace whose single plugin entry carries `source`.
fn marketplace_with_source(directory: &Path, source: &serde_json::Value) -> PathBuf {
    let marketplace = directory.join("marketplace");
    fs::create_dir_all(marketplace.join(".claude-plugin")).expect("marketplace dir");
    let document = serde_json::json!({
        "name": "tools",
        "owner": {"name": "fixture"},
        "metadata": {"description": "lane r83 fixture"},
        "plugins": [{
            "name": "demo",
            "source": source,
            "strict": true,
        }],
    });
    fs::write(
        marketplace.join(".claude-plugin/marketplace.json"),
        serde_json::to_string_pretty(&document).expect("serialize marketplace"),
    )
    .expect("marketplace document");
    marketplace
}

/// Register `marketplace` under the isolated config home.
fn add_marketplace(config_home: &Path, cwd: &Path, marketplace: &Path) {
    let output = run(
        config_home,
        cwd,
        &[
            "plugin",
            "marketplace",
            "add",
            marketplace.to_str().expect("utf-8 path"),
        ],
        None,
    );
    assert!(
        output.status.success(),
        "marketplace add failed: stdout={} stderr={}",
        stdout(&output),
        stderr(&output)
    );
}

/// The versioned cache directories under `{config}/plugins/cache/<m>/<p>/`.
fn cached_versions(config_home: &Path, marketplace: &str, plugin: &str) -> Vec<PathBuf> {
    let family = config_home
        .join("plugins/cache")
        .join(marketplace)
        .join(plugin);
    let Ok(entries) = fs::read_dir(&family) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

/// Scratch directories the fetch step creates; none may survive.
fn fetch_scratch(config_home: &Path) -> Vec<PathBuf> {
    let cache = config_home.join("plugins/cache");
    let Ok(entries) = fs::read_dir(cache) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".fetch-"))
        })
        .collect()
}

fn installed_plugins(config_home: &Path) -> serde_json::Value {
    let path = config_home.join("plugins/installed_plugins.json");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("no installed_plugins.json at {}: {error}", path.display()));
    serde_json::from_str(&text).expect("installed_plugins.json is JSON")
}

// ---------------------------------------------------------------------------
// success
// ---------------------------------------------------------------------------

/// A `url` source pointing at a local repository installs: the clone happens,
/// the manifest is validated, the tree lands in the versioned cache, the id is
/// recorded, and the fetch scratch is removed.
#[test]
fn a_url_source_installs_from_a_local_repository() {
    let dir = root("git_success");
    let repo = plugin_repository(&dir, r#""name":"demo","version":"1.4.2""#);
    let marketplace = marketplace_with_source(
        &dir,
        &serde_json::json!({"source": "url", "url": file_url(&repo)}),
    );
    let config_home = dir.join("config");
    add_marketplace(&config_home, &dir, &marketplace);

    let output = run(
        &config_home,
        &dir,
        &["plugin", "install", "demo@tools"],
        None,
    );
    assert!(
        output.status.success(),
        "install failed: stdout={} stderr={}",
        stdout(&output),
        stderr(&output)
    );
    assert!(
        stdout(&output).contains("Successfully installed plugin: demo@tools"),
        "{}",
        stdout(&output)
    );

    let versions = cached_versions(&config_home, "tools", "demo");
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert_eq!(
        versions[0].file_name().and_then(|name| name.to_str()),
        Some("1.4.2")
    );
    // The plugin's own files are in the cache — this is the clone's content,
    // not an empty staging directory that happens to be named correctly.
    assert!(versions[0].join(".claude-plugin/plugin.json").is_file());
    assert!(versions[0].join("README.md").is_file());
    // `.git` must not ride along: legacy removes it from the cached tree
    // (`pluginInstallationHelpers.ts:328-331`).
    assert!(
        !versions[0].join(".git").exists(),
        "the clone's .git must not be copied into the cache"
    );

    let installed = installed_plugins(&config_home);
    let entry = &installed["plugins"]["demo@tools"][0];
    assert_eq!(entry["version"], serde_json::json!("1.4.2"));
    // The record must point at the tree that was actually written, spelled
    // either way the platform's separator can be written.
    let recorded = PathBuf::from(entry["installPath"].as_str().expect("installPath"));
    assert_eq!(
        recorded.canonicalize().unwrap_or(recorded),
        versions[0]
            .canonicalize()
            .unwrap_or_else(|_| versions[0].clone())
    );

    assert!(
        fetch_scratch(&config_home).is_empty(),
        "fetch scratch survived the install: {:?}",
        fetch_scratch(&config_home)
    );
}

/// A repository whose `plugin.json` names no version gets its short commit SHA,
/// which is `calculatePluginVersion` step 3/4 (`pluginVersioning.ts:64-97`) and
/// is recorded as `gitCommitSha` the way legacy records it.
#[test]
fn a_versionless_repository_uses_the_short_git_sha() {
    let dir = root("git_sha_version");
    let repo = plugin_repository(&dir, r#""name":"demo""#);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let marketplace = marketplace_with_source(
        &dir,
        &serde_json::json!({"source": "url", "url": file_url(&repo)}),
    );
    let config_home = dir.join("config");
    add_marketplace(&config_home, &dir, &marketplace);

    let output = run(
        &config_home,
        &dir,
        &["plugin", "install", "demo@tools"],
        None,
    );
    assert!(
        output.status.success(),
        "install failed: stdout={} stderr={}",
        stdout(&output),
        stderr(&output)
    );
    let short: String = head.chars().take(12).collect();
    let versions = cached_versions(&config_home, "tools", "demo");
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert_eq!(
        versions[0].file_name().and_then(|name| name.to_str()),
        Some(short.as_str()),
        "expected the 12-character commit SHA as the version"
    );
    let installed = installed_plugins(&config_home);
    assert_eq!(
        installed["plugins"]["demo@tools"][0]["gitCommitSha"],
        serde_json::json!(head)
    );
}

/// `ref` selects the branch the clone checks out (`gitClone`'s `--branch`).
#[test]
fn a_ref_selects_the_branch_to_install() {
    let dir = root("git_ref");
    let repo = plugin_repository(&dir, r#""name":"demo","version":"2.0.0""#);
    git(&repo, &["branch", "release"]);
    // Diverge the default branch so a wrong checkout is observable.
    fs::write(repo.join("marker.txt"), "main-only\n").expect("marker");
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "-m", "main diverges"]);

    let marketplace = marketplace_with_source(
        &dir,
        &serde_json::json!({"source": "url", "url": file_url(&repo), "ref": "release"}),
    );
    let config_home = dir.join("config");
    add_marketplace(&config_home, &dir, &marketplace);

    let output = run(
        &config_home,
        &dir,
        &["plugin", "install", "demo@tools"],
        None,
    );
    assert!(
        output.status.success(),
        "install failed: stdout={} stderr={}",
        stdout(&output),
        stderr(&output)
    );
    let versions = cached_versions(&config_home, "tools", "demo");
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert!(
        !versions[0].join("marker.txt").exists(),
        "the clone did not check out the requested ref"
    );
}

// ---------------------------------------------------------------------------
// failures: each one a named error, and no residue
// ---------------------------------------------------------------------------

/// A ref that does not exist fails the clone. Legacy's clone failure is
/// `Failed to clone repository: ${stderr}` (`pluginLoader.ts:558-566`).
#[test]
fn a_missing_ref_fails_with_the_clone_error_and_leaves_no_cache_entry() {
    let dir = root("git_bad_ref");
    let repo = plugin_repository(&dir, r#""name":"demo","version":"1.0.0""#);
    let marketplace = marketplace_with_source(
        &dir,
        &serde_json::json!({
            "source": "url",
            "url": file_url(&repo),
            "ref": "no-such-branch",
        }),
    );
    let config_home = dir.join("config");
    add_marketplace(&config_home, &dir, &marketplace);

    let output = run(
        &config_home,
        &dir,
        &["plugin", "install", "demo@tools"],
        None,
    );
    assert!(!output.status.success(), "a bad ref must fail the install");
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("Failed to clone repository"),
        "expected the clone failure, got: {text}"
    );
    assert!(
        text.contains("no-such-branch"),
        "the failure should name the ref git could not find: {text}"
    );
    assert!(
        cached_versions(&config_home, "tools", "demo").is_empty(),
        "a failed fetch must not leave a cache entry"
    );
    assert!(
        fetch_scratch(&config_home).is_empty(),
        "a failed clone left its scratch directory behind: {:?}",
        fetch_scratch(&config_home)
    );
}

/// A repository with no plugin manifest is not a plugin. The refusal happens
/// before the tree reaches the cache.
#[test]
fn a_repository_without_a_plugin_manifest_is_refused() {
    let dir = root("git_no_manifest");
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    fs::write(repo.join("README.md"), "not a plugin\n").expect("marker");
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "-m", "no manifest"]);

    let marketplace = marketplace_with_source(
        &dir,
        &serde_json::json!({"source": "url", "url": file_url(&repo)}),
    );
    let config_home = dir.join("config");
    add_marketplace(&config_home, &dir, &marketplace);

    let output = run(
        &config_home,
        &dir,
        &["plugin", "install", "demo@tools"],
        None,
    );
    assert!(!output.status.success(), "a manifest-less repo must fail");
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("does not contain a plugin manifest"),
        "expected the manifest refusal, got: {text}"
    );
    assert!(cached_versions(&config_home, "tools", "demo").is_empty());
    assert!(
        fetch_scratch(&config_home).is_empty(),
        "a refused clone left its scratch directory behind: {:?}",
        fetch_scratch(&config_home)
    );
}

/// With no git on `PATH`, the install fails with the availability message —
/// not a spawn error, not a panic, and not a silent success.
#[test]
fn git_missing_from_path_is_a_named_failure() {
    let dir = root("git_absent");
    let repo = plugin_repository(&dir, r#""name":"demo","version":"1.0.0""#);
    let marketplace = marketplace_with_source(
        &dir,
        &serde_json::json!({"source": "url", "url": file_url(&repo)}),
    );
    let config_home = dir.join("config");
    add_marketplace(&config_home, &dir, &marketplace);

    // An empty directory as the whole PATH: `command_on_path("git")` is false
    // and the binary still runs, because it was spawned by absolute path.
    let empty_path = dir.join("empty-path");
    fs::create_dir_all(&empty_path).expect("empty path dir");
    let output = run(
        &config_home,
        &dir,
        &["plugin", "install", "demo@tools"],
        Some(&empty_path),
    );
    assert!(
        !output.status.success(),
        "a missing git must fail the install"
    );
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("not found on PATH"),
        "expected the git-availability message, got: {text}"
    );
    assert!(
        text.contains("git is required to fetch github/url plugin sources"),
        "{text}"
    );
    assert!(cached_versions(&config_home, "tools", "demo").is_empty());
}

/// `git` is **not** a `PluginSourceSchema` arm. Legacy's only git spelling under
/// that union is `url` (`schemas.ts:1107-1119`; `pluginLoader.ts:948` is the
/// `url` arm of `cachePlugin`'s switch), so an entry using `git` is the union's
/// own `Invalid input` at the source path — the same refusal `directory` and
/// `file` get — and the marketplace is never registered.
#[test]
fn a_git_source_is_rejected_by_the_plugin_source_schema() {
    let dir = root("git_rejected");
    let marketplace = marketplace_with_source(
        &dir,
        &serde_json::json!({"source": "git", "url": "https://example.test/demo.git"}),
    );
    let config_home = dir.join("config");

    let output = run(
        &config_home,
        &dir,
        &[
            "plugin",
            "marketplace",
            "add",
            marketplace.to_str().expect("utf-8 path"),
        ],
        None,
    );
    assert!(
        !output.status.success(),
        "a `git` source must be rejected: stdout={} stderr={}",
        stdout(&output),
        stderr(&output)
    );
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("plugins.0.source: Invalid input"),
        "expected the schema union's own refusal, got: {text}"
    );
    let registered =
        fs::read_to_string(config_home.join("plugins/known_marketplaces.json")).unwrap_or_default();
    assert!(
        !registered.contains("tools"),
        "a marketplace the schema rejected must not be registered: {registered}"
    );
    assert!(cached_versions(&config_home, "tools", "demo").is_empty());
}

/// `pip` stays a named bail — legacy's own state (`pluginLoader.ts:959-960`).
/// This is asserted so the refusal cannot silently turn into an empty install.
#[test]
fn a_pip_source_keeps_the_legacy_named_refusal() {
    let dir = root("pip_named_bail");
    let marketplace = marketplace_with_source(
        &dir,
        &serde_json::json!({"source": "pip", "package": "some-plugin"}),
    );
    let config_home = dir.join("config");
    add_marketplace(&config_home, &dir, &marketplace);

    let output = run(
        &config_home,
        &dir,
        &["plugin", "install", "demo@tools"],
        None,
    );
    assert!(!output.status.success());
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("Python package plugins are not yet supported"),
        "expected legacy's pip text, got: {text}"
    );
    assert!(cached_versions(&config_home, "tools", "demo").is_empty());
}
