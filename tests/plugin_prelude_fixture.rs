//! W2 / plugin lane — prelude timing for `plugin install`, black-box.
//!
//! Legacy prints `Installing plugin "<id>"...` *before* `installPluginOp`
//! (`src/services/plugins/pluginCliCommands.ts:109-118`), which
//! `rust/commands.rs::plugin_install_text_at_with_prelude` reproduces by
//! calling the prelude once scope/cowork validation passes and before the
//! first install operation. Because the success output is byte-identical to an
//! implementation that prints the prelude afterwards, the ordering is proven
//! only by a case whose operation fails *after* the prelude would have been
//! printed: a failed install must still show the prelude, and it must leave no
//! `installed_plugins.json` record and no `enabledPlugins` key behind.
//!
//! Every case runs the real `codeness` binary against a temporary config home,
//! a temporary working directory and a local `directory` marketplace, with the
//! same environment pinning as `tests/plugin_cli_fixture.rs`. Nothing reads
//! `~/.codeness`, `~/.doge`, `%USERPROFILE%` or the network.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};

const GHOST_PRELUDE: &str = "Installing plugin \"demo@ghost\"...\n";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    legacy_home: PathBuf,
    project: PathBuf,
    marketplace: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("plugin_prelude_fixture")
            .join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("fixture root");
        let home = root.join("config-home");
        fs::create_dir_all(home.join("plugins")).expect("config home");
        let project = root.join("project");
        fs::create_dir_all(&project).expect("project dir");
        let marketplace = root.join("marketplace");
        let plugin_dir = marketplace.join("demo/.claude-plugin");
        fs::create_dir_all(&plugin_dir).expect("plugin manifest dir");
        fs::write(
            plugin_dir.join("plugin.json"),
            json!({"name": "demo", "version": "1.0.0"}).to_string(),
        )
        .expect("plugin manifest");
        let manifest_dir = marketplace.join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).expect("marketplace manifest dir");
        fs::write(
            manifest_dir.join("marketplace.json"),
            json!({
                "name": "tools",
                "owner": {"name": "fixture"},
                "plugins": [{"name": "demo", "source": "./demo", "version": "1.0.0"}]
            })
            .to_string(),
        )
        .expect("marketplace manifest");
        let legacy_home = root.join("legacy-home");
        let fixture = Self {
            root,
            home,
            legacy_home,
            project,
            marketplace,
        };
        fixture.write_known_marketplaces(&[("tools", fixture.marketplace.as_path())]);
        fixture
    }

    /// Write `known_marketplaces.json` with exactly these entries, so a case
    /// cannot silently fall back to a marketplace it did not name.
    fn write_known_marketplaces(&self, entries: &[(&str, &Path)]) {
        let mut known = serde_json::Map::new();
        for &(name, location) in entries {
            known.insert(
                name.to_owned(),
                json!({
                    "source": {"source": "directory", "path": location},
                    "installLocation": location
                }),
            );
        }
        // Written with serde so a Windows path's backslashes stay valid JSON.
        fs::write(
            self.home.join("plugins").join("known_marketplaces.json"),
            Value::Object(known).to_string(),
        )
        .expect("known marketplaces");
    }

    fn run(&self, argv: &[&str]) -> Output {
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
        command.output().expect("the codeness binary runs")
    }

    fn config(&self) -> Value {
        let path = self.home.join("config.json");
        if !path.is_file() {
            return Value::Null;
        }
        serde_json::from_slice(&fs::read(path).expect("config.json")).expect("config json")
    }

    fn installed_state(&self) -> Value {
        let path = self.home.join("plugins").join("installed_plugins.json");
        serde_json::from_slice(&fs::read(path).expect("installed_plugins.json")).expect("json")
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The marketplace entry resolves but its source directory does not exist, so
/// the failure lands inside the install operation, after `prelude` has run
/// (`rust/commands.rs:1390-1462`). The prelude is therefore owed, and nothing
/// may have been recorded: `record_scoped_installation_with_sha` and
/// `write_plugin_enabled_at` only run once `install_local_plugin` succeeds
/// (`rust/commands.rs:1447-1463`).
#[test]
fn install_failure_from_missing_marketplace_source_prints_prelude_only() {
    let fixture = Fixture::new("missing_source");
    let missing = fixture.root.join("missing-marketplace");
    assert!(!missing.exists());
    fixture.write_known_marketplaces(&[("ghost", missing.as_path())]);

    let output = fixture.run(&["plugin", "install", "demo@ghost"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stderr={:?}",
        stderr(&output)
    );
    // Exact stdout: the prelude, once, and no `✔ ` result line.
    assert_eq!(
        stdout(&output),
        GHOST_PRELUDE,
        "stderr={:?}",
        stderr(&output)
    );
    let errors = stderr(&output);
    assert!(
        errors.starts_with("\u{2718} Failed to install plugin \"demo@ghost\": "),
        "stderr={errors:?}"
    );
    // Pin the failure to the scenario under test rather than to another guard.
    assert!(
        errors.contains("marketplace path does not exist"),
        "stderr={errors:?}"
    );

    let state_path = fixture.home.join("plugins").join("installed_plugins.json");
    assert!(
        !state_path.exists(),
        "a failed install must not create {}",
        state_path.display()
    );
    assert_eq!(
        fixture
            .config()
            .get("enabledPlugins")
            .and_then(|enabled| enabled.get("demo@ghost")),
        None,
        "a failed install must not write an enabledPlugins key"
    );
    assert!(
        !fixture
            .home
            .join("plugins")
            .join("cache")
            .join("ghost")
            .exists(),
        "a failed install must not materialize a cache tree"
    );
}

/// Same fixture, marketplace source present: the whole stdout string is the
/// prelude followed by the ticked result. Comparing the full string, then the
/// indices and the prelude count, is the ordering assertion — the prelude is
/// not merely present, it is the first line and appears exactly once.
#[test]
fn install_success_prints_prelude_before_result_line() {
    let fixture = Fixture::new("success_order");
    let output = fixture.run(&["plugin", "install", "demo@tools"]);
    assert!(
        output.status.success(),
        "expected rc 0; stderr={:?}",
        stderr(&output)
    );

    let text = stdout(&output);
    assert_eq!(
        text,
        concat!(
            "Installing plugin \"demo@tools\"...\n",
            "\u{2714} Successfully installed plugin: demo@tools (scope: user)\n"
        ),
        "stderr={:?}",
        stderr(&output)
    );

    let prelude = "Installing plugin \"demo@tools\"...";
    let success = "\u{2714} Successfully installed plugin: demo@tools";
    assert_eq!(text.find(prelude), Some(0), "prelude must lead: {text:?}");
    assert_eq!(
        text.matches(prelude).count(),
        1,
        "prelude must print exactly once: {text:?}"
    );
    let success_at = text
        .find(success)
        .unwrap_or_else(|| panic!("missing result line in {text:?}"));
    assert!(
        success_at >= prelude.len() + 1,
        "result line must follow the prelude line: {text:?}"
    );

    // The success path really installed, so the ordering above is not vacuous.
    assert_eq!(
        fixture.installed_state()["plugins"]["demo@tools"][0]["scope"],
        "user"
    );
    assert_eq!(fixture.config()["enabledPlugins"]["demo@tools"], true);
}
