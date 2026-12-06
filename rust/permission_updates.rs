//! Apply permission-host updates to their declared source and settings file.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{
    config::{self, SettingSource, SettingsPaths},
    permissions::{
        PermissionMode, PermissionRule, PermissionRuleBehavior, PermissionRuleSource, Permissions,
    },
};

#[derive(Clone, Debug)]
pub(crate) struct PermissionUpdate {
    pub(crate) source: PermissionRuleSource,
    settings_source: Option<SettingSource>,
    change: Change,
}

#[derive(Clone, Debug)]
enum Change {
    Rules {
        operation: String,
        behavior: PermissionRuleBehavior,
        rules: Vec<String>,
    },
    Mode(PermissionMode),
    Directories {
        add: bool,
        directories: Vec<String>,
    },
}

impl PermissionUpdate {
    pub(crate) fn parse(value: &Value) -> Result<Self> {
        ensure!(
            crate::permission_prompt::permission_update_is_valid(value),
            "invalid permission update"
        );
        let (source, settings_source) = match value["destination"].as_str() {
            Some("userSettings") => (
                PermissionRuleSource::UserSettings,
                Some(SettingSource::User),
            ),
            Some("projectSettings") => (
                PermissionRuleSource::ProjectSettings,
                Some(SettingSource::Project),
            ),
            Some("localSettings") => (
                PermissionRuleSource::LocalSettings,
                Some(SettingSource::Local),
            ),
            Some("session") => (PermissionRuleSource::Session, None),
            Some("cliArg") => (PermissionRuleSource::CliArg, None),
            _ => bail!("invalid permission update destination"),
        };
        let kind = value["type"]
            .as_str()
            .context("permission update requires a type")?;
        let change = match kind {
            "addRules" | "replaceRules" | "removeRules" => {
                let behavior = match value["behavior"].as_str() {
                    Some("allow") => PermissionRuleBehavior::Allow,
                    Some("deny") => PermissionRuleBehavior::Deny,
                    Some("ask") => PermissionRuleBehavior::Ask,
                    _ => bail!("invalid permission rule behavior"),
                };
                let rules = value["rules"]
                    .as_array()
                    .context("permission update requires rules")?
                    .iter()
                    .map(|rule| {
                        let tool = rule["toolName"]
                            .as_str()
                            .context("rule requires a tool name")?;
                        ensure!(
                            !tool.trim().is_empty(),
                            "permission rule tool name is empty"
                        );
                        Ok(config::permission_rule_to_string(
                            tool,
                            rule["ruleContent"].as_str(),
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?;
                Change::Rules {
                    operation: kind.to_owned(),
                    behavior,
                    rules,
                }
            }
            "setMode" => Change::Mode(
                PermissionMode::parse(value["mode"].as_str().unwrap_or_default())
                    .context("invalid permission mode")?,
            ),
            "addDirectories" | "removeDirectories" => {
                let directories = value["directories"]
                    .as_array()
                    .context("permission update requires directories")?
                    .iter()
                    .map(|directory| {
                        let directory = directory.as_str().context("directory must be a string")?;
                        ensure!(
                            !directory.trim().is_empty(),
                            "permission directory is empty"
                        );
                        Ok(directory.to_owned())
                    })
                    .collect::<Result<Vec<_>>>()?;
                Change::Directories {
                    add: kind == "addDirectories",
                    directories,
                }
            }
            _ => bail!("unsupported permission update"),
        };
        Ok(Self {
            source,
            settings_source,
            change,
        })
    }

    pub(crate) fn mode(&self) -> Option<PermissionMode> {
        match self.change {
            Change::Mode(mode) => Some(mode),
            _ => None,
        }
    }

    pub(crate) fn directories(&self) -> Option<(bool, &[String])> {
        match &self.change {
            Change::Directories { add, directories } => Some((*add, directories)),
            _ => None,
        }
    }

    pub(crate) fn apply_to_policy(&self, policy: &mut Permissions) {
        match &self.change {
            Change::Rules {
                operation,
                behavior,
                rules,
            } => {
                if operation != "addRules" {
                    policy.remove_source_rules(
                        self.source,
                        *behavior,
                        (operation == "removeRules").then_some(rules.as_slice()),
                    );
                }
                if operation != "removeRules" {
                    *policy =
                        policy.with_permission_rules(rules.iter().map(|rule| PermissionRule {
                            source: self.source,
                            behavior: *behavior,
                            rule: rule.clone(),
                        }));
                }
            }
            Change::Mode(mode) => policy.apply_mode(*mode),
            Change::Directories { .. } => {} // The executor owns workspace roots.
        }
    }

    pub(crate) fn persist(&self, paths: &SettingsPaths) -> Result<()> {
        let Some(source) = self.settings_source else {
            return Ok(());
        };
        let path = paths
            .settings_file_for(source)
            .context("permission destination has no settings file")?;
        let current: Value = match std::fs::read_to_string(&path) {
            Ok(text) if text.trim().is_empty() => json!({}),
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("invalid settings JSON at {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()));
            }
        };
        let update = match &self.change {
            Change::Rules {
                operation,
                behavior,
                rules,
            } => {
                let key = behavior.as_str();
                let mut effective: Vec<Value> = current["permissions"][key]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if operation == "replaceRules" {
                    effective.clear();
                }
                if operation == "removeRules" {
                    effective.retain(|rule| {
                        !rule
                            .as_str()
                            .is_some_and(|text| rules.iter().any(|rule| rule == text))
                    });
                } else {
                    for rule in rules {
                        let value = Value::String(rule.clone());
                        if !effective.contains(&value) {
                            effective.push(value);
                        }
                    }
                }
                json!({"permissions":{key:effective}})
            }
            Change::Mode(mode) => json!({"permissions":{"defaultMode":mode.as_str()}}),
            Change::Directories { add, directories } => {
                let mut effective = current["permissions"]["additionalDirectories"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if *add {
                    for directory in directories {
                        let value = Value::String(directory.clone());
                        if !effective.contains(&value) {
                            effective.push(value);
                        }
                    }
                } else {
                    effective.retain(|directory| {
                        !directory.as_str().is_some_and(|text| {
                            directories.iter().any(|directory| directory == text)
                        })
                    });
                }
                json!({"permissions":{"additionalDirectories":effective}})
            }
        };
        config::update_settings_for_source(paths, source, &update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        permissions::{PermissionContext, PermissionOutcome},
        tools::ToolCall,
    };

    fn update(kind: &str, source: &str, behavior: &str, tool: &str) -> PermissionUpdate {
        PermissionUpdate::parse(&json!({"type":kind,"destination":source,"behavior":behavior,"rules":[{"toolName":tool}]})).unwrap()
    }

    fn outcome(policy: &Permissions, tool: &str) -> PermissionOutcome {
        policy
            .decide_call(
                &ToolCall {
                    id: "update-test".into(),
                    name: tool.into(),
                    input: json!({"file_path":"notes.txt"}),
                },
                &PermissionContext::default(),
            )
            .outcome()
    }

    #[test]
    fn session_rules_can_be_added_replaced_and_removed() {
        let mut policy = Permissions::default();
        update("addRules", "session", "allow", "Write").apply_to_policy(&mut policy);
        assert_eq!(outcome(&policy, "Write"), PermissionOutcome::Allow);
        update("replaceRules", "session", "allow", "Edit").apply_to_policy(&mut policy);
        assert_eq!(outcome(&policy, "Write"), PermissionOutcome::NeedsApproval);
        assert_eq!(outcome(&policy, "Edit"), PermissionOutcome::Allow);
        update("removeRules", "session", "allow", "Edit").apply_to_policy(&mut policy);
        assert_eq!(outcome(&policy, "Edit"), PermissionOutcome::NeedsApproval);
    }

    #[test]
    fn session_removal_keeps_an_identical_managed_deny() {
        let mut policy = Permissions::default().with_permission_rules([PermissionRule {
            source: PermissionRuleSource::PolicySettings,
            behavior: PermissionRuleBehavior::Deny,
            rule: "Write".into(),
        }]);
        update("addRules", "session", "deny", "Write").apply_to_policy(&mut policy);
        update("removeRules", "session", "deny", "Write").apply_to_policy(&mut policy);
        assert_eq!(outcome(&policy, "Write"), PermissionOutcome::Deny);
    }

    #[test]
    fn persistent_updates_preserve_unrelated_settings_and_use_their_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = SettingsPaths::resolve().unwrap();
        paths.codeness_home = dir.path().join("user");
        paths.cwd = dir.path().join("project");
        config::update_settings_for_source(
            &paths,
            SettingSource::User,
            &json!({"model":"keep","permissions":{"deny":["Read(private/**)"]}}),
        )
        .unwrap();
        update("addRules", "userSettings", "allow", "Write")
            .persist(&paths)
            .unwrap();
        update("addRules", "userSettings", "allow", "Write")
            .persist(&paths)
            .unwrap();
        let saved: Value =
            serde_json::from_slice(&std::fs::read(paths.user_settings_file()).unwrap()).unwrap();
        assert_eq!(saved["model"], "keep");
        assert_eq!(saved["permissions"]["deny"], json!(["Read(private/**)"]));
        assert_eq!(saved["permissions"]["allow"], json!(["Write"]));
        assert!(
            !paths
                .project_settings_file(SettingSource::Project)
                .unwrap()
                .exists()
        );
        update("removeRules", "userSettings", "allow", "Write")
            .persist(&paths)
            .unwrap();
        let saved: Value =
            serde_json::from_slice(&std::fs::read(paths.user_settings_file()).unwrap()).unwrap();
        assert_eq!(saved["permissions"]["allow"], json!([]));
    }

    #[test]
    fn invalid_updates_do_not_change_permissions() {
        for value in [
            json!({"type":"addRules"}),
            json!({"type":"setMode","mode":"bypassPermissions","destination":"policySettings"}),
            json!({"type":"addRules","rules":[{"toolName":""}],"behavior":"allow","destination":"session"}),
        ] {
            assert!(PermissionUpdate::parse(&value).is_err());
        }
    }
}
