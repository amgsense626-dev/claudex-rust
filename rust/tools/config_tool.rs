//! `Config`: read and write the two persisted configuration files.
//!
//! Ported from `src/tools/ConfigTool/ConfigTool.ts` plus
//! `src/tools/ConfigTool/supportedSettings.ts`.
//!
//! Legacy has two sources and they are different files:
//!
//! * `source: 'global'` → `~/.doge/.claude.json`, written by `saveGlobalConfig`
//!   (one top-level key per setting)
//! * `source: 'settings'` → the merged settings stack, written back to
//!   `<user settings root>/settings.json` by `updateSettingsForSource('userSettings', …)`
//!
//! CodeNess's global file is `config.json` and it is a *provider* profile, not a
//! flat bag of UI keys, so it is not a safe target for `theme` or `verbose`.
//! Both sources therefore live in a dedicated, human-editable
//! `<codeness home>/config-tool.json` (override with `CODENESS_CONFIG_TOOL_FILE`).
//! A global key is written at the top level; a settings key is written under
//! `settings`, mirroring the nesting legacy uses (`permissions.defaultMode` →
//! `{"permissions":{"defaultMode":…}}`), so the file stays mergeable into real
//! settings storage later without a data migration.
//!
//! Validation is legacy's order: unknown setting → boolean coercion → options
//! membership → injected async validator → write. Error strings match verbatim.
use super::workspace::Workspace;
use super::{ToolDefinition, ToolResult};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

pub const CONFIG_TOOL_NAME: &str = "Config";

/// Legacy `DESCRIPTION` (`ConfigTool/prompt.ts:9`). This is the tool's
/// `description()` getter, **not** what legacy advertises: `toolToAPISchema`
/// sends `await tool.prompt()` (`src/utils/api.ts:169-178`), which for Config is
/// `generatePrompt()` — [`prompt`]. Kept because tests and other modules name
/// it, and because the definition is pinned against the wire capture rather
/// than against this constant.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CONFIG_DESCRIPTION: &str = "Get or set Claude Code configuration settings.";

/// The opening line of `generatePrompt()` (`ConfigTool/prompt.ts:50`).
pub const CONFIG_PROMPT: &str = "Get or set Claude Code configuration settings.";

/// The Rust port of `SUPPORTED_SETTINGS` for an external build: the
/// `process.env.USER_TYPE === 'ant'` extras, `voiceEnabled` (VOICE_MODE),
/// `remoteControlAtStartup` (BRIDGE_MODE) and the three KAIROS notification keys
/// are all behind features this build does not have, and `classifierPermissionsEnabled`
/// is ant-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingConfig {
    pub key: &'static str,
    /// `'global'` or `'settings'`.
    pub source: &'static str,
    /// `'boolean'` or `'string'`.
    pub kind: &'static str,
    pub description: &'static str,
    /// Static option list, or `None` for free-form / dynamic options.
    pub options: Option<&'static [&'static str]>,
}

const THEME_NAMES: [&str; 6] = [
    "dark",
    "light",
    "light-daltonized",
    "dark-daltonized",
    "light-ansi",
    "dark-ansi",
];
/// `feature('AUTO_THEME')` is off in external builds, so `theme` accepts the six
/// concrete themes and not `'auto'`.
const THEME_OPTIONS: &[&str] = &THEME_NAMES;
const EDITOR_MODES: &[&str] = &["normal", "vim"];
const NOTIFICATION_CHANNELS: &[&str] = &[
    "auto",
    "iterm2",
    "iterm2_with_bell",
    "terminal_bell",
    "kitty",
    "ghostty",
    "notifications_disabled",
];
const TEAMMATE_MODES: &[&str] = &["auto", "tmux", "in-process"];
/// `TRANSCRIPT_CLASSIFIER` is off, so `'auto'` is not offered.
const PERMISSION_MODES: &[&str] = &["default", "plan", "acceptEdits", "dontAsk"];
/// `getModelOptions()`'s documented fallback when it throws.
const MODEL_OPTIONS: &[&str] = &["sonnet", "opus", "haiku"];

pub const SUPPORTED_SETTINGS: &[SettingConfig] = &[
    SettingConfig {
        key: "theme",
        source: "global",
        kind: "string",
        description: "Color theme for the UI",
        options: Some(THEME_OPTIONS),
    },
    SettingConfig {
        key: "editorMode",
        source: "global",
        kind: "string",
        description: "Key binding mode",
        options: Some(EDITOR_MODES),
    },
    SettingConfig {
        key: "verbose",
        source: "global",
        kind: "boolean",
        description: "Show detailed debug output",
        options: None,
    },
    SettingConfig {
        key: "preferredNotifChannel",
        source: "global",
        kind: "string",
        description: "Preferred notification channel",
        options: Some(NOTIFICATION_CHANNELS),
    },
    SettingConfig {
        key: "autoCompactEnabled",
        source: "global",
        kind: "boolean",
        description: "Auto-compact when context is full",
        options: None,
    },
    SettingConfig {
        key: "fileCheckpointingEnabled",
        source: "global",
        kind: "boolean",
        description: "Enable file checkpointing for code rewind",
        options: None,
    },
    SettingConfig {
        key: "showTurnDuration",
        source: "global",
        kind: "boolean",
        description: "Show turn duration message after responses (e.g., \"Cooked for 1m 6s\")",
        options: None,
    },
    SettingConfig {
        key: "terminalProgressBarEnabled",
        source: "global",
        kind: "boolean",
        description: "Show OSC 9;4 progress indicator in supported terminals",
        options: None,
    },
    SettingConfig {
        key: "todoFeatureEnabled",
        source: "global",
        kind: "boolean",
        description: "Enable todo/task tracking",
        options: None,
    },
    SettingConfig {
        key: "teammateMode",
        source: "global",
        kind: "string",
        description: "How to spawn teammates: \"tmux\" for traditional tmux, \"in-process\" for same process, \"auto\" to choose automatically",
        options: Some(TEAMMATE_MODES),
    },
    SettingConfig {
        key: "autoMemoryEnabled",
        source: "settings",
        kind: "boolean",
        description: "Enable auto-memory",
        options: None,
    },
    SettingConfig {
        key: "autoDreamEnabled",
        source: "settings",
        kind: "boolean",
        description: "Enable background memory consolidation",
        options: None,
    },
    SettingConfig {
        key: "model",
        source: "settings",
        kind: "string",
        description: "Override the default model",
        options: Some(MODEL_OPTIONS),
    },
    SettingConfig {
        key: "alwaysThinkingEnabled",
        source: "settings",
        kind: "boolean",
        description: "Enable extended thinking (false to disable)",
        options: None,
    },
    SettingConfig {
        key: "permissions.defaultMode",
        source: "settings",
        kind: "string",
        description: "Default permission mode for tool usage",
        options: Some(PERMISSION_MODES),
    },
    SettingConfig {
        key: "language",
        source: "settings",
        kind: "string",
        description: "Preferred language for Claude responses and voice dictation (e.g., \"japanese\", \"spanish\")",
        options: None,
    },
];

/// `isSupported` / `getConfig`.
pub fn setting_config(key: &str) -> Option<&'static SettingConfig> {
    SUPPORTED_SETTINGS.iter().find(|config| config.key == key)
}

/// `getPath`: the dotted key, unless a config overrides it (none do here).
pub fn setting_path(key: &str) -> Vec<&str> {
    key.split('.').collect()
}

/// `getOptionsForSetting`. `model`'s dynamic option list is not portable yet, so
/// the fallback `getModelOptions()` uses when it throws is the list here.
pub fn setting_options(key: &str) -> Option<&'static [&'static str]> {
    setting_config(key).and_then(|config| config.options)
}

/// Hook for legacy's `validateOnWrite` (`model`'s API check). The integration
/// layer can supply a provider-backed validator; with none, membership of the
/// option list is the only check, which is what legacy does when the API probe
/// is unavailable.
pub trait ConfigValidator: Send + Sync {
    /// `Ok(())` accepts the value; `Err(message)` is reported verbatim.
    fn validate(&self, setting: &str, value: &Value) -> std::result::Result<(), String>;
}

/// On-disk store for the two sources.
#[derive(Clone, Debug)]
pub struct ConfigStore {
    path: PathBuf,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl ConfigStore {
    /// `~/.codeness/config-tool.json` unless `CODENESS_CONFIG_TOOL_FILE` says
    /// otherwise. A missing home directory is an error at the call site, matching
    /// the rest of the config resolution.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn resolve() -> Result<Self> {
        if let Some(explicit) = std::env::var_os("CODENESS_CONFIG_TOOL_FILE") {
            let path = PathBuf::from(explicit);
            if path.as_os_str().is_empty() {
                bail!("CODENESS_CONFIG_TOOL_FILE must be a path");
            }
            return Ok(Self { path });
        }
        let home = crate::config::home_dir().context("cannot locate the home directory")?;
        Ok(Self {
            path: home.join(".codeness").join("config-tool.json"),
        })
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The whole file, as an object. A missing file is an empty object; an
    /// unparsable or non-object file is an error rather than a silent reset, so
    /// a corrupt config is never overwritten by the next `set`.
    pub fn read(&self) -> Result<Map<String, Value>> {
        match fs::read_to_string(&self.path) {
            Ok(content) if content.trim().is_empty() => Ok(Map::new()),
            Ok(content) => {
                let value: Value = serde_json::from_str(&content).with_context(|| {
                    format!("could not parse the config file {}", self.path.display())
                })?;
                value.as_object().cloned().with_context(|| {
                    format!("config file must hold an object: {}", self.path.display())
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
            Err(error) => {
                Err(error).with_context(|| format!("could not read {}", self.path.display()))
            }
        }
    }

    fn write(&self, config: &Map<String, Value>) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let body = serde_json::to_string_pretty(&Value::Object(config.clone()))
            .context("could not encode the config")?;
        // Write-then-rename so a crash cannot leave a half-written config.
        let temp = self.path.with_extension("json.tmp");
        fs::write(&temp, &body).with_context(|| format!("could not write {}", temp.display()))?;
        if self.path.exists() {
            fs::remove_file(&self.path)
                .with_context(|| format!("could not replace {}", self.path.display()))?;
        }
        fs::rename(&temp, &self.path)
            .with_context(|| format!("could not commit {}", self.path.display()))
    }

    /// `getValue(config.source, path)`.
    pub fn get_value(&self, config: &SettingConfig, key: &str) -> Result<Value> {
        let root = self.read()?;
        let path = setting_path(key);
        let mut current = if config.source == "global" {
            Value::Object(root)
        } else {
            match root.get("settings") {
                Some(value) => value.clone(),
                None => return Ok(Value::Null),
            }
        };
        for segment in path {
            match current.get(segment) {
                Some(next) => current = next.clone(),
                None => return Ok(Value::Null),
            }
        }
        Ok(current)
    }

    /// `saveGlobalConfig` for one key, or `updateSettingsForSource` for a nested
    /// settings path. Only writes when the value actually changes (legacy's
    /// `if (prev[key] === finalValue) return prev`).
    fn set_value(&self, config: &SettingConfig, key: &str, value: &Value) -> Result<bool> {
        let mut root = self.read()?;
        let path = setting_path(key);
        if path.is_empty() {
            bail!("Invalid setting path");
        }
        let changed = if config.source == "global" {
            let key = path[0];
            if root.get(key) == Some(value) {
                false
            } else {
                root.insert(key.to_owned(), value.clone());
                true
            }
        } else {
            let settings = root
                .entry("settings".to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            let mut cursor = settings
                .as_object_mut()
                .context("settings must be an object")?;
            let mut changed = false;
            for (index, segment) in path.iter().enumerate() {
                if index + 1 == path.len() {
                    if cursor.get(*segment) != Some(value) {
                        cursor.insert((*segment).to_owned(), value.clone());
                        changed = true;
                    }
                } else {
                    let entry = cursor
                        .entry((*segment).to_owned())
                        .or_insert_with(|| Value::Object(Map::new()));
                    cursor = entry
                        .as_object_mut()
                        .with_context(|| format!("{segment} must be an object"))?;
                }
            }
            changed
        };
        if changed {
            self.write(&root)?;
        }
        Ok(changed)
    }
}

/// The result of a `Config` call, shaped like legacy's output schema.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigOutcome {
    pub success: bool,
    pub operation: Option<String>,
    pub setting: Option<String>,
    pub value: Option<Value>,
    pub previous_value: Option<Value>,
    pub new_value: Option<Value>,
    pub error: Option<String>,
}

impl ConfigOutcome {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("success".into(), json!(self.success));
        if let Some(operation) = &self.operation {
            map.insert("operation".into(), json!(operation));
        }
        if let Some(setting) = &self.setting {
            map.insert("setting".into(), json!(setting));
        }
        if let Some(value) = &self.value {
            map.insert("value".into(), value.clone());
        }
        if let Some(previous) = &self.previous_value {
            map.insert("previousValue".into(), previous.clone());
        }
        if let Some(next) = &self.new_value {
            map.insert("newValue".into(), next.clone());
        }
        if let Some(error) = &self.error {
            map.insert("error".into(), json!(error));
        }
        Value::Object(map)
    }

    /// `mapToolResultToToolResultBlockParam`, including its `is_error` flag.
    pub fn tool_result(&self, id: &str) -> ToolResult {
        let content = if !self.success {
            format!("Error: {}", self.error.clone().unwrap_or_default())
        } else if self.operation.as_deref() == Some("get") {
            format!(
                "{} = {}",
                self.setting.clone().unwrap_or_default(),
                encode(self.value.as_ref())
            )
        } else {
            format!(
                "Set {} to {}",
                self.setting.clone().unwrap_or_default(),
                encode(self.new_value.as_ref())
            )
        };
        if self.success {
            ToolResult::success(id, content)
        } else {
            ToolResult {
                id: id.to_owned(),
                content,
                // `ConfigTool.ts:411-424` returns a string content on every arm.
                content_blocks: None,
                data: None,
                is_error: true,
                // Legacy's failed Config result writes the flag:
                // `ConfigTool.ts:426-431` (`is_error: true`); the success
                // branches return the block without the key.
                error_flag: Some(true),
            }
        }
    }
}

/// `jsonStringify(value)` — `undefined` has no JSON text, so legacy's
/// `${jsonStringify(undefined)}` renders as the literal `undefined`.
fn encode(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "undefined".to_owned(),
        Some(value) => value.to_string(),
    }
}

/// `${value}` inside a legacy template literal: a string interpolates as itself,
/// anything else as its JSON text. Distinct from [`encode`], which is used where
/// legacy calls `jsonStringify` and would print `"dark"` with its quotes.
fn display_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `ConfigTool.call`. `value` absent means GET, otherwise SET.
pub fn execute(
    store: &ConfigStore,
    validator: Option<&dyn ConfigValidator>,
    input: &Value,
) -> Result<ConfigOutcome> {
    let map = Workspace::validate_input(input, &["setting"], &["value"])?;
    let setting = map
        .get("setting")
        .and_then(Value::as_str)
        .context("tool requires string setting")?;
    let Some(config) = setting_config(setting) else {
        // Note: this branch reports `error` with `operation` absent, so the
        // renderer's `setting`/`value` fields are missing too.
        return Ok(ConfigOutcome {
            success: false,
            operation: None,
            setting: None,
            value: None,
            previous_value: None,
            new_value: None,
            error: Some(format!("Unknown setting: \"{setting}\"")),
        });
    };
    let Some(raw) = map.get("value") else {
        let current = store.get_value(config, setting)?;
        return Ok(ConfigOutcome {
            success: true,
            operation: Some("get".to_owned()),
            setting: Some(setting.to_owned()),
            value: Some(current),
            previous_value: None,
            new_value: None,
            error: None,
        });
    };

    // SET. `value` is `union([string, boolean, number])`, so null/array/object
    // fail before anything else.
    if !(raw.is_string() || raw.is_boolean() || raw.is_number()) {
        bail!("value must be a string, boolean or number");
    }
    let mut final_value = raw.clone();
    if config.kind == "boolean" {
        if let Some(text) = raw.as_str() {
            let normalized = text.to_lowercase();
            match normalized.trim() {
                "true" => final_value = json!(true),
                "false" => final_value = json!(false),
                _ => {}
            }
        }
        if !final_value.is_boolean() {
            return Ok(ConfigOutcome {
                success: false,
                operation: Some("set".to_owned()),
                setting: Some(setting.to_owned()),
                value: None,
                previous_value: None,
                new_value: None,
                error: Some(format!("{setting} requires true or false.")),
            });
        }
    }
    if let Some(options) = setting_options(setting) {
        let rendered = match final_value {
            Value::String(ref text) => text.clone(),
            ref other => other.to_string(),
        };
        // legacy compares `String(finalValue)`, so `true`/`false` are text too.
        if !options.contains(&rendered.as_str()) {
            return Ok(ConfigOutcome {
                success: false,
                operation: Some("set".to_owned()),
                setting: Some(setting.to_owned()),
                value: None,
                previous_value: None,
                new_value: None,
                error: Some(format!(
                    "Invalid value \"{}\". Options: {}",
                    display_value(raw),
                    options.join(", ")
                )),
            });
        }
    }
    if let Some(validator) = validator {
        if let Err(message) = validator.validate(setting, &final_value) {
            return Ok(ConfigOutcome {
                success: false,
                operation: Some("set".to_owned()),
                setting: Some(setting.to_owned()),
                value: None,
                previous_value: None,
                new_value: None,
                error: Some(message),
            });
        }
    }
    let previous_value = store.get_value(config, setting)?;
    store.set_value(config, setting, &final_value)?;
    Ok(ConfigOutcome {
        success: true,
        operation: Some("set".to_owned()),
        setting: Some(setting.to_owned()),
        value: None,
        previous_value: Some(previous_value),
        new_value: Some(final_value),
        error: None,
    })
}

/// Legacy exposes one more `Config` behaviour through `checkPermissions`: a GET
/// is auto-allowed and a SET asks. `isReadOnly(input)` reports that split, which
/// is what the permission layer keys off.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_read_only(input: &Value) -> bool {
    !input
        .as_object()
        .is_some_and(|map| map.contains_key("value"))
}

/// `generatePrompt()` (`src/tools/ConfigTool/prompt.ts:14-75`), the text legacy
/// advertises as this tool's description.
///
/// Layout reproduced exactly, including the two-space-indented second line and
/// the blank lines: each row is `- <key>` plus `: "a", "b"` for a
/// static-option setting, `: true/false` for a boolean, or nothing for a
/// free-form string, then ` - <description>`. Rows are partitioned by
/// `config.source`; `model` is skipped in those sections and gets its own
/// `## Model` paragraph.
///
/// Two things a `static` table cannot see, both pinned to this build's measured
/// values: the GrowthBook voice kill-switch (`feature('VOICE_MODE')` is off, so
/// `voiceEnabled` is absent from the external registry entirely), and
/// `getModelOptions()` — its success branch lists per-model descriptions this
/// crate has no source for, so `## Model` is legacy's documented fallback
/// sentence, which is what the capture carries.
pub fn prompt() -> String {
    let mut global_settings: Vec<String> = Vec::new();
    let mut project_settings: Vec<String> = Vec::new();
    for config in SUPPORTED_SETTINGS {
        if config.key == "model" {
            continue;
        }
        let mut line = format!("- {}", config.key);
        match config.options {
            Some(options) => {
                let joined = options
                    .iter()
                    .map(|option| format!("\"{option}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                line.push_str(": ");
                line.push_str(&joined);
            }
            None if config.kind == "boolean" => line.push_str(": true/false"),
            None => {}
        }
        line.push_str(" - ");
        line.push_str(config.description);
        match config.source {
            "global" => global_settings.push(line),
            _ => project_settings.push(line),
        }
    }
    format!(
        "{CONFIG_PROMPT}

  View or change Claude Code settings. Use when the user requests configuration changes, asks about current settings, or when adjusting a setting would benefit them.


## Usage
- **Get current value:** Omit the \"value\" parameter
- **Set new value:** Include the \"value\" parameter

## Configurable settings list
The following settings are available for you to change:

### Global Settings (stored in ~/.claude.json)
{}

### Project Settings (stored in settings.json)
{}

## Model
- model - Override the default model (sonnet, opus, haiku, best, or full model ID)
## Examples
- Get theme: {{ \"setting\": \"theme\" }}
- Set dark theme: {{ \"setting\": \"theme\", \"value\": \"dark\" }}
- Enable vim mode: {{ \"setting\": \"editorMode\", \"value\": \"vim\" }}
- Enable verbose: {{ \"setting\": \"verbose\", \"value\": true }}
- Change model: {{ \"setting\": \"model\", \"value\": \"opus\" }}
- Change permission mode: {{ \"setting\": \"permissions.defaultMode\", \"value\": \"plan\" }}
",
        global_settings.join("
"),
        project_settings.join("
"),
    )
}

pub fn definition() -> ToolDefinition {
    // `shouldDefer: true` (`ConfigTool.ts:86`) — carried as `defer_loading`
    // so `LocalTools::execute_tool_search` puts it in the deferred pool
    // (r113 team.rs pattern).
    let mut definition = ToolDefinition::new(
        CONFIG_TOOL_NAME,
        // Legacy advertises `prompt()`, not the `description()` getter
        // (`src/utils/api.ts:169-178`).
        prompt(),
        json!({
            "type": "object",
            "properties": {
                "setting": {"type": "string", "description": "The setting key (e.g., \"theme\", \"model\", \"permissions.defaultMode\")"},
                // `z.string().or(z.boolean()).or(z.number())` → `anyOf`, the
                // shape `zodToJsonSchema` emits for a union of primitives.
                "value": {
                    "description": "The new value. Omit to get current value.",
                    "anyOf": [{"type": "string"}, {"type": "boolean"}, {"type": "number"}]
                }
            },
            "required": ["setting"],
            "additionalProperties": false
        }),
    );
    definition.defer_loading = true;
    definition
}

/// Every key, for callers that enumerate settings (`/config` and the prompt).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn supported_keys() -> BTreeSet<String> {
    SUPPORTED_SETTINGS
        .iter()
        .map(|config| config.key.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct RejectModels;
    impl ConfigValidator for RejectModels {
        fn validate(&self, setting: &str, value: &Value) -> std::result::Result<(), String> {
            if setting == "model" && value.as_str() == Some("opus") {
                return Err("model opus is not available for this account".to_owned());
            }
            Ok(())
        }
    }

    fn store() -> (tempfile::TempDir, ConfigStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config-tool.json");
        (dir, ConfigStore::at(path))
    }

    #[test]
    fn unknown_setting_matches_the_legacy_error_text() {
        let (_dir, store) = store();
        let outcome = execute(&store, None, &json!({"setting": "nope"})).unwrap();
        assert!(!outcome.success);
        assert_eq!(outcome.error.as_deref(), Some("Unknown setting: \"nope\""));
        assert_eq!(
            outcome.operation, None,
            "the unknown branch omits operation"
        );
        let result = outcome.tool_result("call-1");
        assert!(result.is_error);
        assert_eq!(result.id, "call-1");
        assert_eq!(result.content, "Error: Unknown setting: \"nope\"");
    }

    #[test]
    fn get_of_an_unset_key_is_undefined_and_persists_nothing() {
        let (dir, store) = store();
        let outcome = execute(&store, None, &json!({"setting": "theme"})).unwrap();
        assert!(outcome.success);
        assert_eq!(outcome.operation.as_deref(), Some("get"));
        assert_eq!(outcome.value, Some(Value::Null));
        assert_eq!(
            outcome.tool_result("c").content,
            "theme = undefined",
            "jsonStringify(undefined) has no text"
        );
        assert!(!dir.path().join("config-tool.json").exists());
        assert!(
            !outcome
                .to_json()
                .as_object()
                .unwrap()
                .contains_key("newValue")
        );
    }

    #[test]
    fn set_persists_and_reads_back_for_both_sources() {
        let (_dir, store) = store();
        let outcome = execute(
            &store,
            None,
            &json!({"setting": "theme", "value": "light-daltonized"}),
        )
        .unwrap();
        assert!(outcome.success, "{outcome:?}");
        assert_eq!(outcome.previous_value, Some(Value::Null));
        assert_eq!(
            outcome.tool_result("c").content,
            "Set theme to \"light-daltonized\""
        );
        let raw: Value = serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(
            raw["theme"], "light-daltonized",
            "global keys stay top-level"
        );
        assert_eq!(
            execute(&store, None, &json!({"setting": "theme"}))
                .unwrap()
                .value,
            Some(json!("light-daltonized"))
        );
        // A nested settings key nests the same way legacy's `buildNestedObject`
        // does, under the `settings` root.
        execute(
            &store,
            None,
            &json!({"setting": "permissions.defaultMode", "value": "plan"}),
        )
        .unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(raw["settings"]["permissions"]["defaultMode"], "plan");
        assert_eq!(
            execute(&store, None, &json!({"setting": "permissions.defaultMode"}))
                .unwrap()
                .value,
            Some(json!("plan"))
        );
        execute(&store, None, &json!({"setting": "verbose", "value": true})).unwrap();
        execute(
            &store,
            None,
            &json!({"setting": "language", "value": "japanese"}),
        )
        .unwrap();
        assert_eq!(
            execute(&store, None, &json!({"setting": "language"}))
                .unwrap()
                .value,
            Some(json!("japanese"))
        );
    }

    #[test]
    fn previous_value_is_reported_on_a_write() {
        let (_dir, store) = store();
        execute(&store, None, &json!({"setting": "verbose", "value": true})).unwrap();
        let outcome =
            execute(&store, None, &json!({"setting": "verbose", "value": false})).unwrap();
        assert_eq!(outcome.previous_value, Some(json!(true)));
        assert_eq!(outcome.new_value, Some(json!(false)));
        assert_eq!(outcome.to_json()["previousValue"], true);
    }

    #[test]
    fn booleans_accept_the_string_form_and_reject_everything_else() {
        let (_dir, store) = store();
        // `"true"`/`"false"` are coerced, exactly like the string branch in
        // ConfigTool.
        execute(
            &store,
            None,
            &json!({"setting": "verbose", "value": "TRUE "}),
        )
        .unwrap();
        assert_eq!(
            execute(&store, None, &json!({"setting": "verbose"}))
                .unwrap()
                .value,
            Some(json!(true))
        );
        for rejected in [json!("yes"), json!(1), json!("false-ish")] {
            let outcome = execute(
                &store,
                None,
                &json!({"setting": "autoCompactEnabled", "value": rejected}),
            )
            .unwrap();
            assert!(!outcome.success, "{rejected} accepted");
            assert_eq!(outcome.operation.as_deref(), Some("set"));
            assert_eq!(
                outcome.error.as_deref(),
                Some("autoCompactEnabled requires true or false.")
            );
            assert_eq!(
                outcome.tool_result("c").content,
                "Error: autoCompactEnabled requires true or false."
            );
        }
    }

    #[test]
    fn option_membership_reports_the_curated_list() {
        let (_dir, store) = store();
        let outcome = execute(&store, None, &json!({"setting": "theme", "value": "neon"})).unwrap();
        assert!(!outcome.success);
        assert_eq!(
            outcome.error.as_deref(),
            Some(
                "Invalid value \"neon\". Options: dark, light, light-daltonized, dark-daltonized, light-ansi, dark-ansi"
            )
        );
        // 'auto' is not offered without AUTO_THEME.
        assert!(
            execute(&store, None, &json!({"setting": "theme", "value": "auto"}))
                .unwrap()
                .success
                == false
        );
        let outcome = execute(
            &store,
            None,
            &json!({"setting": "permissions.defaultMode", "value": "auto"}),
        )
        .unwrap();
        assert_eq!(
            outcome.error.as_deref(),
            Some("Invalid value \"auto\". Options: default, plan, acceptEdits, dontAsk")
        );
        assert!(
            execute(
                &store,
                None,
                &json!({"setting": "editorMode", "value": "vim"})
            )
            .unwrap()
            .success
        );
        assert!(
            execute(
                &store,
                None,
                &json!({"setting": "teammateMode", "value": "in-process"})
            )
            .unwrap()
            .success
        );
        // `language` has no option list, so any string passes membership.
        assert!(
            execute(
                &store,
                None,
                &json!({"setting": "language", "value": "klingon"})
            )
            .unwrap()
            .success
        );
    }

    #[test]
    fn an_injected_validator_can_refuse_a_write() {
        let (_dir, store) = store();
        let outcome = execute(
            &store,
            Some(&RejectModels),
            &json!({"setting": "model", "value": "opus"}),
        )
        .unwrap();
        assert!(!outcome.success);
        assert_eq!(
            outcome.error.as_deref(),
            Some("model opus is not available for this account")
        );
        assert!(
            !store.path().exists(),
            "a rejected write must not create the file"
        );
        assert!(
            execute(
                &store,
                Some(&RejectModels),
                &json!({"setting": "model", "value": "sonnet"})
            )
            .unwrap()
            .success
        );
    }

    #[test]
    fn input_validation_is_strict() {
        let (_dir, store) = store();
        assert!(
            execute(&store, None, &json!({}))
                .unwrap_err()
                .to_string()
                .contains("setting")
        );
        assert!(execute(&store, None, &json!({"setting": "theme", "extra": 1})).is_err());
        assert!(execute(&store, None, &json!({"setting": 5})).is_err());
        // A non-scalar value is a zod failure, not "requires true or false".
        let error = execute(
            &store,
            None,
            &json!({"setting": "theme", "value": {"a": 1}}),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(error, "value must be a string, boolean or number");
        assert!(execute(&store, None, &json!({"setting": "theme", "value": [1]})).is_err());
        assert!(execute(&store, None, &json!({"setting": "theme", "value": null})).is_err());
    }

    #[test]
    fn a_corrupt_config_file_is_reported_not_overwritten() {
        let (_dir, store) = store();
        fs::write(store.path(), "not json").unwrap();
        assert!(
            execute(&store, None, &json!({"setting": "theme"}))
                .unwrap_err()
                .to_string()
                .contains("could not parse the config file")
        );
        fs::write(store.path(), "[]").unwrap();
        assert!(
            execute(&store, None, &json!({"setting": "theme"}))
                .unwrap_err()
                .to_string()
                .contains("must hold an object")
        );
        assert_eq!(fs::read_to_string(store.path()).unwrap(), "[]");
    }

    #[test]
    fn is_read_only_splits_get_from_set() {
        assert!(is_read_only(&json!({"setting": "theme"})));
        assert!(!is_read_only(&json!({"setting": "theme", "value": "dark"})));
        assert!(!is_read_only(
            &json!({"setting": "verbose", "value": false})
        ));
    }

    #[test]
    fn definition_and_prompt_match_legacy() {
        let definition = definition();
        assert_eq!(definition.name, "Config");
        // Advertised text is legacy's `prompt()`, i.e. `generatePrompt()`, not
        // the 45-byte `description()` getter `CONFIG_DESCRIPTION` holds.
        assert_eq!(definition.description, prompt());
        assert_ne!(definition.description, CONFIG_DESCRIPTION);
        let schema = &definition.input_schema;
        assert_eq!(schema["required"], json!(["setting"]));
        assert_eq!(schema["additionalProperties"], false);
        // `z.string().or(z.boolean()).or(z.number())` renders as `anyOf`, not as
        // a three-entry `type` array (wire-measured: `.tmp-r89-gatedwire.json`).
        assert_eq!(
            schema["properties"]["value"]["anyOf"],
            json!([{"type": "string"}, {"type": "boolean"}, {"type": "number"}])
        );
        assert!(schema["properties"]["value"].get("type").is_none());
        let prompt = prompt();
        assert!(prompt.starts_with(CONFIG_PROMPT), "{prompt}");
        for key in supported_keys() {
            assert!(prompt.contains(&format!("- {key}")), "missing {key}");
        }
        assert!(prompt.contains("### Global Settings (stored in ~/.claude.json)"));
        assert!(prompt.contains("### Project Settings (stored in settings.json)"));
        assert!(prompt.contains(
            "## Model
- model - Override the default model"
        ));
    }

    #[test]
    fn the_supported_set_is_the_external_build_feature_set() {
        let keys = supported_keys();
        assert_eq!(keys.len(), 16, "keys: {keys:?}");
        // ant-only and feature-gated keys stay out.
        for absent in [
            "classifierPermissionsEnabled",
            "voiceEnabled",
            "remoteControlAtStartup",
            "taskCompleteNotifEnabled",
            "inputNeededNotifEnabled",
            "agentPushNotifEnabled",
        ] {
            assert!(!keys.contains(absent), "{absent} must stay gated");
        }
        for required in [
            "theme",
            "editorMode",
            "verbose",
            "preferredNotifChannel",
            "autoCompactEnabled",
            "autoMemoryEnabled",
            "autoDreamEnabled",
            "fileCheckpointingEnabled",
            "showTurnDuration",
            "terminalProgressBarEnabled",
            "todoFeatureEnabled",
            "model",
            "alwaysThinkingEnabled",
            "permissions.defaultMode",
            "language",
            "teammateMode",
        ] {
            assert!(keys.contains(required), "missing {required}");
        }
        assert_eq!(setting_config("theme").unwrap().source, "global");
        assert_eq!(setting_config("model").unwrap().source, "settings");
        assert_eq!(setting_config("verbose").unwrap().kind, "boolean");
        assert_eq!(
            setting_path("permissions.defaultMode"),
            vec!["permissions", "defaultMode"]
        );
        assert_eq!(setting_path("theme"), vec!["theme"]);
        assert_eq!(setting_options("verbose"), None);
    }

    #[test]
    fn an_unchanged_write_does_not_touch_the_file() {
        let (_dir, store) = store();
        execute(&store, None, &json!({"setting": "theme", "value": "dark"})).unwrap();
        let before = fs::read(store.path()).unwrap();
        let outcome = execute(&store, None, &json!({"setting": "theme", "value": "dark"})).unwrap();
        assert!(outcome.success);
        assert_eq!(fs::read(store.path()).unwrap(), before);
        // Settings source too, including the nested path.
        execute(
            &store,
            None,
            &json!({"setting": "permissions.defaultMode", "value": "plan"}),
        )
        .unwrap();
        let before = fs::read(store.path()).unwrap();
        execute(
            &store,
            None,
            &json!({"setting": "permissions.defaultMode", "value": "plan"}),
        )
        .unwrap();
        assert_eq!(fs::read(store.path()).unwrap(), before);
    }

    #[test]
    fn result_json_keeps_the_legacy_field_names() {
        let outcome = ConfigOutcome {
            success: true,
            operation: Some("set".to_owned()),
            setting: Some("theme".to_owned()),
            value: None,
            previous_value: Some(json!("dark")),
            new_value: Some(json!("light")),
            error: None,
        };
        assert_eq!(
            outcome.to_json(),
            json!({
                "success": true,
                "operation": "set",
                "setting": "theme",
                "previousValue": "dark",
                "newValue": "light"
            })
        );
        let failure = ConfigOutcome {
            success: false,
            operation: None,
            setting: None,
            value: None,
            previous_value: None,
            new_value: None,
            error: Some("boom".to_owned()),
        };
        assert_eq!(
            failure.to_json(),
            json!({"success": false, "error": "boom"})
        );
        assert_eq!(failure.tool_result("x").content, "Error: boom");
        assert!(failure.tool_result("x").is_error);
    }

    #[test]
    fn definition_should_defer_like_legacy() {
        // `shouldDefer: true` (`ConfigTool.ts:86`) — carried as
        // `defer_loading` so ToolSearch puts this in the deferred pool.
        let definition = definition();
        assert_eq!(definition.name, "Config");
        assert!(
            definition.defer_loading,
            "shouldDefer: true on {}",
            definition.name
        );
    }
}
