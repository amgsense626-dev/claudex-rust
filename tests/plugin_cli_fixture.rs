//! W2 / plugin lane — `plugin update` and the `--scope` verbs, black-box.
//!
//! Every case runs the real `codeness` binary against a temporary config home,
//! a temporary working directory and a local `directory` marketplace. Nothing
//! reads `~/.codeness`, `~/.doge`, `%USERPROFILE%` or the network: `HOME`,
//! `USERPROFILE`, `CODENESS_CONFIG_DIR` and `CLAUDE_CONFIG_DIR` are all pinned
//! under `CARGO_TARGET_TMPDIR`, and the marketplace source is a directory the
//! test wrote.
//!
//! The expectations are legacy's, not the port's:
//!
//! * scope validation text and order come from
//!   `src/cli/handlers/plugins.ts:667-721` (install/uninstall),
//!   `:739-843` (enable/disable) and `:845-878` (update);
//! * the update wrapper text and success/up-to-date lines come from
//!   `src/services/plugins/pluginCliCommands.ts:293-343` and
//!   `src/services/plugins/pluginOperations.ts:851-1070`;
//! * every success line is legacy's `✔ ` tick on the operation's message —
//!   install first prints `Installing plugin "<id>"...`
//!   (`pluginCliCommands.ts:109-118`), uninstall `:166`, enable `:207`,
//!   disable `:248`, `disable --all` `:284`, update `:315`;
//! * the message bodies (bare name + unconditional ` (scope: …)` for
//!   uninstall/enable/disable — `--keep-data` included, since the flag only
//!   skips the data-directory delete — and the resolved `pluginId` for
//!   install) come from `pluginOperations.ts:413`, `:551` and `:741`; the
//!   `disable --all` count, partial-failure text and its managed-scope
//!   membership from `:784-812` + `pluginStartupCheck.ts:96-163`;
//! * install appends `formatDependencyCountSuffix`'s ` (+ N dependency|
//!   dependencies)` and uninstall/disable append
//!   `formatReverseDependentsSuffix`'s ` — warning: required by …`
//!   (`dependencyResolver.ts:289-305`, composed at `pluginOperations.ts:413`,
//!   `:551`, `:741`);
//! * project/local settings files and `projectPath` identity come from
//!   `src/utils/plugins/pluginIdentifier.ts:104-112` and
//!   `src/services/plugins/pluginOperations.ts:114-116`.

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

use serde_json::{Value, json};

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    legacy_home: PathBuf,
    project: PathBuf,
    marketplace: PathBuf,
}

impl Fixture {
    fn new(name: &str, version: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("plugin_cli_fixture")
            .join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("fixture root");
        let home = root.join("config-home");
        fs::create_dir_all(home.join("plugins")).expect("config home");
        let project = root.join("project");
        fs::create_dir_all(&project).expect("project dir");
        let marketplace = root.join("marketplace");
        fs::create_dir_all(&marketplace).expect("marketplace dir");
        let legacy_home = root.join("legacy-home");
        let fixture = Self {
            root,
            home,
            legacy_home,
            project,
            marketplace,
        };
        fixture.write_version(version);
        fixture
    }

    /// Add or rewrite a plugin in the local marketplace, with its manifest
    /// dependency list mirrored on the marketplace entry.
    ///
    /// Install reads dependencies from the entry, not the cached manifest
    /// (`PluginMarketplaceEntrySchema` is `PluginManifestSchema().partial()`,
    /// `schemas.ts:1254-1284`; `install_local_plugin` walks
    /// `plugin.dependencies`), so both copies must carry them.
    fn add_marketplace_plugin(&self, name: &str, version: &str, dependencies: &[&str]) {
        let plugin_dir = self.marketplace.join(name).join(".claude-plugin");
        fs::create_dir_all(&plugin_dir).expect("plugin manifest dir");
        let mut manifest = json!({"name": name, "version": version});
        if !dependencies.is_empty() {
            manifest["dependencies"] = json!(dependencies);
        }
        fs::write(plugin_dir.join("plugin.json"), manifest.to_string()).expect("plugin manifest");

        let marketplace_path = self.marketplace.join(".claude-plugin/marketplace.json");
        let mut marketplace: Value =
            serde_json::from_slice(&fs::read(&marketplace_path).expect("marketplace manifest"))
                .expect("marketplace json");
        let mut entry = json!({"name": name, "source": format!("./{name}"), "version": version});
        if !dependencies.is_empty() {
            entry["dependencies"] = json!(dependencies);
        }
        let plugins = marketplace["plugins"]
            .as_array_mut()
            .expect("marketplace plugins array");
        plugins.retain(|plugin| plugin.get("name").and_then(Value::as_str) != Some(name));
        plugins.push(entry);
        fs::write(&marketplace_path, marketplace.to_string()).expect("marketplace manifest");
    }

    /// Rewrite both manifests so the next `plugin update` sees a new version.
    fn write_version(&self, version: &str) {
        let plugin_dir = self.marketplace.join("demo").join(".claude-plugin");
        fs::create_dir_all(&plugin_dir).expect("plugin manifest dir");
        fs::write(
            plugin_dir.join("plugin.json"),
            json!({"name": "demo", "version": version}).to_string(),
        )
        .expect("plugin manifest");
        let marketplace_dir = self.marketplace.join(".claude-plugin");
        fs::create_dir_all(&marketplace_dir).expect("marketplace manifest dir");
        fs::write(
            marketplace_dir.join("marketplace.json"),
            json!({
                "name": "tools",
                "owner": {"name": "fixture"},
                "plugins": [{"name": "demo", "source": "./demo", "version": version}]
            })
            .to_string(),
        )
        .expect("marketplace manifest");
        // Written with serde so a Windows path's backslashes stay valid JSON.
        let known = json!({
            "tools": {
                "source": {"source": "directory", "path": self.marketplace},
                "installLocation": self.marketplace
            }
        });
        fs::write(
            self.home.join("plugins").join("known_marketplaces.json"),
            known.to_string(),
        )
        .expect("known marketplaces");
    }

    fn run(&self, argv: &[&str]) -> Output {
        self.run_with_env(argv, &[])
    }

    /// Same, plus environment the case needs on top of the pinned base
    /// (`USER_TYPE` and `CLAUDE_CODE_MANAGED_SETTINGS_PATH` are the only
    /// inputs a test cannot express as a file under the fixture root).
    fn run_with_env(&self, argv: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
        command
            .current_dir(&self.project)
            .env("CODENESS_CONFIG_DIR", &self.home)
            .env("CLAUDE_CONFIG_DIR", &self.legacy_home)
            .env("HOME", &self.root)
            .env("USERPROFILE", &self.root)
            .env_remove("CLAUDE_CODE_USE_COWORK_PLUGINS")
            .env_remove("CLAUDE_CODE_PLUGIN_USE_ZIP_CACHE")
            .env_remove("CLAUDE_CODE_PLUGIN_CACHE_DIR")
            .env_remove("CODENESS_PLUGIN_GIT_EXE")
            .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
            .env_remove("NODE_ENV")
            .args(argv);
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.output().expect("the codeness binary runs")
    }

    /// Write the managed-settings file the policy chain reads when the run sets
    /// `USER_TYPE=ant` and points `CLAUDE_CODE_MANAGED_SETTINGS_PATH` here
    /// (`config.rs:2953-2971`; the override is ant-only, so a managed policy
    /// cannot be expressed any other way in a test).
    fn write_managed_settings(&self, settings: &Value) -> ManagedSettings<'_> {
        let dir = self.root.join("managed");
        fs::create_dir_all(&dir).expect("managed settings dir");
        let file = dir.join("managed-settings.json");
        fs::write(&file, settings.to_string()).expect("managed settings");
        ManagedSettings {
            fixture: self,
            dir,
            file,
        }
    }

    fn install(&self, args: &[&str]) -> Output {
        let mut argv = vec!["plugin", "install", "demo@tools"];
        argv.extend_from_slice(args);
        self.run(&argv)
    }

    fn installed_state(&self) -> Value {
        let path = self.home.join("plugins").join("installed_plugins.json");
        serde_json::from_slice(&fs::read(path).expect("installed_plugins.json")).expect("json")
    }

    fn settings(&self, relative: &str) -> Value {
        serde_json::from_slice(&fs::read(self.project.join(relative)).expect("settings file"))
            .expect("settings json")
    }

    fn config(&self) -> Value {
        let path = self.home.join("config.json");
        if !path.is_file() {
            return Value::Null;
        }
        serde_json::from_slice(&fs::read(path).expect("config.json")).expect("config json")
    }

    fn cache_dir(&self, version: &str) -> PathBuf {
        self.home
            .join("plugins")
            .join("cache")
            .join("tools")
            .join("demo")
            .join(version)
    }
}

/// A managed-settings document plus the two environment variables that make the
/// policy chain read it. `run` is [`Fixture::run`] with those variables added,
/// so a managed-policy case never has to spell them out.
struct ManagedSettings<'a> {
    fixture: &'a Fixture,
    dir: PathBuf,
    file: PathBuf,
}

impl ManagedSettings<'_> {
    fn run(&self, argv: &[&str]) -> Output {
        let dir = self.dir.to_str().expect("utf-8 managed settings path");
        self.fixture.run_with_env(
            argv,
            &[
                ("USER_TYPE", "ant"),
                ("CLAUDE_CODE_MANAGED_SETTINGS_PATH", dir),
            ],
        )
    }

    fn contents(&self) -> Value {
        serde_json::from_slice(&fs::read(&self.file).expect("managed settings"))
            .expect("managed settings json")
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "expected rc 0; stderr={:?}",
        stderr(output)
    );
}

/// `plugin update <id>` with no new version: legacy's two lines, rc 0.
#[test]
fn update_reports_already_latest_with_legacy_text() {
    let fixture = Fixture::new("update_latest", "1.0.0");
    assert_success(&fixture.install(&[]));

    let output = fixture.run(&["plugin", "update", "demo@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        concat!(
            "Checking for updates for plugin \"demo@tools\" at user scope\u{2026}\n",
            "\u{2714} demo is already at the latest version (1.0.0).\n"
        ),
        "stderr={:?}",
        stderr(&output)
    );
}

/// A marketplace that no longer lists the plugin: legacy's wrapped failure.
#[test]
fn update_missing_plugin_prints_legacy_wrapper() {
    let fixture = Fixture::new("update_missing", "1.0.0");
    let output = fixture.run(&["plugin", "update", "missing@tools"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "\u{2718} Failed to update plugin \"missing@tools\": Plugin \"missing\" not found\n"
    );
    assert_eq!(
        stdout(&output),
        "Checking for updates for plugin \"missing@tools\" at user scope\u{2026}\n"
    );
}

/// A plugin that resolves but has no installation record: legacy's second
/// update guard (`pluginOperations.ts:876-888`).
#[test]
fn update_uninstalled_plugin_reports_not_installed() {
    let fixture = Fixture::new("update_uninstalled", "1.0.0");
    let output = fixture.run(&["plugin", "update", "demo@tools"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "\u{2718} Failed to update plugin \"demo@tools\": Plugin \"demo\" is not installed\n"
    );
}

/// `VALID_UPDATE_SCOPES` error is printed raw (legacy `cliError`), not wrapped.
#[test]
fn update_rejects_invalid_scope_with_legacy_text() {
    let fixture = Fixture::new("update_invalid_scope", "1.0.0");
    assert_success(&fixture.install(&[]));
    let output = fixture.run(&["plugin", "update", "demo@tools", "--scope", "team"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Invalid scope \"team\". Valid scopes: user, project, local, managed\n"
    );
    assert!(stdout(&output).is_empty(), "{:?}", stdout(&output));
}

/// install's error string is the unquoted, period-terminated one.
#[test]
fn install_rejects_invalid_scope_with_legacy_text() {
    let fixture = Fixture::new("install_invalid_scope", "1.0.0");
    let output = fixture.install(&["--scope", "team"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Invalid scope: team. Must be one of: user, project, local.\n"
    );
    assert!(stdout(&output).is_empty(), "{:?}", stdout(&output));
}

/// install/uninstall compare `--cowork` before scope validity; update and
/// enable/disable validate the scope first. Every path ends in the same
/// sentence with rc 1.
#[test]
fn cowork_conflicts_with_non_user_scope() {
    let fixture = Fixture::new("cowork_conflict", "1.0.0");
    for argv in [
        vec![
            "plugin",
            "install",
            "demo@tools",
            "--cowork",
            "--scope",
            "project",
        ],
        vec![
            "plugin",
            "update",
            "demo@tools",
            "--scope",
            "project",
            "--cowork",
        ],
        vec![
            "plugin",
            "disable",
            "demo@tools",
            "--scope",
            "local",
            "--cowork",
        ],
    ] {
        let output = fixture.run(&argv);
        assert_eq!(output.status.code(), Some(1), "{argv:?}");
        assert_eq!(
            stderr(&output),
            "--cowork can only be used with user scope\n",
            "{argv:?}"
        );
    }
    // install's order (cowork first) means an invalid scope plus --cowork
    // reports the cowork conflict, while update reports the invalid scope.
    let install = fixture.install(&["--cowork", "--scope", "bogus"]);
    assert_eq!(
        stderr(&install),
        "--cowork can only be used with user scope\n"
    );
    let update = fixture.run(&[
        "plugin",
        "update",
        "demo@tools",
        "--cowork",
        "--scope",
        "bogus",
    ]);
    assert_eq!(
        stderr(&update),
        "Invalid scope \"bogus\". Valid scopes: user, project, local, managed\n"
    );
}

/// enable/disable use their own scope sentence: quoted value, `Valid scopes:`,
/// and no `managed`.
#[test]
fn disable_rejects_invalid_scope_with_toggle_text() {
    let fixture = Fixture::new("disable_invalid_scope", "1.0.0");
    let output = fixture.run(&["plugin", "disable", "demo@tools", "--scope", "team"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Invalid scope \"team\". Valid scopes: user, project, local\n"
    );
}

/// install's wrapper: the prelude, then the ticked line. The body is the
/// resolved `pluginId` and the scope suffix appears even for `user`
/// (`pluginCliCommands.ts:109-118`, `pluginOperations.ts:413`).
#[test]
fn install_user_scope_prints_prelude_tick_and_scope() {
    let fixture = Fixture::new("install_user_text", "1.0.0");
    let output = fixture.install(&[]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        concat!(
            "Installing plugin \"demo@tools\"...\n",
            "\u{2714} Successfully installed plugin: demo@tools (scope: user)\n"
        )
    );
}

/// The prelude belongs before the operation, not after its result: legacy
/// prints it before `installPluginOp` (`pluginCliCommands.ts:112-118`), so a
/// failing install must still show it. The marketplace here resolves but does
/// not list `missing`, so the failure happens inside the install work.
#[test]
fn install_failure_still_prints_the_prelude() {
    let fixture = Fixture::new("install_missing_plugin", "1.0.0");
    let output = fixture.run(&["plugin", "install", "missing@tools"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "Installing plugin \"missing@tools\"...\n");
    assert!(
        stderr(&output).starts_with("\u{2718} Failed to install plugin \"missing@tools\": "),
        "stderr={:?}",
        stderr(&output)
    );
}

/// `--scope project` writes the project settings file and keys the install
/// record by the working directory — and does not touch the user enable map.
#[test]
fn install_project_scope_writes_project_settings_and_record() {
    let fixture = Fixture::new("install_project", "1.0.0");
    let output = fixture.install(&["--scope", "project"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        concat!(
            "Installing plugin \"demo@tools\"...\n",
            "\u{2714} Successfully installed plugin: demo@tools (scope: project)\n"
        )
    );

    let settings = fixture.settings(".claude/settings.json");
    assert_eq!(settings["enabledPlugins"]["demo@tools"], true);
    assert_eq!(
        fixture.config().get("enabledPlugins"),
        None,
        "project scope must not write the user enable map"
    );

    let state = fixture.installed_state();
    let entry = &state["plugins"]["demo@tools"][0];
    assert_eq!(entry["scope"], "project");
    assert_eq!(
        entry["projectPath"].as_str().map(PathBuf::from),
        Some(fixture.project.clone())
    );
    assert_eq!(
        entry["installPath"].as_str().map(PathBuf::from),
        Some(fixture.cache_dir("1.0.0"))
    );
}

/// `--scope local` writes `settings.local.json`, not the shared project file.
#[test]
fn install_local_scope_writes_local_settings() {
    let fixture = Fixture::new("install_local", "1.0.0");
    assert_success(&fixture.install(&["--scope", "local"]));
    let settings = fixture.settings(".claude/settings.local.json");
    assert_eq!(settings["enabledPlugins"]["demo@tools"], true);
    let state = fixture.installed_state();
    assert_eq!(state["plugins"]["demo@tools"][0]["scope"], "local");
}

/// The same id can be installed at two scopes; each keeps its own record.
#[test]
fn install_can_record_the_same_id_at_two_scopes() {
    let fixture = Fixture::new("install_two_scopes", "1.0.0");
    assert_success(&fixture.install(&[]));
    let output = fixture.install(&["--scope", "project"]);
    assert_success(&output);

    let state = fixture.installed_state();
    let entries = state["plugins"]["demo@tools"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{entries:?}");
    let mut scopes: Vec<_> = entries
        .iter()
        .map(|entry| entry["scope"].as_str().unwrap())
        .collect();
    scopes.sort();
    assert_eq!(scopes, ["project", "user"]);
    assert_eq!(
        fixture.settings(".claude/settings.json")["enabledPlugins"]["demo@tools"],
        true
    );
    assert_eq!(fixture.config()["enabledPlugins"]["demo@tools"], true);
}

/// disable auto-detects project scope when `--scope` is omitted and writes the
/// project file; the confirmation names the scope it chose.
#[test]
fn disable_auto_detects_project_scope() {
    let fixture = Fixture::new("disable_project", "1.0.0");
    assert_success(&fixture.install(&["--scope", "project"]));
    let output = fixture.run(&["plugin", "disable", "demo@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully disabled plugin: demo (scope: project)\n"
    );
    assert_eq!(
        fixture.settings(".claude/settings.json")["enabledPlugins"]["demo@tools"],
        false
    );
    assert_eq!(
        fixture.config().get("enabledPlugins"),
        None,
        "auto-detection must not write the user map"
    );
}

/// A lower-precedence explicit scope is refused with legacy's hint.
#[test]
fn disable_with_lower_scope_reports_the_installed_scope() {
    let fixture = Fixture::new("disable_cross_scope", "1.0.0");
    assert_success(&fixture.install(&["--scope", "project"]));
    let output = fixture.run(&["plugin", "disable", "demo@tools", "--scope", "user"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "\u{2718} Failed to disable plugin \"demo@tools\": Plugin \"demo@tools\" is installed at project scope, not user. Use --scope project or omit --scope to auto-detect.\n"
    );
}

/// `disable --all` disables each id in the most specific scope that mentions it
/// (`getPluginEditableScopes` + `setPluginEnabledOp`, `pluginStartupCheck.ts:96-159`,
/// `pluginOperations.ts:770-800`). A user-scope `true` masked by a project-scope
/// `true` therefore stays on disk: project false wins the merge, and legacy
/// never rewrites the lower-precedence entry.
#[test]
fn disable_all_covers_project_and_user_scopes() {
    let fixture = Fixture::new("disable_all", "1.0.0");
    assert_success(&fixture.install(&[]));
    assert_success(&fixture.install(&["--scope", "project"]));
    let output = fixture.run(&["plugin", "disable", "--all"]);
    assert_success(&output);
    assert_eq!(stdout(&output), "\u{2714} Disabled 1 plugin\n");
    assert_eq!(
        fixture.settings(".claude/settings.json")["enabledPlugins"]["demo@tools"],
        false,
        "the most specific scope is disabled"
    );
    assert_eq!(
        fixture.config()["enabledPlugins"]["demo@tools"],
        true,
        "the masked user-scope entry is not rewritten"
    );
}

/// `disable --all` with nothing enabled is still rc 0 and says so instead of
/// claiming a disable happened (`pluginOperations.ts:784-788`).
#[test]
fn disable_all_reports_nothing_to_disable() {
    let fixture = Fixture::new("disable_all_empty", "1.0.0");
    let output = fixture.run(&["plugin", "disable", "--all"]);
    assert_success(&output);
    assert_eq!(stdout(&output), "\u{2714} No enabled plugins to disable\n");
}

/// A managed (policy) plugin is part of `--all`: `getPluginEditableScopes`
/// processes `policySettings` before the editable scopes
/// (`pluginStartupCheck.ts:112-152`), and legacy then hands the id to
/// `setPluginEnabledOp` like any other, so it counts towards the total
/// (`pluginOperations.ts:770-812`). The write for a policy-owned id lands at
/// user scope: that is where the op's scope auto-detection falls back for a
/// full id no editable scope mentions (`pluginOperations.ts:637-647`).
#[test]
fn disable_all_includes_a_managed_policy_plugin() {
    let fixture = Fixture::new("disable_all_managed", "1.0.0");
    assert_success(&fixture.install(&[]));
    let managed = fixture.write_managed_settings(&json!({
        "enabledPlugins": {"partner@tools": true}
    }));

    let output = managed.run(&["plugin", "disable", "--all"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Disabled 2 plugins\n",
        "the policy-enabled id and the user-scope id both count"
    );
    assert_eq!(
        fixture.config()["enabledPlugins"]["partner@tools"],
        false,
        "the policy-enabled id is written off at user scope"
    );
    assert_eq!(
        fixture.config()["enabledPlugins"]["demo@tools"],
        false,
        "the editable user-scope id is disabled as before"
    );
    assert_eq!(
        managed.contents()["enabledPlugins"]["partner@tools"],
        true,
        "policy settings are read, never rewritten"
    );
}

/// Partial failure, legacy's shape: one id disabled, one write refused, and the
/// result is `Disabled N plugins, M failed:` with `<id>: <message>` lines
/// (`pluginOperations.ts:728-733`, `:796-806`), rendered by
/// `handlePluginCommandError` as `✘ Failed to disable all plugins: …` with rc 1
/// (`pluginCliCommands.ts:275-293`).
///
/// The unwritable settings file is a `config.json` whose bytes are not JSON: the
/// user-scope write cannot read it (`update_enabled_plugins_in` errors on the
/// parse), which is the portable stand-in for an unwritable settings file —
/// directory permissions differ per platform, a parse failure does not. The
/// policy id is what the run tries to disable, so the failure is the managed
/// id's own write.
#[test]
fn disable_all_managed_plugin_reports_partial_failure() {
    let fixture = Fixture::new("disable_all_managed_failure", "1.0.0");
    let managed = fixture.write_managed_settings(&json!({
        "enabledPlugins": {"partner@tools": true}
    }));
    fs::write(fixture.home.join("config.json"), "{ not json").expect("broken user config");

    let output = managed.run(&["plugin", "disable", "--all"]);
    assert_eq!(output.status.code(), Some(1));
    let expected = format!(
        "\u{2718} Failed to disable all plugins: Disabled 0 plugins, 1 failed:\n\
         partner@tools: Failed to disable plugin: invalid configuration JSON at {}\n",
        fixture.home.join("config.json").display()
    );
    let err = stderr(&output);
    // A corrupt global config may also draw startup's backup notice, so the
    // contract is asserted on the failure block rather than its position.
    assert!(err.contains(&expected), "stderr={err:?}");
    assert_eq!(
        err.matches("\u{2718} Failed to disable all plugins:")
            .count(),
        1,
        "one wrapped failure, not one per id: {err:?}"
    );
}

/// A version bump in the marketplace is copied into a new cache directory, the
/// record is repointed, and the superseded version is marked for the sweep.
#[test]
fn update_after_version_bump_moves_the_record_and_orphans_the_old_version() {
    let fixture = Fixture::new("update_bump", "1.0.0");
    assert_success(&fixture.install(&[]));
    fixture.write_version("1.1.0");

    let output = fixture.run(&["plugin", "update", "demo@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        concat!(
            "Checking for updates for plugin \"demo@tools\" at user scope\u{2026}\n",
            "\u{2714} Plugin \"demo\" updated from 1.0.0 to 1.1.0 for scope user. Restart to apply changes.\n"
        )
    );
    assert!(
        fixture
            .cache_dir("1.1.0")
            .join(".claude-plugin/plugin.json")
            .is_file(),
        "new content landed in the versioned cache"
    );
    let state = fixture.installed_state();
    assert_eq!(
        state["plugins"]["demo@tools"][0]["installPath"]
            .as_str()
            .map(PathBuf::from),
        Some(fixture.cache_dir("1.1.0"))
    );
    assert_eq!(state["plugins"]["demo@tools"][0]["version"], "1.1.0");
    assert!(
        fixture.cache_dir("1.0.0").join(".orphaned_at").is_file(),
        "the superseded version is orphan-marked, not deleted"
    );
    assert!(fixture.cache_dir("1.0.0").is_dir());
}

/// Uninstalling one scope keeps the other scope's installation and content.
#[test]
fn uninstall_project_scope_keeps_the_user_installation() {
    let fixture = Fixture::new("uninstall_project", "1.0.0");
    assert_success(&fixture.install(&[]));
    assert_success(&fixture.install(&["--scope", "project"]));

    let output = fixture.run(&["plugin", "uninstall", "demo@tools", "--scope", "project"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully uninstalled plugin: demo (scope: project)\n"
    );
    let state = fixture.installed_state();
    let entries = state["plugins"]["demo@tools"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["scope"], "user");
    assert_eq!(
        fixture.settings(".claude/settings.json")["enabledPlugins"].get("demo@tools"),
        None
    );
    assert!(
        !fixture.cache_dir("1.0.0").join(".orphaned_at").exists(),
        "the user scope still references this version"
    );
}

/// `--keep-data` changes nothing about the confirmation line: legacy passes
/// `!keepData` to `uninstallPluginOp` only to skip the data-directory delete
/// (`pluginCliCommands.ts:158-166`) and then prints the op's own message —
/// bare name plus scope (`pluginOperations.ts:551`).
#[test]
fn uninstall_keep_data_prints_the_legacy_uninstall_line() {
    let fixture = Fixture::new("uninstall_keep_data", "1.0.0");
    assert_success(&fixture.install(&[]));

    let output = fixture.run(&["plugin", "uninstall", "demo@tools", "--keep-data"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully uninstalled plugin: demo (scope: user)\n"
    );
    assert!(
        fixture.config()["enabledPlugins"]
            .get("demo@tools")
            .is_none(),
        "the settings key is removed exactly as without the flag"
    );
}

/// Uninstalling an installed-elsewhere plugin names the real scope.
#[test]
fn uninstall_scope_mismatch_names_the_installed_scope() {
    let fixture = Fixture::new("uninstall_mismatch", "1.0.0");
    assert_success(&fixture.install(&[]));
    let output = fixture.run(&["plugin", "uninstall", "demo@tools", "--scope", "project"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "\u{2718} Failed to uninstall plugin \"demo@tools\": Plugin \"demo@tools\" is installed in user scope, not project. Use --scope user to uninstall.\n"
    );
}

/// `-s` is commander's short spelling and must reach the same branch.
#[test]
fn short_scope_flag_is_accepted() {
    let fixture = Fixture::new("short_scope", "1.0.0");
    let output = fixture.install(&["-s", "local"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        concat!(
            "Installing plugin \"demo@tools\"...\n",
            "\u{2714} Successfully installed plugin: demo@tools (scope: local)\n"
        )
    );
    assert_eq!(
        fixture.settings(".claude/settings.local.json")["enabledPlugins"]["demo@tools"],
        true
    );
}

/// `--scope=value` is commander's inline form.
#[test]
fn inline_scope_flag_is_accepted() {
    let fixture = Fixture::new("inline_scope", "1.0.0");
    let output = fixture.install(&["--scope=project"]);
    assert_success(&output);
    let state = fixture.installed_state();
    assert_eq!(state["plugins"]["demo@tools"][0]["scope"], "project");
}

/// With the same id installed at `user` and `project`, a mismatched uninstall
/// must name **project**: `getPluginInstallationFromV2`
/// (`pluginOperations.ts:258-298`) checks `local`/`project` at the working
/// directory before `user`, and that answer is what routes the message to the
/// shared-settings branch (`:483-497`). Reading the first record instead
/// answered `user` and skipped the `.doge/settings.json` warning.
#[test]
fn uninstall_names_project_scope_for_a_multi_scope_install() {
    let fixture = Fixture::new("uninstall_multi_scope", "1.0.0");
    assert_success(&fixture.install(&[]));
    assert_success(&fixture.install(&["--scope", "project"]));

    let output = fixture.run(&["plugin", "uninstall", "demo@tools", "--scope", "local"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "\u{2718} Failed to uninstall plugin \"demo@tools\": Plugin \"demo@tools\" is enabled at project scope (.doge/settings.json, shared with your team). To disable just for you: claude plugin disable demo@tools --scope local\n"
    );
    assert_eq!(
        fixture.installed_state()["plugins"]["demo@tools"]
            .as_array()
            .expect("two records")
            .len(),
        2,
        "a refused uninstall must not drop either record"
    );
}

/// enable/disable print their own scope sentence — quoted value,
/// `Valid scopes:` and no `managed` (`plugins.ts:744-753`, `:810-824`) —
/// where install/uninstall print `Invalid scope: …. Must be one of: ….`.
#[test]
fn disable_rejects_invalid_scope_with_handler_text() {
    let fixture = Fixture::new("disable_bad_scope", "1.0.0");
    let output = fixture.run(&["plugin", "disable", "demo@tools", "--scope", "bogus"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "Invalid scope \"bogus\". Valid scopes: user, project, local\n"
    );
}

/// `--cowork` with no `--scope` means user scope, not auto-detection
/// (`plugins.ts:761-764` / `:836-839`). Auto-detecting would write the project
/// settings file under a flag that only ever means "user only".
#[test]
fn disable_cowork_without_scope_forces_user_scope() {
    let fixture = Fixture::new("disable_cowork_user", "1.0.0");
    assert_success(&fixture.install(&["--scope", "project"]));

    let output = fixture.run(&["plugin", "disable", "demo@tools", "--cowork"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully disabled plugin: demo (scope: user)\n"
    );
    assert_eq!(
        fixture.settings(".claude/settings.json")["enabledPlugins"]["demo@tools"],
        true,
        "--cowork must not write the project file"
    );
    assert_eq!(fixture.config()["enabledPlugins"]["demo@tools"], false);
}

/// With an explicit scope, a no-op write is a failure:
/// `Plugin "…" is already enabled at … scope` (`pluginOperations.ts:690-707`),
/// rendered through `handlePluginCommandError` (`pluginCliCommands.ts:199-227`).
#[test]
fn enable_twice_at_explicit_scope_reports_already_enabled() {
    let fixture = Fixture::new("enable_twice", "1.0.0");
    assert_success(&fixture.install(&["--scope", "project"]));

    let output = fixture.run(&["plugin", "enable", "demo@tools", "--scope", "project"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "\u{2718} Failed to enable plugin \"demo@tools\": Plugin \"demo@tools\" is already enabled at project scope\n"
    );
    assert!(stdout(&output).is_empty(), "{:?}", stdout(&output));
    assert_eq!(
        fixture.settings(".claude/settings.json")["enabledPlugins"]["demo@tools"],
        true,
        "a refused toggle must not rewrite the settings value"
    );
}

/// Same guard on the disable side, naming the scope that was asked for.
#[test]
fn disable_twice_at_explicit_scope_reports_already_disabled() {
    let fixture = Fixture::new("disable_twice", "1.0.0");
    assert_success(&fixture.install(&["--scope", "project"]));
    assert_success(&fixture.run(&["plugin", "disable", "demo@tools", "--scope", "project"]));

    let output = fixture.run(&["plugin", "disable", "demo@tools", "--scope", "project"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "\u{2718} Failed to disable plugin \"demo@tools\": Plugin \"demo@tools\" is already disabled at project scope\n"
    );
    assert!(stdout(&output).is_empty(), "{:?}", stdout(&output));
}

/// A bare name resolves through settings to `demo@tools`; the disable must key
/// the user map by that resolved id (`pluginOperations.ts:721-727`), or the
/// original `demo@tools: true` entry keeps the plugin enabled.
#[test]
fn disable_with_bare_name_writes_the_resolved_enable_key() {
    let fixture = Fixture::new("disable_bare_name", "1.0.0");
    assert_success(&fixture.install(&[]));

    let output = fixture.run(&["plugin", "disable", "demo"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully disabled plugin: demo (scope: user)\n"
    );
    let config = fixture.config();
    assert_eq!(config["enabledPlugins"]["demo@tools"], false, "{config}");
    assert!(
        config["enabledPlugins"].get("demo").is_none(),
        "the typed bare name must not become an enable key: {config}"
    );
}

/// Install counts the dependencies it newly enabled: `formatDependencyCountSuffix`
/// appends ` (+ 1 dependency)` / ` (+ N dependencies)` (`dependencyResolver.ts:289-299`)
/// to the `depNote` of the closure minus the root
/// (`pluginInstallationHelpers.ts:477-479`, `pluginOperations.ts:413`).
#[test]
fn install_appends_dependency_count_suffix() {
    let fixture = Fixture::new("install_dep_suffix", "1.0.0");
    fixture.add_marketplace_plugin("base", "1.0.0", &[]);
    fixture.add_marketplace_plugin("demo", "1.0.0", &["base"]);

    let output = fixture.install(&[]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        concat!(
            "Installing plugin \"demo@tools\"...\n",
            "\u{2714} Successfully installed plugin: demo@tools (scope: user) (+ 1 dependency)\n"
        )
    );
    assert_eq!(fixture.config()["enabledPlugins"]["base@tools"], true);

    // `resolveDependencyClosure` skips a dependency already enabled at this
    // scope (`dependencyResolver.ts:104-106`), so the suffix disappears.
    let again = fixture.install(&[]);
    assert_success(&again);
    assert_eq!(
        stdout(&again),
        concat!(
            "Installing plugin \"demo@tools\"...\n",
            "\u{2714} Successfully installed plugin: demo@tools (scope: user)\n"
        )
    );
}

/// Uninstall and disable warn about enabled reverse dependents:
/// ` — warning: required by demo` (`formatReverseDependentsSuffix`,
/// `dependencyResolver.ts:300-305`), appended after the scope suffix
/// (`pluginOperations.ts:551`, `:738-745`).
#[test]
fn uninstall_and_disable_warn_about_reverse_dependents() {
    let fixture = Fixture::new("reverse_dependents", "1.0.0");
    fixture.add_marketplace_plugin("base", "1.0.0", &[]);
    fixture.add_marketplace_plugin("demo", "1.0.0", &["base"]);
    assert_success(&fixture.install(&[]));

    let output = fixture.run(&["plugin", "disable", "base@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully disabled plugin: base (scope: user) \u{2014} warning: required by demo\n"
    );

    // Enabling never warns (`pluginOperations.ts:712-718` captures reverse
    // dependents only for the disable direction), even with `demo` enabled.
    let output = fixture.run(&["plugin", "enable", "base@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully enabled plugin: base (scope: user)\n"
    );

    let output = fixture.run(&["plugin", "uninstall", "base@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully uninstalled plugin: base (scope: user) \u{2014} warning: required by demo\n"
    );

    // `formatReverseDependentsSuffix` returns `''` for an empty list, so a
    // plugin nothing depends on keeps the plain line — on both verbs.
    let output = fixture.run(&["plugin", "disable", "demo@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully disabled plugin: demo (scope: user)\n"
    );

    let output = fixture.run(&["plugin", "uninstall", "demo@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully uninstalled plugin: demo (scope: user)\n"
    );
}

/// `findReverseDependents` checks only enabled dependents
/// (`dependencyResolver.ts:250-253`: `p.enabled && …`), so a disabled
/// `demo` must not produce the warning when its `base` goes away.
#[test]
fn reverse_dependents_ignore_disabled_dependents() {
    let fixture = Fixture::new("reverse_dependents_disabled", "1.0.0");
    fixture.add_marketplace_plugin("base", "1.0.0", &[]);
    fixture.add_marketplace_plugin("demo", "1.0.0", &["base"]);
    assert_success(&fixture.install(&[]));

    // Nothing depends on `demo`, so its own disable has no tail either.
    let output = fixture.run(&["plugin", "disable", "demo@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully disabled plugin: demo (scope: user)\n"
    );

    let output = fixture.run(&["plugin", "uninstall", "base@tools"]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "\u{2714} Successfully uninstalled plugin: base (scope: user)\n"
    );
}
