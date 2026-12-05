//! Plugin discovery, marketplace resolution, installation state and activation.
//!
//! Three layers, mirroring the legacy TypeScript modules:
//!
//! * **Discovery** (`load` / `discover`) reads `.claude-plugin/plugin.json`
//!   manifests into immutable descriptors.
//! * **Marketplace** (`load_marketplace_manifest`, `available_plugins`)
//!   resolves `known_marketplaces.json` plus the cached `marketplace.json`
//!   documents into a list of installable plugins.
//! * **Installation state** (`installed_plugins.json` V2 and the
//!   `enabledPlugins` map in `config.json`) records what is on disk and what is
//!   active, matching `src/utils/plugins/installedPluginsManager.ts` and
//!   `active_plugin_dirs`.
//!
//! Activation of a plugin's components (markdown commands, skills, stdio /
//! HTTP / SSE MCP servers, command and HTTP hooks) is validated and loaded
//! here. Components that need a runner this CLI does not have (LSP servers,
//! prompt/agent hooks) fail explicitly instead of being silently skipped.
use crate::fs_atomic::WriteOptions;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

pub const BUILTIN_MARKETPLACE_NAME: &str = "builtin";
/// Schema version written to `installed_plugins.json`, matching the legacy V2
/// file format.
pub const INSTALLED_PLUGINS_SCHEMA_VERSION: u32 = 2;

/// Upper bound for a plugin or marketplace manifest. Manifests are small
/// metadata documents; accepting an unbounded read lets a malformed local or
/// downloaded tree exhaust memory before validation ever sees it.
const MAX_PLUGIN_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
/// Upper bound for a hooks JSON document referenced by a plugin.
const MAX_PLUGIN_HOOKS_BYTES: u64 = 4 * 1024 * 1024;

// ---------------------------------------------------------------------------
// plugin manifests and discovery
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComponentAvailability {
    Available,
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginComponent {
    pub kind: String,
    pub source: String,
    pub availability: ComponentAvailability,
    pub activation: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginDependency {
    pub name: String,
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginDescriptor {
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub root: PathBuf,
    pub manifest: PathBuf,
    /// The manifest's `permissions` key, echoed for `plugin validate` output
    /// only. NOT a legacy manifest field (no `PluginManifestSchema` sub-schema
    /// declares it — see [`parse_permissions`] for the audit) and it gates
    /// nothing here or in legacy; it is stripped by the legacy schema.
    pub permissions: Vec<String>,
    pub dependencies: Vec<PluginDependency>,
    pub components: Vec<PluginComponent>,
    /// The parsed `author` object, matching `PluginAuthorSchema`.
    ///
    /// Only `name`/`email`/`url` survive: the schema is a plain `z.object`, so
    /// legacy's parsed value strips any other author key ([`parse_author`]).
    pub author: Option<Value>,
    /// Raw `homepage` / `repository` / `license` / `keywords`.
    pub metadata: PluginManifestMetadata,
    /// Raw `userConfig` schema, matching `PluginManifestUserConfigSchema`.
    pub user_config: Option<Value>,
    /// Allowlisted plugin settings (`plugin.settings`, `pluginLoader.ts:1761-1767`):
    /// `<root>/settings.json` wins over `manifest.settings`
    /// (`loadPluginSettings`, `pluginLoader.ts:1807-1849`) and only the `agent`
    /// key survives the allowlist (`PluginSettingsSchema`,
    /// `pluginLoader.ts:1776-1800`; `types.ts:775-781`). [`merge_plugin_settings`]
    /// is the legacy consumer of a loaded plugin list.
    pub settings: Option<Value>,
    /// Plugin id this descriptor was materialized under (`name@marketplace`).
    ///
    /// `--plugin-dir` plugins have none (legacy synthesizes `name@inline` at
    /// load time, which is deliberately *not* a real marketplace). The id is
    /// what keys the persistent data dir, the option storage, and the
    /// versioned cache, so installing from a marketplace records it.
    pub plugin_id: Option<String>,
}

/// Non-component manifest fields that `plugin validate` and the option storage
/// need verbatim (`schemas.ts:274-320`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginManifestMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginDiagnostic {
    pub path: PathBuf,
    pub message: String,
    /// Manifest field path the report is about (`ValidationError.path`).
    pub field: String,
    /// `'error'` | `'warning'`, so a caller can render both without guessing.
    pub severity: PluginDiagnosticSeverity,
    /// `PluginError.validationError` for the reports that have one — today the
    /// `lsp-config-invalid` family (`lspPluginIntegration.ts:77-104`). Legacy
    /// keeps this string *beside* the text it logs, and the two differ for a
    /// read/parse failure: the log says `Failed to read/parse …`, while the
    /// error object records `Failed to parse JSON: …`. `None` for the
    /// manifest/marketplace findings, whose legacy shape has no second string.
    pub validation_error: Option<String>,
    /// The `PluginError.type` tag for the rows legacy models as a union
    /// (`src/types/plugin.ts:73-122`). Today only the MCPB family carries one;
    /// the manifest/marketplace rows have no tag in legacy either.
    pub kind: Option<PluginDiagnosticKind>,
}

/// `PluginError.type` values reachable from the MCPB loader
/// (`mcpPluginIntegration.ts:95-123`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginDiagnosticKind {
    McpbDownloadFailed,
    McpbInvalidManifest,
    McpbExtractFailed,
}

/// Severity of a [`PluginDiagnostic`] as `claude plugin validate` renders them
/// in two separate blocks (`src/cli/handlers/plugins.ts:73-98`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginDiagnosticSeverity {
    Error,
    Warning,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiscoveryReport {
    pub plugins: Vec<PluginDescriptor>,
    pub diagnostics: Vec<PluginDiagnostic>,
}

#[derive(Deserialize)]
struct RawManifest {
    name: String,
    version: Option<String>,
    description: Option<String>,
    dependencies: Option<Value>,
    permissions: Option<Value>,
    commands: Option<Value>,
    skills: Option<Value>,
    hooks: Option<Value>,
    agents: Option<Value>,
    #[serde(rename = "mcpServers")]
    mcp_servers: Option<Value>,
    /// `lspServers` is the manifest field
    /// (`PluginManifestLspServerSchema`, `schemas.ts:797-820`). A bare `lsp`
    /// key is *not* a legacy field: unknown top-level keys are stripped by
    /// `PluginManifestSchema`, so a probe of `{"name":"p","lsp":{...}}`
    /// parses to `{"name":"p"}` — there is deliberately no alias here.
    #[serde(rename = "lspServers")]
    lsp_servers: Option<Value>,
    #[serde(rename = "outputStyles")]
    output_styles: Option<Value>,
    channels: Option<Value>,
    author: Option<Value>,
    homepage: Option<String>,
    repository: Option<String>,
    license: Option<String>,
    keywords: Option<Vec<String>>,
    #[serde(rename = "userConfig")]
    user_config: Option<Value>,
    settings: Option<Value>,
}

/// Expand one manifest component key into its components.
///
/// Legacy accepts three shapes for `commands` — a path, an array of paths, and
/// (commands only) an object mapping names to metadata
/// (`PluginManifestCommandsSchema`, `schemas.ts:428-451`); `agents`, `skills`
/// and `outputStyles` accept a path or an array (`:462-503`, `:486-506`,
/// `:509-525`). Before this expansion every one of those keys was funnelled
/// through the single-value [`relative_component`], whose `as_str()` fallback
/// turned any array into the kind's **default directory** — so
/// `{"commands": ["./extra/a.md"]}` loaded `commands/` and never read `extra/`.
///
/// The array form is exactly legacy's path loop
/// (`pluginLoader.ts:1508-1530` for commands, `validatePluginPaths`
/// `:1265-1307` for the rest): one component per listed path, in manifest
/// order, keeping only paths that exist. A missing or non-string entry is
/// dropped — legacy records a `path-not-found` *error* and still loads the
/// plugin (`:1287-1303`), it never throws — and duplicates collapse on the
/// resolved path, the key `isDuplicatePath` uses (`fsOperations.ts:187-198`),
/// so the same file listed twice loads once.
///
/// Only the four markdown components are expanded. `hooks`, `mcpServers`,
/// `lspServers` and `channels` are activation-driven and each already resolves
/// its own raw manifest value, so splitting them into several components here
/// would be inert at best and would multiply `/reload-plugins`'s per-component
/// hook count at worst (`commands.rs::reload_plugins_refresh`).
fn relative_components(root: &Path, kind: &str, value: &Value) -> Vec<PluginComponent> {
    if !matches!(kind, "commands" | "skills" | "agents" | "outputStyles") {
        return vec![relative_component(root, kind, value)];
    }
    let Value::Array(items) = value else {
        return vec![relative_component(root, kind, value)];
    };
    let mut seen = BTreeSet::new();
    let mut components = Vec::new();
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    for item in items {
        let Some(source) = item.as_str() else {
            continue;
        };
        // `canonicalize` doubles as the existence check: a path legacy's
        // `pathExists` would reject cannot be resolved and is skipped.
        let Ok(resolved) = root.join(source).canonicalize() else {
            continue;
        };
        if !resolved.starts_with(&canonical_root) {
            continue;
        }
        if !seen.insert(resolved) {
            continue;
        }
        components.push(relative_component(
            root,
            kind,
            &Value::String(source.to_owned()),
        ));
    }
    components
}

fn relative_component(root: &Path, kind: &str, value: &Value) -> PluginComponent {
    let source = value
        .as_str()
        .unwrap_or_else(|| match kind {
            "commands" => "commands/",
            "skills" => "skills/",
            "agents" => "agents/",
            "hooks" => "hooks/hooks.json",
            "outputStyles" => "output-styles/",
            "mcp" => "manifest",
            "lsp" => "manifest",
            "channels" => "manifest",
            _ => "manifest",
        })
        .to_owned();
    let path = root.join(&source);
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let escaped = path
        .canonicalize()
        .is_ok_and(|resolved| !resolved.starts_with(&canonical_root));
    let availability = if matches!(kind, "lsp" | "channels") {
        ComponentAvailability::Unavailable(format!(
            "{kind} activation is owned by the integration layer"
        ))
    } else if escaped {
        ComponentAvailability::Unavailable(format!(
            "component source escapes the plugin root: {source}"
        ))
    } else if path.exists() || value.is_object() || value.is_array() {
        ComponentAvailability::Available
    } else {
        ComponentAvailability::Unavailable(format!("component source does not exist: {source}"))
    };
    PluginComponent {
        kind: kind.to_owned(),
        source,
        availability,
        activation: "explicit-integration-required".into(),
    }
}

fn parse_dependencies(value: Option<Value>) -> Result<Vec<PluginDependency>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let values = value
        .as_array()
        .context("plugin dependencies must be an array")?;
    values
        .iter()
        .map(|entry| {
            // `DependencyRefSchema` (`schemas.ts:1367-1390`) normalizes every
            // accepted form down to a plain "name" or "name@mkt" string: the
            // trailing `@^1.2` range and the object form's `version` are both
            // silently dropped, and `{name, marketplace}` folds into
            // `name@marketplace`. Downstream (`qualifyDependency`,
            // `verifyAndDemote`) never sees a version.
            if let Some(raw) = entry.as_str() {
                let name = normalize_dependency_ref(raw)?;
                return Ok(PluginDependency {
                    name: name.to_owned(),
                    version: dependency_version_suffix(raw),
                });
            }
            let object = entry
                .as_object()
                .context("plugin dependency must be a string or object")?;
            let name = object
                .get("name")
                .and_then(Value::as_str)
                .context("plugin dependency name is missing")?;
            validate_dependency_name(name)?;
            let marketplace = object.get("marketplace").and_then(Value::as_str);
            if let Some(marketplace) = marketplace {
                validate_dependency_name(marketplace)?;
            }
            Ok(PluginDependency {
                name: match marketplace {
                    Some(marketplace) => format!("{name}@{marketplace}"),
                    None => name.to_owned(),
                },
                version: object
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// `DependencyRefSchema`'s `DEP_REF_REGEX` (`schemas.ts:1348`): a name, an
/// optional `@marketplace`, and an optional trailing `@^range` (which the
/// transform strips). Anything else is a schema error.
fn normalize_dependency_ref(raw: &str) -> Result<String> {
    validate_dependency_ref_chars(raw)?;
    Ok(raw
        .split_once("@^")
        .map_or_else(|| raw.to_owned(), |(head, _)| head.to_owned()))
}

/// The dropped `@^range`, kept only so `plugin validate` and the JSON listing
/// can show the author what they wrote.
fn dependency_version_suffix(raw: &str) -> Option<String> {
    raw.split_once("@^").map(|(_, range)| format!("^{range}"))
}

fn validate_dependency_ref_chars(value: &str) -> Result<()> {
    if !is_dependency_ref(value) {
        bail!("Dependency must be a plugin name, optionally qualified with @marketplace: {value}");
    }
    Ok(())
}

/// `DEP_REF_REGEX` (`schemas.ts:1348`),
/// `/^[a-z0-9][-a-z0-9._]*(@[a-z0-9][-a-z0-9._]*)?(@\^[^@]*)?$/i`, written as a
/// matcher instead of a compiled regex so the module stays regex-free.
fn is_dependency_ref(value: &str) -> bool {
    fn name_part(s: &str) -> bool {
        let mut chars = s.chars();
        matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
    }
    fn version_range(s: &str) -> bool {
        // `[^@]*` after the caret — the caret is required, the rest may be empty
        // (`plugin@mkt@^` is accepted and normalizes to `plugin@mkt`).
        s.starts_with('^') && !s.contains('@')
    }
    if name_part(value) {
        return true;
    }
    let Some((head, tail)) = value.split_once('@') else {
        return false;
    };
    if !name_part(head) {
        return false;
    }
    // `name@^range`
    if version_range(tail) {
        return true;
    }
    // `name@mkt` and `name@mkt@^range`
    match tail.split_once('@') {
        Some((marketplace, range)) => name_part(marketplace) && version_range(range),
        None => name_part(tail),
    }
}

fn validate_dependency_name(name: &str) -> Result<()> {
    if !is_dependency_name(name) {
        bail!("invalid plugin reference: {name}");
    }
    Ok(())
}

/// `/^[a-z0-9][-a-z0-9._]*$/i` — first char alphanumeric, rest alphanumeric or
/// one of `- . _`. Shared by the dependency parser and the manifest validator.
fn is_dependency_name(name: &str) -> bool {
    !name.is_empty()
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
}

/// Parse the manifest's `permissions` array for display only.
///
/// **This value gates nothing, and in legacy it is not even a field.**
/// `PluginManifestSchema` (`schemas.ts:884-898`) is the union of eleven
/// sub-schemas (Metadata, Hooks, Commands, Agents, Skills, OutputStyles,
/// Channels,
/// McpServer, LspServer, Settings, UserConfig); none of them declares
/// `permissions`, and `PluginManifestMetadataSchema` (`schemas.ts:274-320`) ends
/// at `dependencies`. Unknown top-level keys are then *silently stripped*
/// (`schemas.ts:875-882`), so a plugin.json carrying `permissions` loses the key
/// before any legacy code can read it — there is no consumer to be found: the
/// only `permission`-ish hits under `src/utils/plugins/` are the *ignored*
/// per-agent `permissionMode` frontmatter (`loadPluginAgents.ts:153-168`), hook
/// event names (`loadPluginHooks.ts`), and `toolPermissionContext` built from a
/// **skill's** `allowed-tools` frontmatter, never from the manifest
/// (`loadPluginCommands.ts:386-391`). `claude plugin validate` goes further and
/// *rejects* the key as an unrecognized field (`validatePlugin.ts:247` applies
/// `.strict()` locally for exactly this typo-feedback reason).
///
/// So an enforcement gate here would be a restriction legacy does not have,
/// and the real legacy constraints on third-party plugin code live elsewhere:
/// the install-time trust boundary (manifest-level hooks/mcpServers allowed,
/// per-agent-file escalation dropped), the *managed* policy surfaces
/// `strictPluginOnlyCustomization`/`isRestrictedToPluginOnly`
/// (`settings/pluginOnlyPolicy.ts:19-27` — which locks user/project sources to
/// plugin-only, the opposite polarity), `settings.permissions.allow/deny/ask`,
/// and `isPluginBlockedByPolicy` (`pluginPolicy.ts:17-20`).
///
/// Because legacy strips the key, a *non-conforming* shape must not fail the
/// load either: `"permissions": "read"` used to brick an otherwise-valid plugin
/// here (`discover`'s `Err` arm turns a `load` error into a dropped plugin)
/// while legacy loaded it happily. Malformed input is therefore discarded
/// leniently — a non-array yields nothing and non-string entries are dropped.
/// (Contrast a *real* field such as `keywords`, where legacy's schema does
/// require `string[]` and a type mismatch legitimately fails: stripping is
/// about unknown keys, not about excusing bad shapes on declared fields.)
fn parse_permissions(value: Option<Value>) -> Vec<String> {
    value
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// One legacy schema violation, flattened to the pair legacy prints for users:
/// `error.path.join('.')` and `error.message` (`formatZodErrors`,
/// `validatePlugin.ts:73-80`; the load path at `pluginLoader.ts:1186-1206`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestIssue {
    pub path: String,
    pub message: String,
}

impl ManifestIssue {
    /// `err.path.length > 0 ? `${err.path.join('.')}: ${err.message}` : err.message`
    pub fn render(&self) -> String {
        if self.path.is_empty() {
            self.message.clone()
        } else {
            format!("{}: {}", self.path, self.message)
        }
    }
}

/// `issues.map(…).join(', ')` — the tail of legacy's invalid-manifest error.
pub fn render_manifest_issues(issues: &[ManifestIssue]) -> String {
    issues
        .iter()
        .map(ManifestIssue::render)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A [`Violation`] as zod models it, before flattening to [`ManifestIssue`].
///
/// `soft` mirrors zod's `issue.continue` flag: format/min/refine failures keep
/// parsing (`continue: true`) while type, literal, key and union failures stop
/// the branch. `handleUnionResults` (`zod/v4/core/schemas.js:920-950`) uses that
/// distinction to decide whether a union reports `Invalid input` or the single
/// branch whose checks failed — which is why `mcpServers.a.command` surfaces
/// "Command cannot be empty" while `mcpServers` itself reports `Invalid input`
/// for an unknown-total failure. Matching it keeps the user-visible paths equal.
#[derive(Clone, Debug)]
struct Violation {
    path: Vec<String>,
    message: String,
    soft: bool,
}

impl Violation {
    fn hard(path: &[String], message: impl Into<String>) -> Self {
        Self {
            path: path.to_vec(),
            message: message.into(),
            soft: false,
        }
    }

    fn soft(path: &[String], message: impl Into<String>) -> Self {
        Self {
            path: path.to_vec(),
            message: message.into(),
            soft: true,
        }
    }
}

/// `HOOK_EVENTS` (`src/entrypoints/sdk/coreSchemas.ts:355-382`), the key set of
/// `HooksSchema` (`src/schemas/hooks.ts:211-213`).
const HOOK_EVENTS: [&str; 27] = [
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "Notification",
    "UserPromptSubmit",
    "SessionStart",
    "SessionEnd",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "PermissionRequest",
    "PermissionDenied",
    "Setup",
    "TeammateIdle",
    "TaskCreated",
    "TaskCompleted",
    "Elicitation",
    "ElicitationResult",
    "ConfigChange",
    "WorktreeCreate",
    "WorktreeRemove",
    "InstructionsLoaded",
    "CwdChanged",
    "FileChanged",
];

/// `PluginManifestSchema` (`schemas.ts:884-898`), hand-rolled.
///
/// Legacy parses `plugin.json` through this schema before any component is
/// read, and a failure means the plugin does not load at all
/// (`loadPluginManifest`, `pluginLoader.ts:1168-1206`). This port carries no
/// zod, so the checks below reproduce the schema branch by branch, including
/// the message zod emits and the resulting value where the schema coerces
/// (`mcpServers` `args: []`, `dependencies` normalization).
///
/// Covered: metadata (`name`, `version`, `description`, `author`, `homepage`,
/// `repository`, `license`, `keywords`, `dependencies`), `commands` (all three
/// arms plus `CommandMetadataSchema`'s source/content refine), `agents`,
/// `skills`, `outputStyles`, inline `hooks` (event enum, matchers, all four
/// hook kinds), inline `mcpServers` (all eight server kinds, including the
/// nested `oauth` block), `channels` (strict entries and their `userConfig`),
/// `settings`, and `userConfig` (identifier keys, strict options, the `default`
/// union).
///
/// Also covered, since the manifest spelling rules decide whether a plugin
/// loads at all: `RelativePath`'s `./` prefix and the `RelativeJSONPath`
/// (`.json`), `RelativeMarkdownPath` (`.md`), `McpbPath` (`.mcpb`/`.dxt`, local
/// or URL) and `RelativeCommandPath` (either) refinements
/// (`schemas.ts:159-203`), and the per-server fields of inline `lspServers`
/// records (`LspServerConfigSchema`, `:708-788`).
///
/// Residual: zod reports a union's nested issues only when every failing check
/// is a check (`continue: true`); an `invalid_type`, `invalid_key`,
/// `unrecognized_keys` or bad enum collapses the field to one `Invalid input`.
/// [`union_violations`] models that split with [`Violation::soft`], so a bad
/// inline server surfaces its exact message when it is a check failure (an
/// empty `command`, a space, an empty `extensionToLanguage`, a bad timeout) and
/// the field-level `lspServers: Invalid input` when it is a shape failure.
///
/// Unknown top-level keys are stripped, as legacy's `z.object` does — the
/// non-strict `PluginManifestSchema` note at `schemas.ts:875-882` is explicit
/// that only `userConfig` options, `channels` entries and `lspServers` configs
/// stay strict. `permissions` is therefore not validated at all.
pub fn validate_manifest_value(value: &Value) -> Vec<ManifestIssue> {
    validate_manifest_object(value)
        .into_iter()
        .map(|violation| ManifestIssue {
            path: violation.path.join("."),
            message: violation.message,
        })
        .collect()
}

fn validate_manifest_object(value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(&[], "object", Some(value))];
    };
    let mut issues = Vec::new();
    validate_manifest_name(object, &mut issues);
    for field in ["version", "description", "repository", "license"] {
        optional_string(object, field, &[], &mut issues);
    }
    if let Some(homepage) = object.get("homepage") {
        let path = child_path(&[], "homepage");
        match homepage.as_str() {
            None => issues.push(type_violation(&path, "string", Some(homepage))),
            Some(url) if !is_url(url) => issues.push(Violation::soft(&path, "Invalid URL")),
            Some(_) => {}
        }
    }
    if let Some(author) = object.get("author") {
        validate_author(author, &mut issues);
    }
    if let Some(keywords) = object.get("keywords") {
        validate_keywords(keywords, &mut issues);
    }
    if let Some(dependencies) = object.get("dependencies") {
        validate_dependencies(dependencies, &mut issues);
    }
    if let Some(hooks) = object.get("hooks") {
        issues.extend(validate_hooks(&["hooks".to_owned()], hooks));
    }
    if let Some(commands) = object.get("commands") {
        issues.extend(validate_commands(&["commands".to_owned()], commands));
    }
    if let Some(agents) = object.get("agents") {
        issues.extend(validate_path_or_paths(
            &["agents".to_owned()],
            agents,
            Some(".md"),
        ));
    }
    if let Some(skills) = object.get("skills") {
        issues.extend(validate_path_or_paths(&["skills".to_owned()], skills, None));
    }
    if let Some(output_styles) = object.get("outputStyles") {
        issues.extend(validate_path_or_paths(
            &["outputStyles".to_owned()],
            output_styles,
            None,
        ));
    }
    if let Some(channels) = object.get("channels") {
        issues.extend(validate_channels(&["channels".to_owned()], channels));
    }
    if let Some(mcp_servers) = object.get("mcpServers") {
        issues.extend(validate_mcp_servers(
            &["mcpServers".to_owned()],
            mcp_servers,
        ));
    }
    if let Some(lsp_servers) = object.get("lspServers") {
        issues.extend(validate_lsp_servers(
            &["lspServers".to_owned()],
            lsp_servers,
        ));
    }
    if let Some(settings) = object.get("settings") {
        let path = vec!["settings".to_owned()];
        if !settings.is_object() {
            issues.push(type_violation(&path, "record", Some(settings)));
        }
    }
    if let Some(user_config) = object.get("userConfig") {
        issues.extend(validate_user_config_record(
            &["userConfig".to_owned()],
            user_config,
            true,
        ));
    }
    issues
}

fn validate_manifest_name(object: &serde_json::Map<String, Value>, issues: &mut Vec<Violation>) {
    let path = vec!["name".to_owned()];
    let Some(value) = object.get("name") else {
        issues.push(type_violation(&path, "string", None));
        return;
    };
    let Some(name) = value.as_str() else {
        issues.push(type_violation(&path, "string", Some(value)));
        return;
    };
    // `.min(1, 'Plugin name cannot be empty')` then the kebab-case refinement.
    // Legacy rejects only spaces (`schemas.ts:276-285`) — other characters pass,
    // which is why `load` no longer applies the identifier charset here.
    if name.is_empty() {
        issues.push(Violation::soft(&path, "Plugin name cannot be empty"));
    } else if name.contains(' ') {
        issues.push(Violation::soft(
            &path,
            "Plugin name cannot contain spaces. Use kebab-case (e.g., \"my-plugin\")",
        ));
    }
}

fn validate_author(value: &Value, issues: &mut Vec<Violation>) {
    let path = vec!["author".to_owned()];
    let Some(author) = value.as_object() else {
        issues.push(type_violation(&path, "object", Some(value)));
        return;
    };
    let name_path = child_path(&path, "name");
    match author.get("name") {
        None => issues.push(type_violation(&name_path, "string", None)),
        Some(name) => match name.as_str() {
            None => issues.push(type_violation(&name_path, "string", Some(name))),
            Some("") => issues.push(Violation::soft(&name_path, "Author name cannot be empty")),
            Some(_) => {}
        },
    }
    for field in ["email", "url"] {
        optional_string(author, field, &path, issues);
    }
}

fn validate_keywords(value: &Value, issues: &mut Vec<Violation>) {
    let path = vec!["keywords".to_owned()];
    let Some(items) = value.as_array() else {
        issues.push(type_violation(&path, "array", Some(value)));
        return;
    };
    for (index, item) in items.iter().enumerate() {
        if !item.is_string() {
            issues.push(type_violation(
                &index_path(&path, index),
                "string",
                Some(item),
            ));
        }
    }
}

fn validate_dependencies(value: &Value, issues: &mut Vec<Violation>) {
    let path = vec!["dependencies".to_owned()];
    let Some(items) = value.as_array() else {
        issues.push(type_violation(&path, "array", Some(value)));
        return;
    };
    for (index, entry) in items.iter().enumerate() {
        // `DependencyRefSchema` is a union whose both arms end in `.transform()`,
        // so *every* failure — bad regex included — aborts both branches and the
        // union reports `Invalid input` at the element path
        // (`schemas.ts:1367-1395`; measured under bun for `['@bad']`, `['']`,
        // `[1]`, `[{name:'@bad'}]`).
        if !is_dependency_entry(entry) {
            issues.push(Violation::hard(&index_path(&path, index), "Invalid input"));
        }
    }
}

fn is_dependency_entry(value: &Value) -> bool {
    match value {
        Value::String(raw) => is_dependency_ref(raw),
        Value::Object(object) => {
            let Some(name) = object.get("name").and_then(Value::as_str) else {
                return false;
            };
            if !is_dependency_name(name) {
                return false;
            }
            match object.get("marketplace") {
                None => true,
                Some(Value::String(marketplace)) => is_dependency_name(marketplace),
                // `marketplace` is the only other declared field; the object is
                // `.loose()`, so unknown keys are ignored.
                Some(_) => false,
            }
        }
        _ => false,
    }
}

fn validate_hooks(path: &[String], value: &Value) -> Vec<Violation> {
    // `hooks` is a `RelativeJSONPath` (so `./x.json`), an inline `HooksSchema`
    // record, or an array of either (`schemas.ts:348-373`).
    union_violations(
        path,
        vec![
            match value.as_str() {
                Some(text) => relative_path_violations(path, text, Some(".json")),
                None => vec![type_violation(path, "string", Some(value))],
            },
            validate_hooks_record(path, value),
            match value.as_array() {
                Some(items) => items
                    .iter()
                    .enumerate()
                    .flat_map(|(index, item)| {
                        let entry = index_path(path, index);
                        union_violations(
                            &entry,
                            vec![
                                match item.as_str() {
                                    Some(text) => {
                                        relative_path_violations(&entry, text, Some(".json"))
                                    }
                                    None => {
                                        vec![type_violation(&entry, "string", Some(item))]
                                    }
                                },
                                validate_hooks_record(&entry, item),
                            ],
                        )
                    })
                    .collect(),
                None => vec![type_violation(path, "array", Some(value))],
            },
        ],
    )
}

fn validate_hooks_record(path: &[String], value: &Value) -> Vec<Violation> {
    // `HooksSchema` is `z.partialRecord(z.enum(HOOK_EVENTS), …)`: an unknown
    // event is `invalid_key` ("Invalid key in record") and a non-array value is
    // `expected array`.
    let Some(events) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    let mut issues = Vec::new();
    for (event, matchers) in events {
        let event_path = child_path(path, event);
        if !HOOK_EVENTS.contains(&event.as_str()) {
            issues.push(Violation::hard(&event_path, "Invalid key in record"));
            continue;
        }
        let Some(matchers) = matchers.as_array() else {
            issues.push(type_violation(&event_path, "array", Some(matchers)));
            continue;
        };
        for (index, matcher) in matchers.iter().enumerate() {
            issues.extend(validate_hook_matcher(
                &index_path(&event_path, index),
                matcher,
            ));
        }
    }
    issues
}

fn validate_hook_matcher(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(matcher) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    let mut issues = Vec::new();
    optional_string(matcher, "matcher", path, &mut issues);
    let hooks_path = child_path(path, "hooks");
    match matcher.get("hooks") {
        None => issues.push(type_violation(&hooks_path, "array", None)),
        Some(hooks) => match hooks.as_array() {
            None => issues.push(type_violation(&hooks_path, "array", Some(hooks))),
            Some(items) => {
                for (index, hook) in items.iter().enumerate() {
                    issues.extend(validate_hook_command(&index_path(&hooks_path, index), hook));
                }
            }
        },
    }
    issues
}

fn validate_hook_command(path: &[String], value: &Value) -> Vec<Violation> {
    union_violations(
        path,
        vec![
            validate_command_hook(path, value),
            validate_prompt_hook(path, value),
            validate_http_hook(path, value),
            validate_agent_hook(path, value),
        ],
    )
}

/// A hook/MCP `type` discriminator. A different literal aborts that union branch
/// (`invalid_value`), which is what makes a bad enum collapse to `Invalid input`.
fn discriminator_mismatch(
    object: &serde_json::Map<String, Value>,
    path: &[String],
    expected: &str,
) -> Option<Violation> {
    let type_path = child_path(path, "type");
    match object.get("type").and_then(Value::as_str) {
        Some(found) if found == expected => None,
        Some(_) => Some(Violation::hard(
            &type_path,
            format!("Invalid input: expected \"{expected}\""),
        )),
        None => Some(type_violation(&type_path, "string", None)),
    }
}

fn validate_command_hook(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(mismatch) = discriminator_mismatch(object, path, "command") {
        return vec![mismatch];
    }
    let mut issues = Vec::new();
    required_string(object, "command", path, &mut issues);
    optional_string(object, "if", path, &mut issues);
    if let Some(shell) = object.get("shell") {
        let shell_path = child_path(path, "shell");
        match shell.as_str() {
            Some("bash" | "powershell") => {}
            Some(_) => issues.push(Violation::hard(
                &shell_path,
                "Invalid option: expected one of \"bash\"|\"powershell\"",
            )),
            None => issues.push(type_violation(&shell_path, "string", Some(shell))),
        }
    }
    optional_positive_number(object, "timeout", path, &mut issues);
    optional_string(object, "statusMessage", path, &mut issues);
    optional_boolean(object, "once", path, &mut issues);
    optional_boolean(object, "async", path, &mut issues);
    optional_boolean(object, "asyncRewake", path, &mut issues);
    issues
}

fn validate_prompt_hook(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(mismatch) = discriminator_mismatch(object, path, "prompt") {
        return vec![mismatch];
    }
    let mut issues = Vec::new();
    required_string(object, "prompt", path, &mut issues);
    optional_string(object, "if", path, &mut issues);
    optional_positive_number(object, "timeout", path, &mut issues);
    optional_string(object, "model", path, &mut issues);
    optional_string(object, "statusMessage", path, &mut issues);
    optional_boolean(object, "once", path, &mut issues);
    issues
}

fn validate_http_hook(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(mismatch) = discriminator_mismatch(object, path, "http") {
        return vec![mismatch];
    }
    let mut issues = Vec::new();
    let url_path = child_path(path, "url");
    match object.get("url") {
        None => issues.push(type_violation(&url_path, "string", None)),
        Some(url) => match url.as_str() {
            None => issues.push(type_violation(&url_path, "string", Some(url))),
            Some(url) if !is_url(url) => issues.push(Violation::soft(&url_path, "Invalid URL")),
            Some(_) => {}
        },
    }
    optional_string(object, "if", path, &mut issues);
    optional_positive_number(object, "timeout", path, &mut issues);
    record_of_strings(object, "headers", path, &mut issues);
    array_of_strings(object, "allowedEnvVars", path, &mut issues);
    optional_string(object, "statusMessage", path, &mut issues);
    optional_boolean(object, "once", path, &mut issues);
    issues
}

fn validate_agent_hook(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(mismatch) = discriminator_mismatch(object, path, "agent") {
        return vec![mismatch];
    }
    let mut issues = Vec::new();
    required_string(object, "prompt", path, &mut issues);
    optional_string(object, "if", path, &mut issues);
    optional_positive_number(object, "timeout", path, &mut issues);
    optional_string(object, "model", path, &mut issues);
    optional_string(object, "statusMessage", path, &mut issues);
    optional_boolean(object, "once", path, &mut issues);
    issues
}

fn validate_commands(path: &[String], value: &Value) -> Vec<Violation> {
    union_violations(
        path,
        vec![
            // `RelativeCommandPath` is itself a union (`./x.md` or `./x`), so its
            // failures are `invalid_union` — hard — and collapse the outer union.
            match value.as_str() {
                Some(text) => relative_command_path(path, text),
                None => vec![type_violation(path, "string", Some(value))],
            },
            match value.as_array() {
                Some(items) => items
                    .iter()
                    .enumerate()
                    .flat_map(|(index, item)| {
                        let entry = index_path(path, index);
                        match item.as_str() {
                            Some(text) => relative_command_path(&entry, text),
                            None => vec![type_violation(&entry, "string", Some(item))],
                        }
                    })
                    .collect(),
                None => vec![type_violation(path, "array", Some(value))],
            },
            validate_command_metadata_record(path, value),
        ],
    )
}

fn validate_command_metadata_record(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(entries) = value.as_object() else {
        return vec![type_violation(path, "record", Some(value))];
    };
    let mut issues = Vec::new();
    for (name, metadata) in entries {
        let entry_path = child_path(path, name);
        let Some(metadata) = metadata.as_object() else {
            issues.push(type_violation(&entry_path, "object", Some(metadata)));
            continue;
        };
        for field in ["content", "description", "argumentHint", "model"] {
            optional_string(metadata, field, &entry_path, &mut issues);
        }
        match metadata.get("source") {
            None => {}
            Some(source) => {
                let source_path = child_path(&entry_path, "source");
                match source.as_str() {
                    None => issues.push(type_violation(&source_path, "string", Some(source))),
                    Some(text) => issues.extend(relative_command_path(&source_path, text)),
                }
            }
        }
        array_of_strings(metadata, "allowedTools", &entry_path, &mut issues);
        // `CommandMetadataSchema`'s refine runs on the parsed object, where an
        // absent optional is `undefined` and an empty string is falsy: exactly
        // one of the two must be truthy (`schemas.ts:409-415`). A shape failure
        // above aborts the branch, so this mirrors zod's ordering.
        let source = metadata.get("source").and_then(Value::as_str).unwrap_or("");
        let content = metadata
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("");
        if source.is_empty() == content.is_empty() {
            issues.push(Violation::soft(
                &entry_path,
                "Command must have either \"source\" (file path) or \"content\" (inline markdown), but not both",
            ));
        }
    }
    issues
}

/// `agents` (`.md`), `skills` and `outputStyles` (`./` only) accept a path or an
/// array of paths (`schemas.ts:460-524`). A bare spelling is a check failure on
/// the string arm, so zod reports it at the field (or at its array index) unless
/// the other arm aborts harder.
fn validate_path_or_paths(path: &[String], value: &Value, suffix: Option<&str>) -> Vec<Violation> {
    union_violations(
        path,
        vec![
            match value.as_str() {
                Some(text) => relative_path_violations(path, text, suffix),
                None => vec![type_violation(path, "string", Some(value))],
            },
            match value.as_array() {
                Some(items) => items
                    .iter()
                    .enumerate()
                    .flat_map(|(index, item)| {
                        let entry = index_path(path, index);
                        match item.as_str() {
                            Some(text) => relative_path_violations(&entry, text, suffix),
                            None => vec![type_violation(&entry, "string", Some(item))],
                        }
                    })
                    .collect(),
                None => vec![type_violation(path, "array", Some(value))],
            },
        ],
    )
}

fn validate_channels(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(entries) = value.as_array() else {
        return vec![type_violation(path, "array", Some(value))];
    };
    let mut issues = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let entry_path = index_path(path, index);
        let Some(object) = entry.as_object() else {
            issues.push(type_violation(&entry_path, "object", Some(entry)));
            continue;
        };
        let server_path = child_path(&entry_path, "server");
        match object.get("server") {
            None => issues.push(type_violation(&server_path, "string", None)),
            Some(server) => match server.as_str() {
                None => issues.push(type_violation(&server_path, "string", Some(server))),
                Some("") => issues.push(Violation::soft(
                    &server_path,
                    "Too small: expected string to have >=1 characters",
                )),
                Some(_) => {}
            },
        }
        optional_string(object, "displayName", &entry_path, &mut issues);
        if let Some(user_config) = object.get("userConfig") {
            issues.extend(validate_user_config_record(
                &child_path(&entry_path, "userConfig"),
                user_config,
                // `channels[].userConfig` is a plain string-keyed record; only
                // the top-level field constrains keys to identifiers
                // (`schemas.ts:688-694` vs `:632-654`).
                false,
            ));
        }
        issues.extend(unrecognized_keys(
            object,
            &entry_path,
            &["server", "displayName", "userConfig"],
        ));
    }
    issues
}

fn validate_user_config_record(
    path: &[String],
    value: &Value,
    identifier_keys: bool,
) -> Vec<Violation> {
    let Some(entries) = value.as_object() else {
        return vec![type_violation(path, "record", Some(value))];
    };
    let mut issues = Vec::new();
    for (key, option) in entries {
        let key_path = child_path(path, key);
        if identifier_keys && !is_user_config_key(key) {
            // zod discards the regex's custom message for `invalid_key` and
            // reports this one; measured against the real schema.
            issues.push(Violation::hard(&key_path, "Invalid key in record"));
            continue;
        }
        issues.extend(validate_user_config_option(&key_path, option));
    }
    issues
}

/// `/^[A-Za-z_]\w*$/` with JavaScript `\w` (`[A-Za-z0-9_]`).
fn is_user_config_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn validate_user_config_option(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    let mut issues = Vec::new();
    let type_path = child_path(path, "type");
    match object.get("type") {
        None => issues.push(type_violation(&type_path, "string", None)),
        Some(kind) => match kind.as_str() {
            Some("string" | "number" | "boolean" | "directory" | "file") => {}
            Some(_) => issues.push(Violation::hard(
                &type_path,
                "Invalid option: expected one of \"string\"|\"number\"|\"boolean\"|\"directory\"|\"file\"",
            )),
            None => issues.push(type_violation(&type_path, "string", Some(kind))),
        },
    }
    required_string(object, "title", path, &mut issues);
    required_string(object, "description", path, &mut issues);
    optional_boolean(object, "required", path, &mut issues);
    if let Some(default) = object.get("default") {
        issues.extend(validate_user_config_default(
            &child_path(path, "default"),
            default,
        ));
    }
    optional_boolean(object, "multiple", path, &mut issues);
    optional_boolean(object, "sensitive", path, &mut issues);
    optional_number(object, "min", path, &mut issues);
    optional_number(object, "max", path, &mut issues);
    issues.extend(unrecognized_keys(
        object,
        path,
        &[
            "type",
            "title",
            "description",
            "required",
            "default",
            "multiple",
            "sensitive",
            "min",
            "max",
        ],
    ));
    issues
}

fn validate_user_config_default(path: &[String], value: &Value) -> Vec<Violation> {
    union_violations(
        path,
        vec![
            string_branch(path, value),
            if value.is_number() {
                Vec::new()
            } else {
                vec![type_violation(path, "number", Some(value))]
            },
            if value.is_boolean() {
                Vec::new()
            } else {
                vec![type_violation(path, "boolean", Some(value))]
            },
            match value.as_array() {
                Some(items) => items
                    .iter()
                    .enumerate()
                    .filter_map(|(index, item)| {
                        (!item.is_string())
                            .then(|| type_violation(&index_path(path, index), "string", Some(item)))
                    })
                    .collect(),
                None => vec![type_violation(path, "array", Some(value))],
            },
        ],
    )
}

fn validate_mcp_servers(path: &[String], value: &Value) -> Vec<Violation> {
    // `mcpServers`: `RelativeJSONPath`, a `McpbPath` (`./x.mcpb`/`.dxt` or an
    // URL ending in those), a record of `McpServerConfigSchema`, or an array of
    // those (`schemas.ts:543-572`).
    union_violations(
        path,
        vec![
            match value.as_str() {
                Some(text) => relative_path_violations(path, text, Some(".json")),
                None => vec![type_violation(path, "string", Some(value))],
            },
            match value.as_str() {
                Some(text) => mcpb_path_violations(path, text),
                None => vec![type_violation(path, "string", Some(value))],
            },
            validate_mcp_server_record(path, value),
            match value.as_array() {
                Some(items) => items
                    .iter()
                    .enumerate()
                    .flat_map(|(index, item)| {
                        let entry = index_path(path, index);
                        union_violations(
                            &entry,
                            vec![
                                match item.as_str() {
                                    Some(text) => {
                                        relative_path_violations(&entry, text, Some(".json"))
                                    }
                                    None => vec![type_violation(&entry, "string", Some(item))],
                                },
                                match item.as_str() {
                                    Some(text) => mcpb_path_violations(&entry, text),
                                    None => vec![type_violation(&entry, "string", Some(item))],
                                },
                                validate_mcp_server_record(&entry, item),
                            ],
                        )
                    })
                    .collect(),
                None => vec![type_violation(path, "array", Some(value))],
            },
        ],
    )
}

fn validate_mcp_server_record(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(servers) = value.as_object() else {
        return vec![type_violation(path, "record", Some(value))];
    };
    let mut issues = Vec::new();
    for (name, config) in servers {
        issues.extend(validate_mcp_server_config(&child_path(path, name), config));
    }
    issues
}

fn validate_mcp_server_config(path: &[String], value: &Value) -> Vec<Violation> {
    // `McpServerConfigSchema` (`src/services/mcp/types.ts:25-121`): eight
    // `z.object` variants (unknown keys stripped) discriminated by `type`.
    // `stdio`'s `type` is optional for backwards compatibility.
    union_violations(
        path,
        vec![
            validate_mcp_stdio(path, value),
            validate_mcp_remote(path, value, "sse"),
            validate_mcp_ide(path, value, "sse-ide", false),
            validate_mcp_ide(path, value, "ws-ide", true),
            validate_mcp_remote(path, value, "http"),
            validate_mcp_remote(path, value, "ws"),
            validate_mcp_sdk(path, value),
            validate_mcp_claudeai_proxy(path, value),
        ],
    )
}

fn validate_mcp_stdio(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(kind) = object.get("type") {
        let kind_path = child_path(path, "type");
        if kind.as_str() != Some("stdio") {
            return vec![Violation::hard(
                &kind_path,
                "Invalid input: expected \"stdio\"",
            )];
        }
    }
    let mut issues = Vec::new();
    let command_path = child_path(path, "command");
    match object.get("command") {
        None => issues.push(type_violation(&command_path, "string", None)),
        Some(command) => match command.as_str() {
            None => issues.push(type_violation(&command_path, "string", Some(command))),
            Some("") => issues.push(Violation::soft(&command_path, "Command cannot be empty")),
            Some(_) => {}
        },
    }
    array_of_strings(object, "args", path, &mut issues);
    record_of_strings(object, "env", path, &mut issues);
    issues
}

/// `sse`, `http` and `ws` share `{ type, url, headers?, headersHelper? }`;
/// `sse` and `http` additionally carry `oauth`.
fn validate_mcp_remote(path: &[String], value: &Value, expected: &str) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(mismatch) = discriminator_mismatch(object, path, expected) {
        return vec![mismatch];
    }
    let mut issues = Vec::new();
    required_string(object, "url", path, &mut issues);
    record_of_strings(object, "headers", path, &mut issues);
    optional_string(object, "headersHelper", path, &mut issues);
    if matches!(expected, "sse" | "http")
        && let Some(oauth) = object.get("oauth")
    {
        issues.extend(validate_mcp_oauth(&child_path(path, "oauth"), oauth));
    }
    issues
}

fn validate_mcp_oauth(path: &[String], value: &Value) -> Vec<Violation> {
    // `McpOAuthConfigSchema` (`types.ts:41-56`).
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    let mut issues = Vec::new();
    optional_string(object, "clientId", path, &mut issues);
    optional_positive_integer(object, "callbackPort", path, &mut issues);
    if let Some(url) = object.get("authServerMetadataUrl") {
        let url_path = child_path(path, "authServerMetadataUrl");
        match url.as_str() {
            None => issues.push(type_violation(&url_path, "string", Some(url))),
            Some(url) => {
                // `.url().startsWith('https://')` runs both checks, so both
                // messages can appear for one value (measured).
                if !is_url(url) {
                    issues.push(Violation::soft(&url_path, "Invalid URL"));
                }
                if !url.starts_with("https://") {
                    issues.push(Violation::soft(
                        &url_path,
                        "authServerMetadataUrl must use https://",
                    ));
                }
            }
        }
    }
    optional_boolean(object, "xaa", path, &mut issues);
    issues
}

fn validate_mcp_ide(
    path: &[String],
    value: &Value,
    expected: &str,
    auth_token: bool,
) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(mismatch) = discriminator_mismatch(object, path, expected) {
        return vec![mismatch];
    }
    let mut issues = Vec::new();
    required_string(object, "url", path, &mut issues);
    required_string(object, "ideName", path, &mut issues);
    if auth_token {
        optional_string(object, "authToken", path, &mut issues);
    }
    optional_boolean(object, "ideRunningInWindows", path, &mut issues);
    issues
}

fn validate_mcp_sdk(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(mismatch) = discriminator_mismatch(object, path, "sdk") {
        return vec![mismatch];
    }
    let mut issues = Vec::new();
    required_string(object, "name", path, &mut issues);
    issues
}

fn validate_mcp_claudeai_proxy(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    if let Some(mismatch) = discriminator_mismatch(object, path, "claudeai-proxy") {
        return vec![mismatch];
    }
    let mut issues = Vec::new();
    required_string(object, "url", path, &mut issues);
    required_string(object, "id", path, &mut issues);
    issues
}

fn validate_lsp_servers(path: &[String], value: &Value) -> Vec<Violation> {
    // `lspServers`: `RelativeJSONPath`, a record of `LspServerConfigSchema`, or
    // an array of either (`schemas.ts:797-820`). The per-server field rules are
    // enforced here — at load — because legacy's manifest parse is the only gate
    // an inline entry ever passes through.
    union_violations(
        path,
        vec![
            match value.as_str() {
                Some(text) => relative_path_violations(path, text, Some(".json")),
                None => vec![type_violation(path, "string", Some(value))],
            },
            validate_lsp_record(path, value),
            match value.as_array() {
                Some(items) => items
                    .iter()
                    .enumerate()
                    .flat_map(|(index, item)| {
                        let entry = index_path(path, index);
                        union_violations(
                            &entry,
                            vec![
                                match item.as_str() {
                                    Some(text) => {
                                        relative_path_violations(&entry, text, Some(".json"))
                                    }
                                    None => vec![type_violation(&entry, "string", Some(item))],
                                },
                                validate_lsp_record(&entry, item),
                            ],
                        )
                    })
                    .collect(),
                None => vec![type_violation(path, "array", Some(value))],
            },
        ],
    )
}

fn validate_lsp_record(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(servers) = value.as_object() else {
        return vec![type_violation(path, "record", Some(value))];
    };
    let mut issues = Vec::new();
    for (name, config) in servers {
        issues.extend(validate_lsp_server_config(&child_path(path, name), config));
    }
    issues
}

/// `LspServerConfigSchema` (`schemas.ts:708-788`), field for field, in zod's
/// message spelling.
///
/// The `soft`/`hard` split is load-bearing: `command: ""`, a spaced command, an
/// empty `extensionToLanguage`, a bad extension *value* and a non-positive
/// timeout are all checks (`continue: true`), so zod reports them at their exact
/// path even through the enclosing `lspServers` union. Every shape failure —
/// missing `command`, an unknown key, a transport outside the enum, an extension
/// key without its dot — aborts the record arm and collapses the field to
/// `lspServers: Invalid input`. Both behaviours are measured against the real
/// schema, not inferred.
fn validate_lsp_server_config(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(object) = value.as_object() else {
        return vec![type_violation(path, "object", Some(value))];
    };
    let mut issues = Vec::new();
    let command_path = child_path(path, "command");
    match object.get("command") {
        None => issues.push(type_violation(&command_path, "string", None)),
        Some(command) => match command.as_str() {
            None => issues.push(type_violation(&command_path, "string", Some(command))),
            Some("") => issues.push(Violation::soft(
                &command_path,
                "Too small: expected string to have >=1 characters",
            )),
            // `cmd.includes(' ') && !cmd.startsWith('/')`: commands with spaces
            // must use `args` instead (`schemas.ts:713-725`).
            Some(text) if text.contains(' ') && !text.starts_with('/') => {
                issues.push(Violation::soft(
                    &command_path,
                    "Command should not contain spaces. Use args array for arguments.",
                ));
            }
            Some(_) => {}
        },
    }
    if let Some(args) = object.get("args") {
        let args_path = child_path(path, "args");
        match args.as_array() {
            None => issues.push(type_violation(&args_path, "array", Some(args))),
            Some(items) => {
                for (index, item) in items.iter().enumerate() {
                    let item_path = index_path(&args_path, index);
                    match item.as_str() {
                        None => issues.push(type_violation(&item_path, "string", Some(item))),
                        Some("") => issues.push(Violation::soft(
                            &item_path,
                            "Too small: expected string to have >=1 characters",
                        )),
                        Some(_) => {}
                    }
                }
            }
        }
    }
    let extensions_path = child_path(path, "extensionToLanguage");
    match object.get("extensionToLanguage") {
        None => issues.push(type_violation(&extensions_path, "record", None)),
        Some(Value::Object(entries)) => {
            for (extension, language) in entries {
                let entry_path = child_path(&extensions_path, extension);
                // `fileExtension()`: `.min(2)` plus `.startsWith('.')`. The
                // record reports one `invalid_key` for the key and skips the
                // value, however many key checks failed (`schemas.js`
                // `$ZodRecord`), so the message never names the rule.
                if extension.chars().count() < 2 || !extension.starts_with('.') {
                    issues.push(Violation::hard(&entry_path, "Invalid key in record"));
                    continue;
                }
                match language.as_str() {
                    None => issues.push(type_violation(&entry_path, "string", Some(language))),
                    Some("") => issues.push(Violation::soft(
                        &entry_path,
                        "Too small: expected string to have >=1 characters",
                    )),
                    Some(_) => {}
                }
            }
            if entries.is_empty() {
                issues.push(Violation::soft(
                    &extensions_path,
                    "extensionToLanguage must have at least one mapping",
                ));
            }
        }
        Some(other) => issues.push(type_violation(&extensions_path, "record", Some(other))),
    }
    if let Some(transport) = object.get("transport")
        && !matches!(transport.as_str(), Some("stdio" | "socket"))
    {
        // `z.enum` outside its values is `invalid_value` — hard, so the whole
        // field collapses even though the message is precise.
        issues.push(Violation::hard(
            &child_path(path, "transport"),
            "Invalid option: expected one of \"stdio\"|\"socket\"",
        ));
    }
    record_of_strings(object, "env", path, &mut issues);
    optional_string(object, "workspaceFolder", path, &mut issues);
    optional_positive_integer(object, "startupTimeout", path, &mut issues);
    optional_positive_integer(object, "shutdownTimeout", path, &mut issues);
    optional_boolean(object, "restartOnCrash", path, &mut issues);
    if let Some(restarts) = object.get("maxRestarts") {
        let restarts_path = child_path(path, "maxRestarts");
        match restarts.as_f64() {
            None => issues.push(type_violation(&restarts_path, "number", Some(restarts))),
            Some(number) if number.fract() != 0.0 => {
                issues.push(type_violation(&restarts_path, "int", Some(restarts)))
            }
            Some(number) if number < 0.0 => issues.push(Violation::soft(
                &restarts_path,
                "Too small: expected number to be >=0",
            )),
            Some(_) => {}
        }
    }
    issues.extend(unrecognized_keys(
        object,
        path,
        &[
            "command",
            "args",
            "extensionToLanguage",
            "transport",
            "env",
            "initializationOptions",
            "settings",
            "workspaceFolder",
            "startupTimeout",
            "shutdownTimeout",
            "restartOnCrash",
            "maxRestarts",
        ],
    ));
    issues
}

fn is_url(value: &str) -> bool {
    // `z.string().url()` is WHATWG `URL.canParse` in zod v4. Written by hand
    // because this port carries no `url` crate: a scheme, no whitespace, and a
    // host for the special schemes is enough to match every case the schema
    // accepts in practice (`mailto:`/`urn:` pass, `//x`/`https://`/`a b` fail).
    let Some((scheme, rest)) = value.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let scheme_ok = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok || rest.is_empty() || value.chars().any(char::is_whitespace) {
        return false;
    }
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "ws" | "wss" | "ftp" => rest
            .strip_prefix("//")
            .and_then(|authority| authority.split(['/', '?', '#']).next())
            .is_some_and(|host| !host.is_empty()),
        "file" => rest.starts_with("//"),
        _ => true,
    }
}

fn json_type_name(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn type_violation(path: &[String], expected: &str, value: Option<&Value>) -> Violation {
    Violation::hard(
        path,
        format!(
            "Invalid input: expected {expected}, received {}",
            json_type_name(value)
        ),
    )
}

fn child_path(path: &[String], key: &str) -> Vec<String> {
    let mut child = path.to_vec();
    child.push(key.to_owned());
    child
}

fn index_path(path: &[String], index: usize) -> Vec<String> {
    child_path(path, &index.to_string())
}

/// A bare `string` arm of a union: succeeds for strings, hard-fails otherwise.
fn string_branch(path: &[String], value: &Value) -> Vec<Violation> {
    if value.is_string() {
        Vec::new()
    } else {
        vec![type_violation(path, "string", Some(value))]
    }
}

/// `RelativePath` (`schemas.ts:162`) plus an optional `endsWith` suffix.
///
/// `startsWith`/`endsWith` are checks (`continue: true`), so they are `soft`:
/// zod collects both and can still surface them through an enclosing union,
/// which is why `agents: "agents/a.txt"` reports two messages and
/// `skills: "skills"` reports one.
fn relative_path_violations(path: &[String], value: &str, suffix: Option<&str>) -> Vec<Violation> {
    let mut issues = Vec::new();
    if !value.starts_with("./") {
        issues.push(Violation::soft(
            path,
            "Invalid string: must start with \"./\"",
        ));
    }
    if let Some(suffix) = suffix
        && !value.ends_with(suffix)
    {
        issues.push(Violation::soft(
            path,
            format!("Invalid string: must end with \"{suffix}\""),
        ));
    }
    issues
}

/// `RelativeCommandPath` (`schemas.ts:198-203`): a `.md` path or any relative
/// path. Both arms fail on their checks for a bare spelling, so the inner union
/// is hard and `commands` collapses to `Invalid input` — the message zod prints
/// for a bare command path.
fn relative_command_path(path: &[String], value: &str) -> Vec<Violation> {
    union_violations(
        path,
        vec![
            relative_path_violations(path, value, Some(".md")),
            relative_path_violations(path, value, None),
        ],
    )
}

/// `McpbPath` (`schemas.ts:173-188`): a `./x.mcpb`/`.dxt` local path or a URL
/// ending in either. Each arm carries the same checks, so a failure on both
/// (bare, or a URL with the wrong suffix) is a hard inner union; the outer
/// `mcpServers` union then falls back to the `RelativeJSONPath` message.
fn mcpb_path_violations(path: &[String], value: &str) -> Vec<Violation> {
    let suffix_ok = value.ends_with(".mcpb") || value.ends_with(".dxt");
    let mut local = relative_path_violations(path, value, None);
    if !suffix_ok {
        local.push(Violation::soft(
            path,
            "MCPB file path must end with .mcpb or .dxt",
        ));
    }
    let mut remote = Vec::new();
    if !is_url(value) {
        remote.push(Violation::soft(path, "Invalid URL"));
    }
    if !suffix_ok {
        remote.push(Violation::soft(
            path,
            "MCPB URL must end with .mcpb or .dxt",
        ));
    }
    union_violations(path, vec![local, remote])
}

/// zod's `handleUnionResults`: first success wins; if exactly one branch failed
/// only in its checks (`soft`), that branch's issues are the user-visible ones;
/// otherwise the union reports `Invalid input` at its own path.
fn union_violations(path: &[String], branches: Vec<Vec<Violation>>) -> Vec<Violation> {
    if branches.iter().any(Vec::is_empty) {
        return Vec::new();
    }
    let mut soft = branches
        .iter()
        .filter(|issues| issues.iter().all(|issue| issue.soft));
    let first = soft.next();
    let second = soft.next();
    match (first, second) {
        (Some(only), None) => only.clone(),
        _ => vec![Violation::hard(path, "Invalid input")],
    }
}

fn required_string(
    object: &serde_json::Map<String, Value>,
    field: &str,
    path: &[String],
    issues: &mut Vec<Violation>,
) {
    let field_path = child_path(path, field);
    match object.get(field) {
        None => issues.push(type_violation(&field_path, "string", None)),
        Some(value) => {
            if !value.is_string() {
                issues.push(type_violation(&field_path, "string", Some(value)));
            }
        }
    }
}

fn optional_string(
    object: &serde_json::Map<String, Value>,
    field: &str,
    path: &[String],
    issues: &mut Vec<Violation>,
) {
    if let Some(value) = object.get(field)
        && !value.is_string()
    {
        issues.push(type_violation(
            &child_path(path, field),
            "string",
            Some(value),
        ));
    }
}

fn optional_boolean(
    object: &serde_json::Map<String, Value>,
    field: &str,
    path: &[String],
    issues: &mut Vec<Violation>,
) {
    if let Some(value) = object.get(field)
        && !value.is_boolean()
    {
        issues.push(type_violation(
            &child_path(path, field),
            "boolean",
            Some(value),
        ));
    }
}

fn optional_number(
    object: &serde_json::Map<String, Value>,
    field: &str,
    path: &[String],
    issues: &mut Vec<Violation>,
) {
    if let Some(value) = object.get(field)
        && !value.is_number()
    {
        issues.push(type_violation(
            &child_path(path, field),
            "number",
            Some(value),
        ));
    }
}

/// `z.number().positive()`: a non-number is a type failure, a non-positive
/// number is a check failure ("Too small: expected number to be >0").
fn optional_positive_number(
    object: &serde_json::Map<String, Value>,
    field: &str,
    path: &[String],
    issues: &mut Vec<Violation>,
) {
    let Some(value) = object.get(field) else {
        return;
    };
    let field_path = child_path(path, field);
    let Some(number) = value.as_f64() else {
        issues.push(type_violation(&field_path, "number", Some(value)));
        return;
    };
    if number <= 0.0 {
        issues.push(Violation::soft(
            &field_path,
            "Too small: expected number to be >0",
        ));
    }
}

/// `z.number().int().positive()`.
fn optional_positive_integer(
    object: &serde_json::Map<String, Value>,
    field: &str,
    path: &[String],
    issues: &mut Vec<Violation>,
) {
    let Some(value) = object.get(field) else {
        return;
    };
    let field_path = child_path(path, field);
    let Some(number) = value.as_f64() else {
        issues.push(type_violation(&field_path, "number", Some(value)));
        return;
    };
    if number.fract() != 0.0 {
        issues.push(type_violation(&field_path, "int", Some(value)));
    } else if number <= 0.0 {
        issues.push(Violation::soft(
            &field_path,
            "Too small: expected number to be >0",
        ));
    }
}

fn array_of_strings(
    object: &serde_json::Map<String, Value>,
    field: &str,
    path: &[String],
    issues: &mut Vec<Violation>,
) {
    let Some(value) = object.get(field) else {
        return;
    };
    let field_path = child_path(path, field);
    let Some(items) = value.as_array() else {
        issues.push(type_violation(&field_path, "array", Some(value)));
        return;
    };
    for (index, item) in items.iter().enumerate() {
        if !item.is_string() {
            issues.push(type_violation(
                &index_path(&field_path, index),
                "string",
                Some(item),
            ));
        }
    }
}

fn record_of_strings(
    object: &serde_json::Map<String, Value>,
    field: &str,
    path: &[String],
    issues: &mut Vec<Violation>,
) {
    let Some(value) = object.get(field) else {
        return;
    };
    let field_path = child_path(path, field);
    let Some(entries) = value.as_object() else {
        issues.push(type_violation(&field_path, "record", Some(value)));
        return;
    };
    for (key, entry) in entries {
        if !entry.is_string() {
            issues.push(type_violation(
                &child_path(&field_path, key),
                "string",
                Some(entry),
            ));
        }
    }
}

/// `strictObject`'s `unrecognized_keys`, with zod's singular/plural wording.
fn unrecognized_keys(
    object: &serde_json::Map<String, Value>,
    path: &[String],
    allowed: &[&str],
) -> Vec<Violation> {
    let keys = object
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .map(|key| format!("\"{key}\""))
        .collect::<Vec<_>>();
    match keys.len() {
        0 => Vec::new(),
        1 => vec![Violation::hard(
            path,
            format!("Unrecognized key: {}", keys[0]),
        )],
        _ => vec![Violation::hard(
            path,
            format!("Unrecognized keys: {}", keys.join(", ")),
        )],
    }
}

/// `PluginAuthorSchema` (`schemas.ts:251-266`): a plain `z.object({name, email?,
/// url?})`, **not** `.passthrough()`, so legacy's *parsed* value never carries
/// an author key outside those three. Probed with
/// `PluginAuthorSchema().safeParse({name:'Tester',email:'t@example.com',
/// url:'https://e.x','x-extra':1,twitter:'@t'}).data`, which is exactly
/// `{name:'Tester',email:'t@example.com',url:'https://e.x'}`.
///
/// [`validate_manifest_value`] has already rejected a non-object author and a
/// non-string `email`/`url` by the time [`load`] gets here, so an absent field
/// and a mistyped one are both "not in the parsed value"; the fallbacks only
/// matter for callers that build a descriptor from a manifest they did not
/// validate.
fn parse_author(value: Option<&Value>) -> Option<Value> {
    let author = value?.as_object()?;
    let mut parsed = serde_json::Map::new();
    for field in ["name", "email", "url"] {
        if let Some(text) = author.get(field).and_then(Value::as_str) {
            parsed.insert(field.to_owned(), Value::String(text.to_owned()));
        }
    }
    Some(Value::Object(parsed))
}

pub fn load(directory: &Path) -> Result<PluginDescriptor> {
    let manifest = if directory.is_file() {
        directory.to_path_buf()
    } else {
        directory.join(".claude-plugin/plugin.json")
    };
    if directory.is_dir() {
        let root = directory
            .canonicalize()
            .with_context(|| format!("could not resolve plugin root {}", directory.display()))?;
        let resolved_manifest = manifest
            .canonicalize()
            .with_context(|| format!("plugin manifest is missing: {}", manifest.display()))?;
        if !resolved_manifest.starts_with(&root) {
            bail!(
                "plugin manifest escaped the plugin root: {}",
                manifest.display()
            );
        }
    }
    let text = read_text_with_limit(&manifest, MAX_PLUGIN_MANIFEST_BYTES, "plugin manifest")?;
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        anyhow::anyhow!(
            "Plugin {} has a corrupt manifest file at {}.\n\nJSON parse error: {error}",
            manifest_label(&manifest),
            manifest.display()
        )
    })?;
    // `loadPluginManifest` (`pluginLoader.ts:1168-1206`): schema first, then the
    // descriptor. Legacy throws
    // `Plugin <name> has an invalid manifest file at <path>.\n\nValidation errors: <path>: <message>, …`
    // and the plugin never loads at all.
    let issues = validate_manifest_value(&value);
    if !issues.is_empty() {
        bail!(
            "Plugin {} has an invalid manifest file at {}.\n\nValidation errors: {}",
            manifest_plugin_name(&value, &manifest),
            manifest.display(),
            render_manifest_issues(&issues)
        );
    }
    let raw: RawManifest = serde_json::from_value(value)
        .with_context(|| format!("invalid plugin manifest {}", manifest.display()))?;
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let mut components = Vec::new();
    for (kind, value) in [
        ("commands", raw.commands),
        ("skills", raw.skills),
        ("agents", raw.agents),
        ("hooks", raw.hooks),
        ("outputStyles", raw.output_styles),
        ("channels", raw.channels),
        ("mcp", raw.mcp_servers),
        ("lsp", raw.lsp_servers),
    ] {
        if let Some(value) = value {
            components.extend(relative_components(&root, kind, &value));
        }
    }
    Ok(PluginDescriptor {
        author: parse_author(raw.author.as_ref()),
        metadata: PluginManifestMetadata {
            homepage: raw.homepage,
            repository: raw.repository,
            license: raw.license,
            keywords: raw.keywords.unwrap_or_default(),
        },
        user_config: raw.user_config,
        settings: load_plugin_settings(&root, raw.settings.as_ref()),
        plugin_id: None,
        name: raw.name,
        version: raw.version,
        description: raw.description,
        root,
        manifest,
        permissions: parse_permissions(raw.permissions),
        dependencies: parse_dependencies(raw.dependencies)?,
        components,
    })
}

/// Directory name of the plugin a manifest path belongs to, for the *corrupt*
/// manifest line when the manifest's own `name` cannot be read.
fn manifest_label(manifest: &Path) -> String {
    manifest
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| manifest.display().to_string())
}

/// `pluginName` in legacy's invalid-manifest line. `loadPluginManifest` takes it
/// from the caller (the directory being loaded), but the manifest's own name is
/// the same value once the name field parsed; fall back to the directory when it
/// did not.
fn manifest_plugin_name(value: &Value, manifest: &Path) -> String {
    value
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| manifest_label(manifest))
}

/// Strict variant for `claude plugin validate`, which calls
/// `PluginManifestSchema().strict()` locally to turn unknown top-level keys into
/// errors (`validatePlugin.ts:243-247`) even though the load path strips them.
/// Same messages; only unknown top-level keys differ.
pub fn validate_manifest_value_strict(value: &Value) -> Vec<ManifestIssue> {
    let Some(object) = value.as_object() else {
        return validate_manifest_value(value);
    };
    let parser_fields = [
        "name",
        "version",
        "description",
        "author",
        "homepage",
        "repository",
        "license",
        "keywords",
        "dependencies",
        "hooks",
        "commands",
        "agents",
        "skills",
        "outputStyles",
        "channels",
        "mcpServers",
        "lspServers",
        "settings",
        "userConfig",
    ];
    // `permissions` is not a legacy field either; the validator command strips
    // marketplace-only keys but flags `permissions` as unrecognized, which is
    // exactly what `.strict()` does here.
    let mut issues = validate_manifest_value(value);
    issues.extend(
        unrecognized_keys(object, &[], &parser_fields)
            .into_iter()
            .map(|violation| ManifestIssue {
                path: violation.path.join("."),
                message: violation.message,
            }),
    );
    issues
}

/// Validate a plugin or marketplace *identifier* component (a directory name).
///
/// Manifest `name` fields are validated by [`validate_manifest_value`] instead:
/// legacy's schema rejects only empty names and spaces (`schemas.ts:276-285`),
/// while identifiers keep the historical charset restriction this port uses to
/// decide whether a directory name is an id at all (`derive_plugin_id`).
fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.contains(' ')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("plugin name must be nonempty and contain only letters, numbers, '-', '_' or '.'")
    }
    Ok(())
}

/// Allowlist filter for plugin settings (`parsePluginSettings`,
/// `pluginLoader.ts:1788-1800`).
///
/// `PluginSettingsSchema` is `SettingsSchema().pick({agent: true}).strip()`
/// (`pluginLoader.ts:1776-1782`), and `agent` is an optional *string*
/// (`types.ts:775-781`). So the only document that survives is
/// `{"agent": "<string>"}`; a document without `agent` keeps nothing
/// (`undefined`), and a non-string `agent` or a non-object document fails the
/// schema and drops the whole document.
fn plugin_settings_allowlist(raw: &Value) -> Option<Value> {
    match raw.as_object()?.get("agent") {
        Some(Value::String(agent)) => Some(serde_json::json!({ "agent": agent })),
        _ => None,
    }
}

/// `loadPluginSettings` (`pluginLoader.ts:1802-1849`): `<root>/settings.json`
/// takes priority over `manifest.settings`; both go through the allowlist and
/// anything filtered out yields `None`.
///
/// Legacy logs a debug/warn line for a missing-but-inaccessible or unparseable
/// `settings.json` (`pluginLoader.ts:1825-1833`) and falls through to the
/// manifest either way; this module has no logger, so the fallback is silent
/// like the `isFsInaccessible` branch.
pub fn load_plugin_settings(root: &Path, manifest_settings: Option<&Value>) -> Option<Value> {
    let settings_json = root.join("settings.json");
    if let Ok(content) = fs::read_to_string(&settings_json)
        && let Ok(parsed) = serde_json::from_str::<Value>(&content)
        && let Some(filtered) = plugin_settings_allowlist(&parsed)
    {
        return Some(filtered);
    }
    manifest_settings.and_then(plugin_settings_allowlist)
}

/// `mergePluginSettings` (`pluginLoader.ts:3250-3275`): later plugins override
/// earlier ones for the same key, and `None` means no plugin carried settings.
///
/// Legacy installs the merged record as the base layer of the settings cascade
/// (`cachePluginSettings`, `pluginLoader.ts:3281-3295`), which is what makes
/// plugin `agent` settings effective. Wiring that layer is deliberately left to
/// the caller that owns the session settings; legacy logs an override line per
/// clobbered key, which this module cannot do.
pub fn merge_plugin_settings(descriptors: &[PluginDescriptor]) -> Option<Value> {
    let mut merged: Option<serde_json::Map<String, Value>> = None;
    for descriptor in descriptors {
        let Some(entries) = descriptor.settings.as_ref().and_then(Value::as_object) else {
            continue;
        };
        let merged = merged.get_or_insert_with(serde_json::Map::new);
        for (key, value) in entries {
            merged.insert(key.clone(), value.clone());
        }
    }
    merged.map(Value::Object)
}

/// `getVersionedCachePathIn` (`pluginLoader.ts:139-166`): the version-scoped
/// cache directory under any base plugins dir (the primary one, or a seed).
///
/// ```text
/// {baseDir}/cache/{sanitizedMarketplace}/{sanitizedPlugin}/{sanitizedVersion}
/// ```
///
/// Three different sanitizer character classes, all reproduced exactly:
/// marketplace and plugin use `[^a-zA-Z0-9\-_]` → `-`, and the version uses the
/// wider `[^a-zA-Z0-9\-_.]` → `-` so a real semver `1.2.3` survives while path
/// traversal through `..`/`.` segments still gets flattened. Legacy parses the
/// id leniently (no validation) and applies two `||` fallbacks — a missing
/// marketplace becomes `'unknown'`, an empty plugin name falls back to the whole
/// id — so this function never errors on a malformed id; it sanitizes it.
///
/// The join is Node's `path.join`, which **normalizes** the segments it is
/// given: empty segments and `.` are dropped and `..` pops the previous
/// component. That is observable, and the legacy probe
/// (`getVersionedCachePathIn('BASE', 'demo@tools', '..')`) returns
/// `BASE/cache/tools` — *not* `BASE/cache/tools/demo/..` — while a version of
/// `.` returns `BASE/cache/tools/demo`. Only the **version** component can
/// contain `.`/`..` at all (the other two sanitizers map every `.` to `-`), so
/// a hostile manifest version such as `..` resolves to the marketplace level in
/// legacy, and must resolve there here as well, because the string is recorded
/// as `installPath` and compared against the sweep's literal directory paths.
pub fn get_versioned_cache_path_in(base_dir: &Path, plugin_id: &str, version: &str) -> PathBuf {
    let (name, marketplace) = split_plugin_id_lenient(plugin_id);
    let sanitized_marketplace = sanitize_cache_component(
        marketplace
            .filter(|value| !value.is_empty())
            .unwrap_or("unknown"),
        false,
    );
    // `pluginName || pluginId` (`pluginLoader.ts:154`): an id with no name part
    // sanitizes the whole id rather than an empty segment.
    let plugin_component = if name.is_empty() { plugin_id } else { name };
    let sanitized_plugin = sanitize_cache_component(plugin_component, false);
    let sanitized_version = sanitize_cache_component(version, true);
    let mut path = base_dir.join(PLUGIN_CACHE_SUBDIR);
    for component in [sanitized_marketplace, sanitized_plugin, sanitized_version] {
        // `path.join` semantics for the three segments the two sanitizers can
        // still produce: `''` (an id with no plugin part), and — from the
        // version class alone — `.` and `..`.
        match component.as_str() {
            "" | "." => {}
            ".." => {
                path.pop();
            }
            _ => path.push(component),
        }
    }
    path
}

/// `getVersionedCachePath` (`pluginLoader.ts:172-177`) for a given plugins dir.
pub fn get_versioned_cache_path(plugins_dir: &Path, plugin_id: &str, version: &str) -> PathBuf {
    get_versioned_cache_path_in(plugins_dir, plugin_id, version)
}

/// `getVersionedZipCachePath` (`pluginLoader.ts:183-188`): the same path with
/// `.zip` appended — the reason an unsuppressed directory sweep would destroy
/// the cache (`cacheUtils.ts:75-80`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_versioned_zip_cache_path(plugins_dir: &Path, plugin_id: &str, version: &str) -> PathBuf {
    let mut path = get_versioned_cache_path(plugins_dir, plugin_id, version).into_os_string();
    path.push(".zip");
    PathBuf::from(path)
}

/// `parsePluginIdentifier` (`pluginIdentifier.ts:51-57`) in its *lenient* form:
/// `split('@')` takes only the first two fields, so `a@b@c` yields
/// `{name:'a', marketplace:'b'}` and the third segment is dropped. No
/// validation — unlike [`parse_plugin_identifier`], which is the gate used by
/// the install/uninstall surface.
fn split_plugin_id_lenient(identifier: &str) -> (&str, Option<&str>) {
    match identifier.split_once('@') {
        Some((name, marketplace)) => (name, marketplace.split('@').next()),
        None => (identifier, None),
    }
}

/// Legacy `replace(/[^a-zA-Z0-9\-_]/g, '-')`, plus the extra `.` when
/// `allow_dot` is set (the version component only).
///
/// The legacy regex has no `u` flag, so it runs over **UTF-16 code units**: an
/// astral character (an emoji, a flag pair) is a surrogate pair and becomes
/// **two** dashes, while a BMP character such as `é` becomes one. Probe
/// (`getVersionedCachePathIn('BASE','a😀@m','1')` under bun) returns
/// `BASE\cache\m\a--\1`, and `pluginDataDirPath('demo😀@tools')` returns
/// `demo---tools`. Iterating `chars()` would produce one dash and a path
/// neither legacy nor a legacy-written state file would agree with.
fn sanitize_cache_component(value: &str, allow_dot: bool) -> String {
    value
        .encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(ascii)
                if ascii.is_ascii_alphanumeric()
                    || matches!(ascii, b'-' | b'_')
                    || (allow_dot && ascii == b'.') =>
            {
                ascii as char
            }
            _ => '-',
        })
        .collect()
}

/// Validate a plugin or marketplace identifier (`name@marketplace`).
pub fn parse_plugin_identifier(identifier: &str) -> Result<(String, String)> {
    let (plugin, marketplace) = identifier
        .split_once('@')
        .with_context(|| format!("plugin identifier is invalid: {identifier}"))?;
    validate_name(plugin)?;
    validate_name(marketplace)?;
    Ok((plugin.to_owned(), marketplace.to_owned()))
}

/// Derive the id a candidate directory is materialized under.
///
/// Three shapes reach this function, and legacy gives each a `source`:
///
/// * a **version-cache** content directory —
///   `cache/{sanitizedMarketplace}/{sanitizedPlugin}/{sanitizedVersion}`
///   ([`get_versioned_cache_path_in`]) — whose *name* is the version, so the id
///   is rebuilt from the two levels above it ([`plugin_id_from_cache_layout`]).
///   The id is what keys the persistent data dir, the stored options and the
///   version cache (`pluginDirectories.ts:99`, `pluginOptionsStorage.ts:340`,
///   `pluginLoader.ts:176`).
/// * a **pre-switch** flat directory, named `{name}@{marketplace}` (the shape
///   [`legacy_install_root`] documents), so the directory name *is* the id.
/// * a **`--plugin-dir` / project-level** directory, whose name is arbitrary —
///   legacy loads those through `loadSessionOnlyPlugins` and sets
///   `plugin.source = \`${plugin.name}@inline\`` from the *manifest* name
///   (`pluginLoader.ts:2965`, after replacing the `${dirName}@inline`
///   placeholder at `:2959`). `inline` is the sentinel
///   `qualifyDependency` refuses to build ids against
///   (`dependencyResolver.ts:44`), so nothing downstream can mistake it for a
///   real marketplace.
fn derive_plugin_id(candidate: &Path, name: &str) -> String {
    let directory_name = candidate
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    if directory_name.contains('@') && parse_plugin_identifier(&directory_name).is_ok() {
        return directory_name;
    }
    // A version-cache directory is named after the *version*, so the id comes
    // from elsewhere: the two path levels above it.
    if let Some(identifier) = plugin_id_from_cache_layout(candidate) {
        return identifier;
    }
    build_plugin_id(name, Some(INLINE_MARKETPLACE))
}

/// Rebuild the marketplace id a `cache/{m}/{p}/{v}` content directory was
/// installed under, from its path shape.
///
/// The names are the sanitized forms (`pluginLoader.ts:145-152` maps
/// `[^a-zA-Z0-9\-_]` to `-`), so an id whose plugin or marketplace contained a
/// dot comes back with `-` in its place — a known loss, and the only honest
/// answer available, because legacy never derives an id from a path at all (it
/// reads the `enabledPlugins` key and looks up `installPath`,
/// `pluginLoader.ts:2051-2059`) and `discover` is handed directories, not ids.
/// Returning the sanitized id still beats `name@inline`, which would claim the
/// plugin came from a `--plugin-dir` and would then be rejected by
/// `qualifyDependency` (`dependencyResolver.ts:44`).
fn plugin_id_from_cache_layout(candidate: &Path) -> Option<String> {
    let plugin_dir = candidate.parent()?;
    let marketplace_dir = plugin_dir.parent()?;
    let cache_dir = marketplace_dir.parent()?;
    if cache_dir.file_name()? != PLUGIN_CACHE_SUBDIR {
        return None;
    }
    let plugin = plugin_dir.file_name()?.to_string_lossy().into_owned();
    let marketplace = marketplace_dir.file_name()?.to_string_lossy().into_owned();
    let identifier = format!("{plugin}@{marketplace}");
    parse_plugin_identifier(&identifier)
        .ok()
        .map(|_| identifier)
}

pub fn discover(directories: &[PathBuf]) -> DiscoveryReport {
    let mut report = DiscoveryReport::default();
    let mut names = BTreeSet::new();
    for directory in directories {
        let candidates = plugin_candidates(directory);
        for candidate in candidates {
            match load(&candidate) {
                Ok(descriptor) if !names.insert(descriptor.name.clone()) => {
                    report.diagnostics.push(PluginDiagnostic {
                        path: candidate,
                        message: format!("duplicate plugin name: {}", descriptor.name),
                        field: String::new(),
                        severity: PluginDiagnosticSeverity::Error,
                        validation_error: None,
                        kind: None,
                    })
                }
                Ok(mut descriptor) => {
                    descriptor.plugin_id = Some(derive_plugin_id(&candidate, &descriptor.name));
                    report.plugins.push(descriptor)
                }
                Err(error) => report.diagnostics.push(PluginDiagnostic {
                    path: candidate,
                    message: error.to_string(),
                    field: String::new(),
                    severity: PluginDiagnosticSeverity::Error,
                    validation_error: None,
                    kind: None,
                }),
            }
        }
    }
    report.plugins.sort_by(|a, b| a.name.cmp(&b.name));
    report
}

/// Materialize a descriptor under the id it was loaded as.
///
/// Legacy `createPluginFromPath` sets `LoadedPlugin.source` to the
/// `name@marketplace` id (`pluginLoader.ts:874`, and for `--plugin-dir` plugins
/// `plugin.source = \`${plugin.name}@inline\`` at `pluginLoader.ts:2965`, after
/// the temporary `${dirName}@inline` is replaced by the real manifest name).
/// That string is the key for the persistent data dir
/// (`pluginDirectories.ts:99`), the stored options
/// (`pluginOptionsStorage.ts:340`), and the version-scoped cache
/// (`pluginLoader.ts:176`), so `load()` alone cannot produce it — the caller
/// knows the marketplace, `load()` only knows the manifest.
///
/// Rewrites nothing but the id, which is why it takes `&mut self`-free shape.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn with_plugin_id(mut descriptor: PluginDescriptor, plugin_id: &str) -> PluginDescriptor {
    descriptor.plugin_id = Some(plugin_id.to_owned());
    descriptor
}

/// Inline (`--plugin-dir`) marketplace sentinel — `dependencyResolver.ts:25`
/// `INLINE_MARKETPLACE`. It is *not* a real marketplace: `qualifyDependency`
/// (`dependencyResolver.ts:44`) deliberately leaves bare dependencies
/// unqualified when the declaring plugin is `@inline`, because fabricating
/// `dep@inline` could never match an installed id.
pub const INLINE_MARKETPLACE: &str = "inline";

/// `buildPluginId` (`pluginIdentifier.ts:65-67`): `name@marketplace`, or the
/// bare `name` when there is no marketplace.
pub fn build_plugin_id(name: &str, marketplace: Option<&str>) -> String {
    match marketplace {
        Some(marketplace) if !marketplace.is_empty() => format!("{name}@{marketplace}"),
        _ => name.to_owned(),
    }
}

/// `plugin.source` for a `--plugin-dir` plugin: `{manifest name}@inline`
/// (`pluginLoader.ts:2965`), where the name comes from the manifest and *not*
/// from the directory name (`:2959` is only the pre-manifest placeholder).
pub fn inline_plugin_id(descriptor: &PluginDescriptor) -> String {
    build_plugin_id(&descriptor.name, Some(INLINE_MARKETPLACE))
}

pub fn plugin_candidates(directory: &Path) -> Vec<PathBuf> {
    if directory.join(".claude-plugin/plugin.json").is_file() {
        return vec![directory.to_path_buf()];
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.join(".claude-plugin/plugin.json").is_file() {
            candidates.push(path);
        } else if entry.file_name() == PLUGIN_CACHE_SUBDIR {
            // Legacy content layout: `cache/{marketplace}/{plugin}/{version}`
            // (`pluginLoader.ts:139-166`), walked the same three levels the
            // orphan sweep walks (`cacheUtils.ts:96-112`). Two loops deep
            // because the version directory is the plugin root; the
            // `{version}.zip` siblings of zip-cache mode fail the manifest
            // check below and are ignored, which is why the sweep skips them.
            for marketplace in read_subdirs(&path) {
                if is_transaction_directory(&marketplace) {
                    continue;
                }
                let marketplace_path = path.join(marketplace);
                for plugin in read_subdirs(&marketplace_path) {
                    if is_transaction_directory(&plugin) {
                        continue;
                    }
                    let plugin_path = marketplace_path.join(plugin);
                    candidates.extend(
                        read_subdirs(&plugin_path)
                            .into_iter()
                            .filter(|version| !is_transaction_directory(version))
                            .map(|version| plugin_path.join(version))
                            .filter(|version| version.join(".claude-plugin/plugin.json").is_file()),
                    );
                }
            }
        } else if entry.file_name() == LEGACY_INSTALL_SUBDIR {
            // Pre-refactor installs live one level below this directory. Only
            // read here — nothing writes it any more (see
            // [`legacy_install_root`]) — so a tree whose migration failed
            // still surfaces in `plugin list` instead of vanishing. Keep the
            // recursion narrow so arbitrary nested project data is never
            // interpreted as plugin roots.
            candidates.extend(
                fs::read_dir(path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.join(".claude-plugin/plugin.json").is_file()),
            );
        }
    }
    candidates
}

fn is_transaction_directory(name: &str) -> bool {
    name.starts_with(".stage-") || name.starts_with(".replaced-")
}

/// Return user-callable plugin skills as metadata. Only a plugin's own
/// canonical skills directory is read; execution and permission checks remain
/// with the session integration. Names are qualified to avoid project clashes.
pub fn plugin_skills(descriptor: &PluginDescriptor) -> Result<Vec<crate::skills::SkillDocument>> {
    let root = descriptor
        .root
        .canonicalize()
        .context("plugin root disappeared")?;
    let mut documents = Vec::new();
    for component in descriptor
        .components
        .iter()
        .filter(|component| component.kind == "skills")
    {
        if !matches!(component.availability, ComponentAvailability::Available) {
            bail!(
                "plugin {} skills are not available: {}",
                descriptor.name,
                component.source
            );
        }
        let source = root
            .join(&component.source)
            .canonicalize()
            .with_context(|| format!("plugin skill source disappeared: {}", component.source))?;
        if !source.starts_with(&root) || !source.is_dir() {
            bail!("plugin skill source must be a directory inside the plugin root");
        }
        for document in crate::skills::discover(&[source.clone()]) {
            if !document.path.starts_with(&source) {
                bail!("plugin skill path escaped its source directory");
            }
            if document.metadata.user_invocable {
                documents.push(document);
            }
        }
    }
    documents.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
    Ok(documents)
}

pub fn invoke_plugin_skill(
    descriptor: &PluginDescriptor,
    name: &str,
    arguments: &str,
) -> Result<crate::skills::SkillInvocation> {
    let document = plugin_skills(descriptor)?
        .into_iter()
        .find(|document| document.metadata.name == name)
        .with_context(|| format!("plugin {} skill not found: {name}", descriptor.name))?;
    let mut invocation = document.invoke(arguments)?;
    invocation.name = format!("{}:{}", descriptor.name, invocation.name);
    Ok(invocation)
}

/// Validate the component subset the Rust CLI can activate.
///
/// Markdown commands, `SKILL.md` files, local stdio/HTTP/SSE MCP servers, and
/// command/HTTP hooks can be activated after canonical-path validation. LSP
/// servers, channels, and prompt/agent hooks require their own integration
/// runner and must not be silently treated as active.
pub fn validate_prompt_activation(descriptor: &PluginDescriptor) -> Result<()> {
    for component in &descriptor.components {
        match component.kind.as_str() {
            "commands" | "skills" | "agents" | "outputStyles"
                if matches!(component.availability, ComponentAvailability::Available) => {}
            "commands" | "skills" | "agents" | "outputStyles" => {
                bail!(
                    "plugin {} {} component is unavailable: {}",
                    descriptor.name,
                    component.kind,
                    component.source
                );
            }
            "mcp" => {
                load_plugin_mcp_servers(descriptor)?;
            }
            "hooks" => {
                load_plugin_hooks(descriptor)?;
            }
            other => {
                bail!(
                    "plugin {} component activation is unavailable for {other}",
                    descriptor.name
                );
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// plugin MCP servers (stdio, HTTP, SSE)
// ---------------------------------------------------------------------------

/// Collect the MCP servers a plugin declares, in every transport the Rust CLI
/// speaks.
///
/// Claude plugins may put server definitions in `.mcp.json`, in a manifest
/// `mcpServers` object, in a relative JSON file referenced by that field, or in
/// a local `.mcpb` / `.dxt` bundle ([`load_mcpb_bundle`]). A remote `mcpServers`
/// URL remains an explicit error because this CLI has no bundle download path.
///
/// Bundle failures are reported by
/// [`load_plugin_mcp_servers_with_diagnostics`] and skip that one source, the
/// way legacy's per-bundle `try/catch` (`mcpPluginIntegration.ts:39-123`)
/// records a `PluginError` and keeps loading the plugin's other servers.
pub fn load_plugin_mcp_servers(
    descriptor: &PluginDescriptor,
) -> Result<Vec<crate::mcp::McpServerEntry>> {
    Ok(load_plugin_mcp_servers_with_diagnostics(descriptor)?.0)
}

/// [`load_plugin_mcp_servers`] plus the per-bundle diagnostics legacy collects
/// into its `PluginError[]`. A malformed bundle never aborts the plugin's other
/// MCP servers; the message here is the legacy-shaped error from
/// [`load_mcpb_bundle`].
pub fn load_plugin_mcp_servers_with_diagnostics(
    descriptor: &PluginDescriptor,
) -> Result<(Vec<crate::mcp::McpServerEntry>, Vec<PluginDiagnostic>)> {
    let root = descriptor
        .root
        .canonicalize()
        .context("plugin root disappeared")?;
    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(&descriptor.manifest)
            .with_context(|| format!("could not read {}", descriptor.manifest.display()))?,
    )
    .with_context(|| format!("invalid plugin manifest {}", descriptor.manifest.display()))?;

    let mut servers = BTreeMap::<String, Value>::new();
    let mut diagnostics = Vec::new();
    let default_path = root.join(".mcp.json");
    if default_path.is_file() {
        merge_mcp_file(&root, &default_path, &mut servers, &mut diagnostics)?;
    }
    if let Some(spec) = manifest.get("mcpServers") {
        merge_mcp_spec(&root, spec, &mut servers, &mut diagnostics)?;
    }

    let mut entries = Vec::new();
    for (server_name, value) in servers {
        let object = value
            .as_object()
            .with_context(|| format!("plugin MCP server '{server_name}' must be an object"))?;
        // Legacy `addPluginScopeToServers` names plugin servers
        // `plugin:{plugin}:{server}`; `normalizeNameForMCP` then renders the
        // colons as underscores when the public tool name is built, so the
        // model sees `mcp__plugin_demo_fixture__fixture_echo`.
        let qualified = format!("plugin:{}:{}", descriptor.name, server_name);
        let mut scoped = value.clone();
        scoped
            .as_object_mut()
            .context("plugin MCP server must be an object")?
            .insert("name".into(), Value::String(qualified.clone()));
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("stdio");
        let entry = match kind {
            "stdio" => {
                if object
                    .get("command")
                    .and_then(Value::as_str)
                    .is_none_or(|command| command.trim().is_empty())
                {
                    bail!(
                        "plugin {} MCP server '{}' must define a stdio command",
                        descriptor.name,
                        server_name
                    );
                }
                crate::mcp::McpServerEntry::Stdio(
                    serde_json::from_value(scoped).context("invalid plugin stdio MCP config")?,
                )
            }
            "http" => crate::mcp::McpServerEntry::Http(
                serde_json::from_value(scoped).context("invalid plugin HTTP MCP config")?,
            ),
            "sse" => crate::mcp::McpServerEntry::Sse(
                serde_json::from_value(scoped).context("invalid plugin SSE MCP config")?,
            ),
            other => bail!(
                "plugin {} MCP server '{}' uses unsupported transport '{}'",
                descriptor.name,
                server_name,
                other
            ),
        };
        entries.push(entry);
    }
    Ok((entries, diagnostics))
}

/// Stdio-only view of a plugin's MCP servers, retained for callers that have
/// not yet moved to [`load_plugin_mcp_servers`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn load_stdio_mcp_configs(
    descriptor: &PluginDescriptor,
) -> Result<Vec<crate::mcp::McpServerConfig>> {
    let mut configs = Vec::new();
    for entry in load_plugin_mcp_servers(descriptor)? {
        match entry {
            crate::mcp::McpServerEntry::Stdio(config) => configs.push(config),
            other => bail!(
                "plugin {} MCP server '{}' uses transport '{}'; use load_plugin_mcp_servers",
                descriptor.name,
                other.name(),
                other.transport_label()
            ),
        }
    }
    Ok(configs)
}

fn merge_mcp_spec(
    root: &Path,
    spec: &Value,
    servers: &mut BTreeMap<String, Value>,
    diagnostics: &mut Vec<PluginDiagnostic>,
) -> Result<()> {
    match spec {
        Value::String(path) => {
            // A `.mcpb`/`.dxt` URL is the only URL form legacy treats as
            // installable (`isMcpbSource`, `mcpbHandler.ts:79-82`); every
            // other remote URL stays an explicit error.
            if path.ends_with(".mcpb") || path.ends_with(".dxt") {
                return merge_mcp_bundle(root, path, servers, diagnostics);
            }
            if path.contains("://") {
                bail!("plugin MCP remote URL sources are unavailable: {path}");
            }
            let file = safe_plugin_path(root, path)?;
            merge_mcp_file(root, &file, servers, diagnostics)
        }
        Value::Array(items) => {
            for item in items {
                merge_mcp_spec(root, item, servers, diagnostics)?;
            }
            Ok(())
        }
        Value::Object(entries) => {
            for (name, value) in entries {
                servers.insert(name.clone(), value.clone());
            }
            Ok(())
        }
        _ => bail!("plugin mcpServers must be an object, array, or relative JSON path"),
    }
}

fn merge_mcp_file(
    root: &Path,
    path: &Path,
    servers: &mut BTreeMap<String, Value>,
    diagnostics: &mut Vec<PluginDiagnostic>,
) -> Result<()> {
    let path = path.canonicalize()?;
    if !path.starts_with(root) || !path.is_file() {
        bail!("plugin MCP config must be a file inside the plugin root");
    }
    let value: Value = serde_json::from_str(&fs::read_to_string(&path)?)
        .with_context(|| format!("invalid plugin MCP config {}", path.display()))?;
    let spec = value.get("mcpServers").unwrap_or(&value);
    merge_mcp_spec(root, spec, servers, diagnostics)
}

/// Merge one `.mcpb` / `.dxt` source. Legacy's `loadMcpServersFromMcpb`
/// (`mcpPluginIntegration.ts:34-124`) catches every failure for one bundle,
/// pushes a `PluginError` and returns `null`; this mirrors that radius: the
/// bundle contributes nothing and its siblings still load. A bundle whose
/// manifest declares required `user_config` returns legacy's `needs-config`
/// status, which is also a skip (the server is withheld until the user saves
/// the values) and not an error.
fn merge_mcp_bundle(
    root: &Path,
    source: &str,
    servers: &mut BTreeMap<String, Value>,
    diagnostics: &mut Vec<PluginDiagnostic>,
) -> Result<()> {
    match load_mcpb_bundle(root, source, None) {
        Ok(McpbBundleOutcome::Ready(bundle)) => {
            servers.insert(bundle.server_name, bundle.config);
        }
        Ok(McpbBundleOutcome::NeedsConfig(needs)) => {
            crate::log_debug(&needs.prompt_message(source));
        }
        Err(error) => diagnostics.push(mcpb_diagnostic(root, source, &error)),
    }
    Ok(())
}

fn mcpb_diagnostic(root: &Path, source: &str, error: &anyhow::Error) -> PluginDiagnostic {
    let message = error.to_string();
    PluginDiagnostic {
        path: root.join(source),
        field: "mcpServers".to_owned(),
        severity: PluginDiagnosticSeverity::Error,
        validation_error: Some(message.clone()),
        kind: Some(mcpb_failure_kind(source, &message)),
        message,
    }
}

/// `loadMcpServersFromMcpb`'s error classification (`mcpPluginIntegration.ts:95-123`):
/// a failed download, a manifest/configuration fault, or an extraction fault.
pub fn mcpb_failure_kind(source: &str, message: &str) -> PluginDiagnosticKind {
    let remote = source.starts_with("http://") || source.starts_with("https://");
    if remote && (message.contains("download") || message.contains("network")) {
        PluginDiagnosticKind::McpbDownloadFailed
    } else if message.contains("manifest") || message.contains("user configuration") {
        PluginDiagnosticKind::McpbInvalidManifest
    } else {
        PluginDiagnosticKind::McpbExtractFailed
    }
}

// ---------------------------------------------------------------------------
// MCPB / DXT plugin bundles — utils/plugins/mcpbHandler.ts, utils/dxt/*
// ---------------------------------------------------------------------------

/// Cache directory legacy keeps beside the plugin (`getMcpbCacheDir`,
/// `mcpbHandler.ts:100-102`). Extraction lands in
/// `<plugin>/.mcpb-cache/<sha256(source bytes)[:16]>`.
pub const MCPB_CACHE_DIR: &str = ".mcpb-cache";

/// Zip-bomb limits, verbatim from `unzipFile`'s `validateZipFile`
/// (`src/utils/dxt/zip.ts:7-13`). The compression-ratio check uses the whole
/// archive size as its denominator, exactly like legacy.
const MCPB_MAX_FILE_SIZE: u64 = 512 * 1024 * 1024;
const MCPB_MAX_TOTAL_SIZE: u64 = 1024 * 1024 * 1024;
const MCPB_MAX_FILE_COUNT: usize = 100_000;
const MCPB_MAX_COMPRESSION_RATIO: f64 = 50.0;
/// A whole archive larger than the total extraction budget cannot pass the
/// checks below, and reading it first would defeat the limit.
const MCPB_MAX_ARCHIVE_SIZE: u64 = MCPB_MAX_TOTAL_SIZE;
/// `manifest.json` is parsed and kept in memory; cap it separately from the
/// ordinary payload files.
const MCPB_MAX_MANIFEST_SIZE: usize = 4 * 1024 * 1024;
/// Marker written only after every archive entry has been extracted.
const MCPB_COMPLETE_MARKER: &str = ".mcpb-complete";

const ZIP_EOCD_SIGNATURE: u32 = 0x0605_4b50;
const ZIP_CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const ZIP_LOCAL_SIGNATURE: u32 = 0x0403_4b50;

/// A bundle whose manifest produced a runnable MCP server config.
#[derive(Clone, Debug, PartialEq)]
pub struct McpbLoadedBundle {
    /// `manifest.name`; legacy uses it as the MCP server name
    /// (`mcpPluginIntegration.ts:70`).
    pub server_name: String,
    pub manifest_version: String,
    /// The resolved `server.mcp_config` object (`command`/`args`/`env`).
    pub config: Value,
    pub extracted_path: PathBuf,
    pub content_hash: String,
}

/// Legacy's `McpbNeedsConfigResult` (`mcpbHandler.ts:50-58`). The prompt fields
/// are the `/plugin` UI's job (§8); this carries the data such a UI would need.
#[derive(Clone, Debug, PartialEq)]
pub struct McpbNeedsConfig {
    pub manifest_name: String,
    pub manifest_version: String,
    pub extracted_path: PathBuf,
    pub content_hash: String,
    /// `manifest.user_config`, unchanged.
    pub config_schema: Value,
    /// Values the caller supplied (legacy's `savedConfig || {}`; this entry
    /// point has no settings store, so a caller's values double as saved ones).
    pub existing_config: Value,
    /// `validateUserConfig` messages (`mcpbHandler.ts:346-408`).
    pub validation_errors: Vec<String>,
}

impl McpbNeedsConfig {
    /// The legacy log line a needs-config bundle emits
    /// (`mcpPluginIntegration.ts:55-61`): the server is withheld, not failed,
    /// and the user is pointed at the configure UI.
    pub fn prompt_message(&self, source: &str) -> String {
        format!(
            "MCPB {source} requires user configuration. User can configure via: /plugin → Manage plugins → {} → Configure",
            self.manifest_name
        )
    }
}

/// What [`load_mcpb_bundle`] found, mirroring `McpbLoadResult |
/// McpbNeedsConfigResult` (`mcpbHandler.ts:40-58`).
#[derive(Clone, Debug, PartialEq)]
pub enum McpbBundleOutcome {
    Ready(McpbLoadedBundle),
    NeedsConfig(McpbNeedsConfig),
}

/// One central-directory entry of the bundle archive.
///
/// The maker's `host_os` and `external_attributes` fields are not carried:
/// they only fed the Unix exec-bit restore, and Windows has no POSIX file mode
/// to set (legacy's `parseZipModes`, `src/utils/dxt/zip.ts:160-203`, is a
/// Unix-only concern).
struct BundleEntry {
    name: String,
    method: u16,
    flags: u16,
    /// Central-directory CRC-32 of the *uncompressed* payload. Legacy's
    /// `unzipFile` inflates through fflate, which verifies this field; the
    /// in-tree reader checks it too so a corrupted payload that still inflates
    /// to the declared length cannot be extracted as if it were intact.
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

/// The network half of a remote `.mcpb` / `.dxt` source. Production is
/// [`ReqwestMcpbDownloadTransport`]; tests inject a recorder so no test bundle
/// is fetched from the network.
pub trait McpbDownloadTransport {
    fn download(&self, url: &str) -> Result<Vec<u8>>;
}

/// `axios.get(url, { timeout: 120000, maxRedirects: 5 })`
/// (`mcpbHandler.ts:488-494`).
const MCPB_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MCPB_MAX_REDIRECTS: usize = 5;

/// `axios.get(url, { responseType: 'arraybuffer' })`
/// (`mcpbHandler.ts:488-524`).
pub struct ReqwestMcpbDownloadTransport {
    client: reqwest::blocking::Client,
}

impl ReqwestMcpbDownloadTransport {
    pub fn new() -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(MCPB_DOWNLOAD_TIMEOUT)
            .redirect(reqwest::redirect::Policy::limited(MCPB_MAX_REDIRECTS))
            .build()
            .context("could not create the MCPB download HTTP client")?;
        Ok(Self { client })
    }
}

impl McpbDownloadTransport for ReqwestMcpbDownloadTransport {
    fn download(&self, url: &str) -> Result<Vec<u8>> {
        let response = self.client.get(url).send()?;
        let status = response.status();
        if !status.is_success() {
            bail!("HTTP {status}");
        }
        if response
            .content_length()
            .is_some_and(|length| length > MCPB_MAX_ARCHIVE_SIZE)
        {
            bail!(
                "MCPB download exceeds {} MiB",
                MCPB_MAX_ARCHIVE_SIZE / (1024 * 1024)
            );
        }
        read_all_limited(response, MCPB_MAX_ARCHIVE_SIZE)
    }
}

/// Local sources never download; reaching this transport is a wiring bug.
struct LocalOnlyMcpbTransport;

impl McpbDownloadTransport for LocalOnlyMcpbTransport {
    fn download(&self, url: &str) -> Result<Vec<u8>> {
        bail!("remote MCPB bundle sources are unavailable: {url}")
    }
}

/// `isUrl` (`mcpbHandler.ts:84-86`): only the two HTTP schemes are downloads.
fn is_remote_mcpb_source(source: &str) -> bool {
    source.starts_with("http://") || source.starts_with("https://")
}

/// Port of `loadMcpbFile` (`mcpbHandler.ts:698-967`).
///
/// Local sources are read from the plugin root; HTTP(S) sources are downloaded
/// through [`McpbDownloadTransport`] into
/// `.mcpb-cache/<sha256(source)[:8]>.mcpb` with a metadata sidecar, so a second
/// load reuses the extraction without another request. Both paths validate the
/// ZIP, `manifest.json` and `server.mcp_config` before publishing
/// `.mcpb-cache/<content hash>` (a temp directory renamed into place, so an
/// interrupted extraction never looks complete).
///
/// Deliberate gaps, each with a legacy behaviour this CLI cannot reproduce:
/// * **Saved user config** — legacy merges `settings.pluginConfigs[id]
///   .mcpServers[server]` with secure storage (`loadMcpServerUserConfig`,
///   `:141-172`). The plugin loader has no config root in hand, so saved values
///   are only what `user_config` passes; without them a bundle with required
///   options returns [`McpbBundleOutcome::NeedsConfig`].
/// * **Cache metadata spelling** — legacy names the remote sidecar
///   `<md5(source)[:8]>.metadata.json` (`:104-113`); this build uses the
///   sha256 prefix instead because no md5 dependency is present. Local reuse is
///   content-addressed (same hash ⇒ same bytes), so it needs no sidecar.
///
/// CRC-32 fields are verified against the central directory, and every entry's
/// decompressed length must match its declared size.
pub fn load_mcpb_bundle(
    plugin_root: &Path,
    source: &str,
    user_config: Option<&Value>,
) -> Result<McpbBundleOutcome> {
    if is_remote_mcpb_source(source) {
        let transport = ReqwestMcpbDownloadTransport::new()?;
        load_mcpb_bundle_with_transport(plugin_root, source, user_config, false, &transport)
    } else {
        load_mcpb_bundle_with_transport(
            plugin_root,
            source,
            user_config,
            false,
            &LocalOnlyMcpbTransport,
        )
    }
}

/// [`load_mcpb_bundle`] with the download transport injected and legacy's
/// `forceConfigDialog` flag exposed. Tests pass a recorder (or a
/// never-download transport for the cache-hit path); production uses
/// [`ReqwestMcpbDownloadTransport`].
pub fn load_mcpb_bundle_with_transport(
    plugin_root: &Path,
    source: &str,
    user_config: Option<&Value>,
    force_config_dialog: bool,
    transport: &dyn McpbDownloadTransport,
) -> Result<McpbBundleOutcome> {
    let root = plugin_root
        .canonicalize()
        .with_context(|| format!("plugin root disappeared: {}", plugin_root.display()))?;
    let cache_dir = root.join(MCPB_CACHE_DIR);
    fs::create_dir_all(&cache_dir)
        .with_context(|| format!("could not create MCPB cache {}", cache_dir.display()))?;
    let (manifest, content_hash, extracted_path) = if is_remote_mcpb_source(source) {
        load_remote_mcpb_bundle(&cache_dir, source, transport)?
    } else {
        load_local_mcpb_bundle(&root, source)?
    };
    finish_mcpb_bundle(
        manifest,
        content_hash,
        extracted_path,
        user_config,
        force_config_dialog,
    )
}

fn load_local_mcpb_bundle(root: &Path, source: &str) -> Result<(Value, String, PathBuf)> {
    let path = mcpb_local_path(root, source)?;
    let metadata = fs::metadata(&path)
        .with_context(|| format!("could not stat MCPB file {}", path.display()))?;
    if metadata.len() > MCPB_MAX_ARCHIVE_SIZE {
        bail!(
            "MCPB file {} exceeds {} MiB",
            path.display(),
            MCPB_MAX_ARCHIVE_SIZE / (1024 * 1024)
        );
    }
    let archive = fs::File::open(&path)
        .with_context(|| format!("could not read MCPB file {}", path.display()))?;
    let archive = read_all_limited(archive, MCPB_MAX_ARCHIVE_SIZE)
        .with_context(|| format!("could not read MCPB file {}", path.display()))?;
    let content_hash = mcpb_content_hash(&archive);
    let entries = parse_zip_entries(&archive)?;
    validate_bundle_entries(&entries, archive.len())?;
    let manifest_entry = entries
        .iter()
        .find(|entry| entry.name == "manifest.json")
        .context("No manifest.json found in MCPB file")?;
    let manifest = parse_mcpb_manifest(&bundle_manifest_data(&archive, manifest_entry)?)?;
    let extracted_path = root.join(MCPB_CACHE_DIR).join(&content_hash);
    ensure_bundle_extracted(&archive, &entries, &extracted_path)?;
    // Legacy builds `extractPath` from the plain `plugin.path`; keeping the
    // canonical `\\?\` spelling would leak it into server argv/env through
    // `${__dirname}`.
    Ok((manifest, content_hash, plain_path(&extracted_path)))
}

fn load_remote_mcpb_bundle(
    cache_dir: &Path,
    source: &str,
    transport: &dyn McpbDownloadTransport,
) -> Result<(Value, String, PathBuf)> {
    if let Some(metadata) = load_mcpb_metadata(cache_dir, source) {
        if let Some(cached) = load_cached_remote_bundle(cache_dir, source, &metadata) {
            return Ok(cached);
        }
        // A sidecar that fails these checks is stale or tampered with. Do not
        // trust it; refetch and overwrite it below.
        let _ = fs::remove_file(mcpb_metadata_path(cache_dir, source));
    }
    let archive = transport
        .download(source)
        .map_err(|error| anyhow::anyhow!("Failed to download MCPB file from {source}: {error}"))?;
    if archive.len() as u64 > MCPB_MAX_ARCHIVE_SIZE {
        bail!(
            "MCPB download from {source} exceeds {} MiB",
            MCPB_MAX_ARCHIVE_SIZE / (1024 * 1024)
        );
    }
    let download_path = cache_dir.join(format!("{}.mcpb", mcpb_source_hash(source)));
    crate::fs_atomic::write_atomic(&download_path, &archive, &WriteOptions::default())
        .with_context(|| format!("could not write MCPB download {}", download_path.display()))?;
    let content_hash = mcpb_content_hash(&archive);
    let entries = parse_zip_entries(&archive)?;
    validate_bundle_entries(&entries, archive.len())?;
    let manifest_entry = entries
        .iter()
        .find(|entry| entry.name == "manifest.json")
        .context("No manifest.json found in MCPB file")?;
    let manifest = parse_mcpb_manifest(&bundle_manifest_data(&archive, manifest_entry)?)?;
    let extracted_path = cache_dir.join(&content_hash);
    ensure_bundle_extracted(&archive, &entries, &extracted_path)?;
    save_mcpb_metadata(cache_dir, source, &content_hash, &extracted_path)?;
    Ok((manifest, content_hash, plain_path(&extracted_path)))
}

/// Read a URL-keyed cache entry only when every recorded value still agrees
/// with bytes under the plugin-owned cache directory.
fn load_cached_remote_bundle(
    cache_dir: &Path,
    source: &str,
    metadata: &Value,
) -> Option<(Value, String, PathBuf)> {
    if metadata.get("source").and_then(Value::as_str) != Some(source) {
        return None;
    }
    let content_hash = metadata.get("contentHash")?.as_str()?;
    if content_hash.len() != 16 || !content_hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    let cache_root = cache_dir.canonicalize().ok()?;
    let recorded = PathBuf::from(metadata.get("extractedPath")?.as_str()?);
    let extracted = recorded.canonicalize().ok()?;
    if extracted.parent() != Some(cache_root.as_path())
        || extracted.file_name().and_then(|name| name.to_str()) != Some(content_hash)
        || fs::symlink_metadata(&recorded)
            .ok()?
            .file_type()
            .is_symlink()
    {
        return None;
    }
    let marker = fs::read_to_string(extracted.join(MCPB_COMPLETE_MARKER)).ok()?;
    if marker.trim() != content_hash {
        return None;
    }
    let download_path = cache_dir.join(format!("{}.mcpb", mcpb_source_hash(source)));
    let archive = fs::File::open(&download_path).ok()?;
    let archive = read_all_limited(archive, MCPB_MAX_ARCHIVE_SIZE).ok()?;
    if mcpb_content_hash(&archive) != content_hash {
        return None;
    }
    let entries = parse_zip_entries(&archive).ok()?;
    validate_bundle_entries(&entries, archive.len()).ok()?;
    let manifest_entry = entries.iter().find(|entry| entry.name == "manifest.json")?;
    let archive_manifest =
        parse_mcpb_manifest(&bundle_manifest_data(&archive, manifest_entry).ok()?).ok()?;
    let manifest_path = extracted.join("manifest.json");
    let metadata = fs::symlink_metadata(&manifest_path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let manifest_bytes =
        read_all_limited(fs::File::open(&manifest_path).ok()?, MCPB_MAX_ARCHIVE_SIZE).ok()?;
    let extracted_manifest = parse_mcpb_manifest(&manifest_bytes).ok()?;
    if archive_manifest != extracted_manifest {
        return None;
    }
    Some((
        archive_manifest,
        content_hash.to_owned(),
        plain_path(&extracted),
    ))
}

fn finish_mcpb_bundle(
    manifest: Value,
    content_hash: String,
    extension_path: PathBuf,
    user_config: Option<&Value>,
    force_config_dialog: bool,
) -> Result<McpbBundleOutcome> {
    let manifest_name = manifest
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let manifest_version = manifest
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if manifest.get("server").and_then(Value::as_object).is_none() {
        bail!("MCPB manifest for \"{manifest_name}\" does not define a server configuration");
    }

    if let Some(schema) = manifest
        .get("user_config")
        .and_then(Value::as_object)
        .filter(|schema| !schema.is_empty())
    {
        let provided = user_config
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        let validation_errors = validate_mcpb_user_config(&provided, schema);
        if force_config_dialog || !validation_errors.is_empty() {
            return Ok(McpbBundleOutcome::NeedsConfig(McpbNeedsConfig {
                manifest_name,
                manifest_version,
                extracted_path: extension_path,
                content_hash,
                config_schema: Value::Object(schema.clone()),
                existing_config: provided,
                validation_errors,
            }));
        }
        let config = mcpb_server_config(&manifest, &extension_path, Some(&provided))?;
        return Ok(McpbBundleOutcome::Ready(McpbLoadedBundle {
            server_name: manifest_name,
            manifest_version,
            config,
            extracted_path: extension_path,
            content_hash,
        }));
    }

    let config = mcpb_server_config(&manifest, &extension_path, None)?;
    Ok(McpbBundleOutcome::Ready(McpbLoadedBundle {
        server_name: manifest_name,
        manifest_version,
        config,
        extracted_path: extension_path,
        content_hash,
    }))
}

/// Legacy's remote cache key: `<hash(source)[:8]>.metadata.json`
/// (`mcpbHandler.ts:104-113`), with sha256 replacing md5.
fn mcpb_source_hash(source: &str) -> String {
    let digest = Sha256::digest(source.as_bytes());
    format!("{digest:x}")[..8].to_owned()
}

fn mcpb_metadata_path(cache_dir: &Path, source: &str) -> PathBuf {
    cache_dir.join(format!("{}.metadata.json", mcpb_source_hash(source)))
}

fn load_mcpb_metadata(cache_dir: &Path, source: &str) -> Option<Value> {
    let text = fs::read_to_string(mcpb_metadata_path(cache_dir, source)).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_mcpb_metadata(
    cache_dir: &Path,
    source: &str,
    content_hash: &str,
    extracted_path: &Path,
) -> Result<()> {
    let cached_at = crate::attachments::now_iso8601();
    let metadata = serde_json::json!({
        "source": source,
        "contentHash": content_hash,
        "extractedPath": plain_path(extracted_path).to_string_lossy(),
        "cachedAt": cached_at,
        "lastChecked": cached_at,
    });
    let path = mcpb_metadata_path(cache_dir, source);
    write_atomic(&path, &serde_json::to_string_pretty(&metadata)?)
        .with_context(|| format!("could not save MCPB cache metadata {}", path.display()))
}

/// `join(pluginPath, source)` with the containment checks this module already
/// applies to plugin-relative paths. The missing-file message is legacy's
/// (`mcpbHandler.ts:824`).
fn mcpb_local_path(root: &Path, source: &str) -> Result<PathBuf> {
    if source.is_empty()
        || Path::new(source).is_absolute()
        || has_windows_drive_prefix(source)
        || source.split(['/', '\\']).any(|part| part == "..")
    {
        bail!("plugin path must be relative and stay inside the plugin root");
    }
    let joined = root.join(source);
    if !joined.is_file() {
        bail!("MCPB file not found: {}", joined.display());
    }
    let canonical = joined.canonicalize()?;
    if !canonical.starts_with(root) {
        bail!("plugin path escaped the plugin root");
    }
    Ok(canonical)
}

fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Read at most `limit` bytes, rejecting a stream that tries to produce more.
fn read_all_limited(mut reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .context("could not read bundle stream")?;
    if bytes.len() as u64 > limit {
        bail!(
            "bundle exceeds the {} MiB size limit",
            limit / (1024 * 1024)
        );
    }
    Ok(bytes)
}

/// `mcpbHandler.ts:93-95`: sha256 hex, first 16 characters.
fn mcpb_content_hash(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    format!("{digest:x}")[..16].to_owned()
}

fn zip_bytes<const N: usize>(data: &[u8], offset: usize) -> Result<[u8; N]> {
    let end = offset
        .checked_add(N)
        .context("invalid ZIP: offset overflow")?;
    data.get(offset..end)
        .and_then(|bytes| bytes.try_into().ok())
        .context("invalid ZIP: truncated structure")
}

fn zip_u16(data: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(zip_bytes(data, offset)?))
}

fn zip_u32(data: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(zip_bytes(data, offset)?))
}

/// Walk the central directory. This is the same record legacy's
/// `parseZipModes` reads (`src/utils/dxt/zip.ts:160-203`), extended to carry
/// what extraction needs (method, sizes, local-header offset).
fn parse_zip_entries(data: &[u8]) -> Result<Vec<BundleEntry>> {
    if data.len() < 22 {
        bail!("invalid ZIP: file is too short to hold an end-of-central-directory record");
    }
    let mut eocd = None;
    let mut cursor = data.len() - 22;
    let floor = data.len().saturating_sub(22 + 0xffff);
    loop {
        if zip_u32(data, cursor)? == ZIP_EOCD_SIGNATURE {
            eocd = Some(cursor);
            break;
        }
        if cursor == floor {
            break;
        }
        cursor -= 1;
    }
    let eocd = eocd.context("invalid ZIP: end of central directory not found")?;
    let entry_count = zip_u16(data, eocd + 10)? as usize;
    let directory_offset = zip_u32(data, eocd + 16)? as u64;
    let directory_size = zip_u32(data, eocd + 12)? as u64;
    if entry_count == usize::from(u16::MAX)
        || directory_offset == u64::from(u32::MAX)
        || directory_size == u64::from(u32::MAX)
    {
        bail!("invalid ZIP: ZIP64 archives are unavailable");
    }
    let mut offset = directory_offset as usize;
    let mut entries = Vec::with_capacity(entry_count.min(1024));
    for _ in 0..entry_count {
        if zip_u32(data, offset)? != ZIP_CENTRAL_SIGNATURE {
            bail!("invalid ZIP: bad central directory entry");
        }
        let flags = zip_u16(data, offset + 8)?;
        let method = zip_u16(data, offset + 10)?;
        let crc32 = zip_u32(data, offset + 16)?;
        let compressed_size = u64::from(zip_u32(data, offset + 20)?);
        let uncompressed_size = u64::from(zip_u32(data, offset + 24)?);
        let name_len = zip_u16(data, offset + 28)? as usize;
        let extra_len = zip_u16(data, offset + 30)? as usize;
        let comment_len = zip_u16(data, offset + 32)? as usize;
        let local_header_offset = u64::from(zip_u32(data, offset + 42)?);
        if compressed_size == u64::from(u32::MAX)
            || uncompressed_size == u64::from(u32::MAX)
            || local_header_offset == u64::from(u32::MAX)
        {
            bail!("invalid ZIP: ZIP64 archives are unavailable");
        }
        let name_start = offset
            .checked_add(46)
            .context("invalid ZIP: central directory offset overflow")?;
        let name_end = name_start
            .checked_add(name_len)
            .context("invalid ZIP: central directory name overflow")?;
        let name = data
            .get(name_start..name_end)
            .context("invalid ZIP: truncated central directory name")?;
        let name = std::str::from_utf8(name)
            .context("invalid ZIP: entry name is not valid UTF-8")?
            .to_owned();
        entries.push(BundleEntry {
            name,
            method,
            flags,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        offset = name_end
            .checked_add(extra_len)
            .and_then(|next| next.checked_add(comment_len))
            .context("invalid ZIP: central directory entry overflow")?;
    }
    Ok(entries)
}

/// `validateZipFile` (`src/utils/dxt/zip.ts:63-102`) plus the path-safety rule
/// `isPathSafe` applies (`:44-58`). Every entry is checked before the first byte
/// is written, so a zip-slip archive leaves no partial extraction behind.
fn validate_bundle_entries(entries: &[BundleEntry], archive_len: usize) -> Result<()> {
    let mut total_uncompressed = 0u64;
    let mut names = ZipEntryIndex::default();
    for (index, entry) in entries.iter().enumerate() {
        if index + 1 > MCPB_MAX_FILE_COUNT {
            bail!(
                "Archive contains too many files: {} (max: {MCPB_MAX_FILE_COUNT})",
                index + 1
            );
        }
        let parts = match zip_entry_parts(&entry.name) {
            Some(parts) => parts,
            None => bail!(
                "Unsafe file path detected: \"{}\". Path traversal, absolute paths, Windows reserved device names, alternate data streams, control characters, and trailing dots/spaces are not allowed.",
                entry.name
            ),
        };
        // A root-ish directory entry (`./`, `dir/.`) has no components and is
        // skipped by every extractor; it cannot collide with anything.
        if !parts.is_empty() {
            names.insert(
                &entry.name,
                &parts,
                entry.name.ends_with('/') || entry.name.ends_with('\\'),
            )?;
        }
        if entry.flags & 0x1 != 0 {
            bail!(
                "invalid ZIP: encrypted entry \"{}\" is unsupported",
                entry.name
            );
        }
        if entry.method != 0 && entry.method != 8 {
            bail!(
                "invalid ZIP: entry \"{}\" uses unsupported compression method {}",
                entry.name,
                entry.method
            );
        }
        if entry.uncompressed_size > MCPB_MAX_FILE_SIZE {
            bail!(
                "File \"{}\" is too large: {}MB (max: {}MB)",
                entry.name,
                entry.uncompressed_size.div_ceil(1024 * 1024),
                MCPB_MAX_FILE_SIZE / (1024 * 1024)
            );
        }
        total_uncompressed = total_uncompressed.saturating_add(entry.uncompressed_size);
        if total_uncompressed > MCPB_MAX_TOTAL_SIZE {
            bail!(
                "Archive total size is too large: {}MB (max: {}MB)",
                total_uncompressed.div_ceil(1024 * 1024),
                MCPB_MAX_TOTAL_SIZE / (1024 * 1024)
            );
        }
        let ratio = total_uncompressed as f64 / archive_len.max(1) as f64;
        if ratio > MCPB_MAX_COMPRESSION_RATIO {
            bail!(
                "Suspicious compression ratio detected: {ratio:.1}:1 (max: {}:1). This may be a zip bomb.",
                MCPB_MAX_COMPRESSION_RATIO as u64
            );
        }
    }
    Ok(())
}

/// Split one archive entry into normalized path components, or `None` when the
/// name is unsafe to extract on Windows.
///
/// Legacy's `isPathSafe` (`zip.ts:44-58`) rejects traversal, absolute paths and
/// drive-relative names. This adds the Windows-only hazards a POSIX zip reader
/// does not have to care about:
///
/// * device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`),
///   case-insensitively and before the first dot (`CON.txt` still names CON),
///   including the `COM¹`/`COM²`/`COM³`/`LPT¹`/`LPT²`/`LPT³` spellings Windows
///   treats as digits;
/// * `:` anywhere (NTFS alternate data streams and drive-relative spellings);
/// * control characters, including NUL;
/// * components ending in `.` or ` `, which Windows silently strips so
///   `evil.txt.` would overwrite `evil.txt`.
///
/// `.` components are dropped and both separators are accepted, so callers all
/// see the same component list extraction will use. An entry made only of
/// separators/`.` yields an empty vector: it is a root-ish directory entry that
/// extractors skip.
fn zip_entry_parts(name: &str) -> Option<Vec<String>> {
    if name.is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || Path::new(name).is_absolute()
        || has_windows_drive_prefix(name)
    {
        return None;
    }
    let mut parts = Vec::new();
    for part in name.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || !zip_component_is_safe(part) {
            return None;
        }
        parts.push(part.to_owned());
    }
    Some(parts)
}

/// One path component, checked against the Windows filename rules that make a
/// zip entry resolve somewhere other than the name it declares.
fn zip_component_is_safe(part: &str) -> bool {
    if part.ends_with('.') || part.ends_with(' ') {
        return false;
    }
    if part.chars().any(|ch| ch.is_control() || ch == ':') {
        return false;
    }
    !is_windows_device_name(part)
}

/// `CON`/`PRN`/`AUX`/`NUL` and `COM`/`LPT` followed by 1-9 (or the superscript
/// ¹/²/³, which Windows also accepts). The check is on the stem before the
/// first dot because `CON.txt` still opens the CON device.
fn is_windows_device_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component);
    let stem = stem.trim_end_matches(|ch| ch == ' ' || ch == '.');
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
        || upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|rest| {
                matches!(
                    rest,
                    "1" | "2"
                        | "3"
                        | "4"
                        | "5"
                        | "6"
                        | "7"
                        | "8"
                        | "9"
                        | "\u{00b9}"
                        | "\u{00b2}"
                        | "\u{00b3}"
                )
            })
}

/// Case-insensitive, separator-normalized view of the archive's names.
///
/// `explicit` records the type an entry declared (true = it ended in a
/// separator, so it is a directory entry); `implied_directories` accumulates
/// every strict prefix of a processed path, which is what catches a later file
/// that claims a name an earlier entry already used as a directory.
#[derive(Default)]
struct ZipEntryIndex {
    explicit: HashMap<String, bool>,
    implied_directories: HashSet<String>,
}

impl ZipEntryIndex {
    fn insert(&mut self, original: &str, parts: &[String], is_directory: bool) -> Result<()> {
        let key = parts
            .iter()
            .map(|part| part.to_lowercase())
            .collect::<Vec<_>>()
            .join("/");
        if let Some(&existing_is_directory) = self.explicit.get(&key) {
            let kind = if existing_is_directory {
                "directory"
            } else {
                "file"
            };
            if existing_is_directory == is_directory {
                bail!(
                    "Unsafe file path detected: \"{original}\". Duplicate entry after case-insensitive path normalization (normalized \"{key}\")."
                );
            }
            bail!(
                "Unsafe file path detected: \"{original}\". Entry is both a file and a directory after case-insensitive path normalization (first seen as a {kind}, normalized \"{key}\")."
            );
        }
        if !is_directory && self.implied_directories.contains(&key) {
            bail!(
                "Unsafe file path detected: \"{original}\". A file cannot also be a directory prefix of another entry (normalized \"{key}\")."
            );
        }
        let prefixes = proper_path_prefixes(&key);
        for prefix in &prefixes {
            if self.explicit.get(prefix) == Some(&false) {
                bail!(
                    "Unsafe file path detected: \"{original}\". Entry traverses through the file \"{prefix}\"."
                );
            }
        }
        self.explicit.insert(key.clone(), is_directory);
        if is_directory {
            self.implied_directories.insert(key);
        }
        self.implied_directories.extend(prefixes);
        Ok(())
    }
}

/// Every proper directory prefix of a normalized `a/b/c` key: `a`, `a/b`.
fn proper_path_prefixes(key: &str) -> Vec<String> {
    let mut prefixes = Vec::new();
    let mut search_from = 0;
    while let Some(offset) = key[search_from..].find('/') {
        let boundary = search_from + offset;
        prefixes.push(key[..boundary].to_owned());
        search_from = boundary + 1;
    }
    prefixes
}

/// Inflate (method 8) or copy (method 0) one entry. The output is capped at the
/// declared uncompressed size plus one byte, so a lying header cannot make the
/// reader allocate more than the size the limits above approved.
fn bundle_entry_data(archive: &[u8], entry: &BundleEntry) -> Result<Vec<u8>> {
    let local = entry.local_header_offset as usize;
    if zip_u32(archive, local)? != ZIP_LOCAL_SIGNATURE {
        bail!("invalid ZIP: bad local header for \"{}\"", entry.name);
    }
    let name_len = zip_u16(archive, local + 26)? as usize;
    let extra_len = zip_u16(archive, local + 28)? as usize;
    let data_start = local
        .checked_add(30)
        .and_then(|start| start.checked_add(name_len))
        .and_then(|start| start.checked_add(extra_len))
        .context("invalid ZIP: local header offset overflow")?;
    let data_end = data_start
        .checked_add(entry.compressed_size as usize)
        .context("invalid ZIP: entry size overflow")?;
    let raw = archive
        .get(data_start..data_end)
        .with_context(|| format!("invalid ZIP: truncated data for \"{}\"", entry.name))?;
    let output = match entry.method {
        0 => raw.to_vec(),
        8 => {
            let mut decoder = flate2::read::DeflateDecoder::new(raw);
            let mut limited = decoder.by_ref().take(entry.uncompressed_size + 1);
            let mut output = Vec::with_capacity(entry.uncompressed_size.min(1 << 20) as usize);
            limited
                .read_to_end(&mut output)
                .with_context(|| format!("invalid ZIP: could not inflate \"{}\"", entry.name))?;
            output
        }
        other => bail!(
            "invalid ZIP: entry \"{}\" uses unsupported compression method {other}",
            entry.name
        ),
    };
    if output.len() as u64 != entry.uncompressed_size {
        bail!(
            "invalid ZIP: entry \"{}\" declared {} bytes but decoded {}",
            entry.name,
            entry.uncompressed_size,
            output.len()
        );
    }
    let actual = crc32_ieee(&output);
    if actual != entry.crc32 {
        bail!(
            "invalid ZIP: entry \"{}\" failed its CRC-32 check (central directory {:08x}, decoded {actual:08x})",
            entry.name,
            entry.crc32
        );
    }
    Ok(output)
}

fn bundle_manifest_data(archive: &[u8], entry: &BundleEntry) -> Result<Vec<u8>> {
    if entry.uncompressed_size > MCPB_MAX_MANIFEST_SIZE as u64 {
        bail!(
            "MCPB manifest.json exceeds {} MiB",
            MCPB_MAX_MANIFEST_SIZE / (1024 * 1024)
        );
    }
    bundle_entry_data(archive, entry)
}

/// CRC-32 (IEEE 802.3, reflected polynomial `0xEDB88320`), the checksum a ZIP
/// central directory carries. `zipped` bytes are hashed as the standard
/// `crc32("123456789") == 0xcbf43926` vector requires.
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ 0xEDB8_8320
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize];
    }
    crc ^ 0xFFFF_FFFF
}

/// Publish the extracted tree at `extract_dir`, reusing a complete earlier
/// extraction (same content hash ⇒ same bytes). The temp directory lives beside
/// the destination so the publish is a same-volume rename.
fn ensure_bundle_extracted(
    archive: &[u8],
    entries: &[BundleEntry],
    extract_dir: &Path,
) -> Result<()> {
    let marker = mcpb_content_hash(archive);
    // A real directory (not a symlink to one) holding the manifest marker is a
    // completed extraction. Checking the link itself keeps a planted symlink
    // from being adopted as the published tree.
    let complete_extraction = || {
        let Ok(metadata) = fs::symlink_metadata(extract_dir) else {
            return false;
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return false;
        }
        let manifest = fs::symlink_metadata(extract_dir.join("manifest.json"))
            .is_ok_and(|metadata| metadata.file_type().is_file());
        let marker_matches = fs::read_to_string(extract_dir.join(MCPB_COMPLETE_MARKER))
            .is_ok_and(|value| value.trim() == marker.as_str());
        manifest && marker_matches
    };
    if complete_extraction() {
        return Ok(());
    }
    let cache_dir = extract_dir
        .parent()
        .context("MCPB cache path has no parent")?;
    fs::create_dir_all(cache_dir)?;
    let staging = tempfile::Builder::new()
        .prefix(".mcpb-extract-")
        .tempdir_in(cache_dir)
        .context("could not stage MCPB extraction")?;
    extract_bundle_entries(archive, entries, staging.path())?;
    fs::write(staging.path().join(MCPB_COMPLETE_MARKER), &marker)
        .context("could not mark the MCPB extraction complete")?;
    // Publish. A concurrent extractor of the same content hash may win the
    // rename; its tree is byte-identical, so adopting it is correct. An
    // incomplete directory (an interrupted earlier extraction) is removed and
    // the rename retried; a symlink at the hash path is unlinked, never
    // followed, so its target cannot be emptied.
    // Bounded so a genuinely un-renamable destination (permissions, an open
    // handle) still fails promptly instead of spinning.
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    let last_error = loop {
        if complete_extraction() {
            return Ok(());
        }
        // `symlink_metadata` inspects the link itself (and also catches a
        // dangling link, which `exists` reports as absent). A link is unlinked
        // rather than recursed into, so its target is never emptied.
        match fs::symlink_metadata(extract_dir) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                // Windows needs RemoveDirectory for a directory reparse point;
                // Unix needs unlink. Try both without following the link.
                let _ = fs::remove_dir(extract_dir).or_else(|_| fs::remove_file(extract_dir));
            }
            Ok(metadata) if metadata.is_dir() => {
                let _ = fs::remove_dir_all(extract_dir);
            }
            Ok(_) => {
                let _ = fs::remove_file(extract_dir);
            }
            Err(_) => {}
        }
        match fs::rename(staging.path(), extract_dir) {
            Ok(()) => return Ok(()),
            Err(error) => {
                if complete_extraction() {
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    break error;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    };
    Err(last_error).with_context(|| {
        format!(
            "could not publish MCPB extraction {}",
            extract_dir.display()
        )
    })
}

/// Port of `extractMcpbContents` (`mcpbHandler.ts:550-617`): directory entries
/// are skipped and parent directories are created implicitly. Legacy restores
/// the `+x` bit from a Unix-made central directory (`parseZipModes`,
/// `src/utils/dxt/zip.ts:160-203`) and tolerates the permission error
/// (`:600-605`); Windows has no POSIX mode, so the bytes are written and the
/// archive's mode bits are ignored. The zip-slip and size guards still run
/// before the first write.
fn extract_bundle_entries(
    archive: &[u8],
    entries: &[BundleEntry],
    destination: &Path,
) -> Result<()> {
    for entry in entries {
        if entry.name.ends_with('/') || entry.name.ends_with('\\') {
            continue;
        }
        let mut relative = PathBuf::new();
        for part in entry.name.split(['/', '\\']) {
            if part.is_empty() || part == "." {
                continue;
            }
            relative.push(part);
        }
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = destination.join(&relative);
        if !target.starts_with(destination) {
            bail!(
                "Unsafe file path detected: \"{}\". Path traversal or absolute paths are not allowed.",
                entry.name
            );
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, bundle_entry_data(archive, entry)?)?;
    }
    Ok(())
}

/// `parseAndValidateManifestFromBytes` (`src/utils/dxt/helpers.ts:56-61`) plus
/// the subset of `McpbManifestSchema` (v0.1-v0.4) that decides whether a bundle
/// can become a server: every supported version requires the same
/// `name`/`version`/`description`/`author.name`/`server` fields. The messages
/// follow zod's `field: message` flattening so the prefix stays
/// `Invalid manifest: …` (`helpers.ts:20-31`).
fn parse_mcpb_manifest(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > MCPB_MAX_MANIFEST_SIZE {
        bail!(
            "MCPB manifest.json exceeds {} MiB",
            MCPB_MAX_MANIFEST_SIZE / (1024 * 1024)
        );
    }
    let text = std::str::from_utf8(bytes).context("MCPB manifest.json must be UTF-8")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let manifest: Value = serde_json::from_str(text)
        .map_err(|error| anyhow::anyhow!("Invalid JSON in manifest.json: {error}"))?;
    validate_mcpb_manifest(&manifest)?;
    Ok(manifest)
}

fn validate_mcpb_manifest(manifest: &Value) -> Result<()> {
    let Some(object) = manifest.as_object() else {
        bail!("Invalid manifest: expected an object");
    };
    let mut problems = Vec::new();
    if let Some(version) = object
        .get("manifest_version")
        .or_else(|| object.get("dxt_version"))
    {
        if !matches!(version.as_str(), Some("0.1" | "0.2" | "0.3" | "0.4")) {
            problems.push("manifest_version: Invalid manifest version".to_owned());
        }
    }
    for field in ["name", "version", "description"] {
        if object
            .get(field)
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            problems.push(format!("{field}: Required"));
        }
    }
    match object.get("author").and_then(Value::as_object) {
        Some(author) => {
            if author
                .get("name")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                problems.push("author.name: Required".to_owned());
            }
        }
        None => problems.push("author: Required".to_owned()),
    }
    match object.get("server").and_then(Value::as_object) {
        Some(server) => {
            match server.get("type").and_then(Value::as_str) {
                Some("python" | "node" | "binary") => {}
                Some(_) => problems.push("server.type: Invalid enum value".to_owned()),
                None => problems.push("server.type: Required".to_owned()),
            }
            if server
                .get("entry_point")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                problems.push("server.entry_point: Required".to_owned());
            }
            validate_mcpb_mcp_config(server.get("mcp_config"), &mut problems);
        }
        None => problems.push("server: Required".to_owned()),
    }
    if let Some(user_config) = object.get("user_config") {
        match user_config.as_object() {
            Some(schema) => validate_mcpb_config_schema(schema, &mut problems),
            None => problems.push("user_config: Expected an object".to_owned()),
        }
    }
    if problems.is_empty() {
        return Ok(());
    }
    bail!("Invalid manifest: {}", problems.join("; "))
}

fn validate_mcpb_mcp_config(value: Option<&Value>, problems: &mut Vec<String>) {
    let Some(config) = value.and_then(Value::as_object) else {
        problems.push("server.mcp_config: Required".to_owned());
        return;
    };
    if config
        .get("command")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        problems.push("server.mcp_config.command: Required".to_owned());
    }
    if let Some(args) = config.get("args") {
        let valid = args
            .as_array()
            .is_some_and(|args| args.iter().all(Value::is_string));
        if !valid {
            problems.push("server.mcp_config.args: Expected an array of strings".to_owned());
        }
    }
    if let Some(env) = config.get("env") {
        let valid = env
            .as_object()
            .is_some_and(|env| env.values().all(Value::is_string));
        if !valid {
            problems.push("server.mcp_config.env: Expected an object of strings".to_owned());
        }
    }
}

fn validate_mcpb_config_schema(
    schema: &serde_json::Map<String, Value>,
    problems: &mut Vec<String>,
) {
    for (key, option) in schema {
        let Some(option) = option.as_object() else {
            problems.push(format!("user_config.{key}: Expected an object"));
            continue;
        };
        if !matches!(
            option.get("type").and_then(Value::as_str),
            Some("string" | "number" | "boolean" | "directory" | "file")
        ) {
            problems.push(format!("user_config.{key}.type: Invalid enum value"));
        }
        for field in ["title", "description"] {
            if option.get(field).and_then(Value::as_str).is_none() {
                problems.push(format!("user_config.{key}.{field}: Required"));
            }
        }
    }
}

/// Port of `validateUserConfig` (`mcpbHandler.ts:346-408`), including its
/// "absent" test (`undefined` or `''`, so JSON `null` falls through to the type
/// check) and its message wording.
fn validate_mcpb_user_config(
    values: &Value,
    schema: &serde_json::Map<String, Value>,
) -> Vec<String> {
    let empty = serde_json::Map::new();
    let values = values.as_object().unwrap_or(&empty);
    let mut errors = Vec::new();
    for (key, field) in schema {
        let Some(field) = field.as_object() else {
            continue;
        };
        let title = field.get("title").and_then(Value::as_str).unwrap_or(key);
        let value = values.get(key);
        let absent = match value {
            None => true,
            Some(Value::String(text)) => text.is_empty(),
            Some(_) => false,
        };
        if field.get("required").and_then(Value::as_bool) == Some(true) && absent {
            errors.push(format!("{title} is required but not provided"));
            continue;
        }
        if absent {
            continue;
        }
        let value = value.expect("absent handled above");
        match field.get("type").and_then(Value::as_str).unwrap_or("") {
            "string" => {
                if let Some(items) = value.as_array() {
                    if field.get("multiple").and_then(Value::as_bool) != Some(true) {
                        errors.push(format!("{title} must be a string, not an array"));
                    } else if !items.iter().all(Value::is_string) {
                        errors.push(format!("{title} must be an array of strings"));
                    }
                } else if !value.is_string() {
                    errors.push(format!("{title} must be a string"));
                }
            }
            "number" => match value.as_f64() {
                Some(number) => {
                    if let Some(min) = field.get("min").and_then(Value::as_f64) {
                        if number < min {
                            errors.push(format!("{title} must be at least {min}"));
                        }
                    }
                    if let Some(max) = field.get("max").and_then(Value::as_f64) {
                        if number > max {
                            errors.push(format!("{title} must be at most {max}"));
                        }
                    }
                }
                None => errors.push(format!("{title} must be a number")),
            },
            "boolean" => {
                if !value.is_boolean() {
                    errors.push(format!("{title} must be a boolean"));
                }
            }
            "file" | "directory" => {
                if !value.is_string() {
                    errors.push(format!("{title} must be a path string"));
                }
            }
            _ => {}
        }
    }
    errors
}

/// Port of `getMcpConfigForManifest` (`@anthropic-ai/mcpb`
/// `dist/shared/config.js:69-131`): base `mcp_config`, then the current
/// platform's `platform_overrides`, then `${…}` substitution. Legacy passes
/// `pathSeparator: '/'` (`mcpbHandler.ts:421-427`), so both `${pathSeparator}`
/// and `${/}` resolve to `/` regardless of host.
fn mcpb_server_config(
    manifest: &Value,
    extension_path: &Path,
    provided_user_config: Option<&Value>,
) -> Result<Value> {
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(mcp_config) = manifest
        .get("server")
        .and_then(|server| server.get("mcp_config"))
        .and_then(Value::as_object)
    else {
        bail!("Failed to generate MCP server configuration from manifest \"{name}\"");
    };
    let mut fields = serde_json::Map::new();
    for field in ["command", "args", "env"] {
        if let Some(value) = mcp_config.get(field) {
            fields.insert(field.to_owned(), value.clone());
        }
    }
    if let Some(overrides) = mcp_config
        .get("platform_overrides")
        .and_then(Value::as_object)
    {
        if let Some(overrides) = overrides.get(mcpb_platform()).and_then(Value::as_object) {
            for field in ["command", "args", "env"] {
                if let Some(value) = overrides.get(field) {
                    fields.insert(field.to_owned(), value.clone());
                }
            }
        }
    }
    let variables = mcpb_variables(
        extension_path,
        manifest.get("user_config").and_then(Value::as_object),
        provided_user_config,
    );
    Ok(replace_mcpb_variables(&Value::Object(fields), &variables))
}

/// `process.platform` spelling used by `platform_overrides`. This build targets
/// Windows only, so legacy's `win32` overrides are always the ones selected
/// (`dist/shared/config.js:69-131`).
fn mcpb_platform() -> &'static str {
    "win32"
}

/// `getSystemDirectories` (`src/utils/systemDirectories.ts:27-74`) for the
/// Windows-only build: `USERPROFILE` when set, else the home directory.
fn mcpb_system_directories() -> [(&'static str, String); 4] {
    let home = dirs::home_dir().unwrap_or_default();
    mcpb_system_directories_from(&home, std::env::var_os("USERPROFILE").map(PathBuf::from))
}

/// Legacy's Windows branch (`systemDirectories.ts:35-45`): folder paths hang off
/// `USERPROFILE || homedir()` so localized folder names still resolve, while
/// `HOME` itself stays the home directory. An empty `USERPROFILE` is falsy in
/// JS and falls back to the home directory.
fn mcpb_system_directories_from(
    home: &Path,
    user_profile: Option<PathBuf>,
) -> [(&'static str, String); 4] {
    let base = user_profile
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| home.to_path_buf());
    [
        ("HOME", home.to_string_lossy().into_owned()),
        (
            "DESKTOP",
            base.join("Desktop").to_string_lossy().into_owned(),
        ),
        (
            "DOCUMENTS",
            base.join("Documents").to_string_lossy().into_owned(),
        ),
        (
            "DOWNLOADS",
            base.join("Downloads").to_string_lossy().into_owned(),
        ),
    ]
}

/// Variables `replaceVariables` sees: `__dirname`, `pathSeparator`, `/`, the
/// four system directories, then `user_config.*` merged from schema defaults
/// and the caller's values (`config.js:91-127`).
fn mcpb_variables(
    extension_path: &Path,
    schema: Option<&serde_json::Map<String, Value>>,
    provided: Option<&Value>,
) -> Vec<(String, Value)> {
    let mut variables: Vec<(String, Value)> = vec![
        (
            "__dirname".to_owned(),
            Value::String(extension_path.to_string_lossy().into_owned()),
        ),
        ("pathSeparator".to_owned(), Value::String("/".to_owned())),
        ("/".to_owned(), Value::String("/".to_owned())),
    ];
    for (name, path) in mcpb_system_directories() {
        variables.push((name.to_owned(), Value::String(path)));
    }
    let mut merged = serde_json::Map::new();
    if let Some(schema) = schema {
        for (key, option) in schema {
            if let Some(default) = option.get("default") {
                merged.insert(key.clone(), default.clone());
            }
        }
    }
    if let Some(Value::Object(provided)) = provided {
        for (key, value) in provided {
            merged.insert(key.clone(), value.clone());
        }
    }
    for (key, value) in merged {
        let converted = match value {
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| Value::String(mcpb_js_string(item)))
                    .collect(),
            ),
            Value::Bool(flag) => Value::String(if flag { "true" } else { "false" }.to_owned()),
            other => Value::String(mcpb_js_string(&other)),
        };
        variables.push((format!("user_config.{key}"), converted));
    }
    variables
}

/// `String(value)` for the scalar shapes a `user_config` default/value admits.
fn mcpb_js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(items) => items
            .iter()
            .map(mcpb_js_string)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// Port of `replaceVariables` (`config.js:12-68`). An array element that is
/// exactly `${user_config.KEY}` expands inline when the value is an array; a
/// missing or empty-string/empty-array replacement keeps the literal reference
/// (JS truthiness at `config.js:38`).
fn replace_mcpb_variables(value: &Value, variables: &[(String, Value)]) -> Value {
    match value {
        Value::String(text) => {
            let mut resolved = text.clone();
            for (key, replacement) in variables {
                let pattern = format!("${{{key}}}");
                if !resolved.contains(&pattern) {
                    continue;
                }
                if let Value::String(replacement) = replacement {
                    resolved = resolved.replace(&pattern, replacement);
                }
            }
            Value::String(resolved)
        }
        Value::Array(items) => {
            let mut resolved = Vec::with_capacity(items.len());
            for item in items {
                if let Some(key) = array_variable_key(item) {
                    if let Some((_, replacement)) = variables.iter().find(|(name, _)| name == key) {
                        match replacement {
                            Value::Array(values) if !values.is_empty() => {
                                resolved.extend(values.iter().cloned());
                                continue;
                            }
                            Value::String(text) if !text.is_empty() => {
                                resolved.push(Value::String(text.clone()));
                                continue;
                            }
                            _ => {}
                        }
                    }
                }
                resolved.push(replace_mcpb_variables(item, variables));
            }
            Value::Array(resolved)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), replace_mcpb_variables(value, variables)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn array_variable_key(item: &Value) -> Option<&str> {
    let text = item.as_str()?;
    let key = text.strip_prefix("${user_config.")?.strip_suffix('}')?;
    (!key.is_empty() && !key.contains('}')).then_some(key)
}

// ---------------------------------------------------------------------------
// plugin LSP servers — utils/plugins/lspPluginIntegration.ts
// ---------------------------------------------------------------------------

/// The file every plugin's LSP servers are read from first
/// (`lspPluginIntegration.ts:64`: `join(plugin.path, '.lsp.json')`).
pub const LSP_CONFIG_FILENAME: &str = ".lsp.json";

/// What `getAllLspServers()` returns per plugin after
/// `addPluginScopeToLspServers` (`lspPluginIntegration.ts:298-315`): the map key
/// is `plugin:{pluginName}:{serverName}`. Same spelling the MCP port uses at
/// [`load_plugin_mcp_servers`] (`:893`), and it is what `LspServerPool::new`
/// registers, so the pool's server names and legacy's match.
pub fn scoped_lsp_server_name(plugin_name: &str, server_name: &str) -> String {
    format!("plugin:{plugin_name}:{server_name}")
}

/// A resolved server list: scoped name → config, in legacy's merge order. This is
/// exactly what [`crate::tools::lsp_tool::LspServerPool::new`] takes.
pub type ResolvedLspServers = Vec<(String, crate::tools::lsp_tool::LspServerConfig)>;

/// Result of resolving LSP servers across a set of plugin directories.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginLspServerReport {
    /// Scoped name → config, in legacy's merge order, already filtered down to the
    /// servers that would actually register ([`registrable_lsp_servers`]).
    pub servers: ResolvedLspServers,
    /// One entry per rejected declaration: legacy's `PluginError` of type
    /// `'lsp-config-invalid'`, carried in the diagnostic shape this module
    /// already uses so a caller can render them without a second error type.
    pub diagnostics: Vec<PluginDiagnostic>,
}

/// zod's `z.number().int().positive()` applied to a JSON value: `5000` and
/// `5000.0` are both accepted (JSON has no int/float distinction and
/// `Number.isInteger(5000.0)` is true), while `0`, `-1` and `1.5` are not.
/// `Value::as_u64()` would reject the `5000.0` spelling and diverge, so the
/// comparison goes through `f64`.
fn json_positive_int(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number > 0.0 && number.fract() == 0.0)
}

/// zod's `z.number().int().nonnegative()`, same reasoning; `maxRestarts: 0` is
/// legal (`schemas.ts:781-786`).
fn json_nonnegative_int(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number >= 0.0 && number.fract() == 0.0)
}

/// The rules `LspServerConfigSchema` (`schemas.ts:708-788`) enforces that the Rust
/// `LspServerConfig` struct cannot: `z.strictObject` rejects unknown keys,
/// `fileExtension()` requires a leading dot and a second character,
/// `nonEmptyString()` rejects `""`, and `transport` is a closed enum. Without this
/// pass, a config legacy hides (a typo'd extra key — oracle case `H`, and a bare
/// `ts` extension key — oracle case `M`) would advertise here, which is a false
/// positive on the one predicate that decides whether the tool is offered.
///
/// Checks that serde/`validate_server_config` already make on the same value
/// (`command` non-empty, `extensionToLanguage` non-empty) are deliberately not
/// duplicated.
fn lsp_schema_problem(server_name: &str, value: &Value) -> Option<String> {
    const KNOWN: [&str; 12] = [
        "command",
        "args",
        "extensionToLanguage",
        "transport",
        "env",
        "initializationOptions",
        "settings",
        "workspaceFolder",
        "startupTimeout",
        "shutdownTimeout",
        "restartOnCrash",
        "maxRestarts",
    ];
    let Some(object) = value.as_object() else {
        // The schema is an object; anything else is `invalid_type`.
        return Some(format!(
            "Invalid input: expected object, received {} (server \"{server_name}\")",
            match value {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            }
        ));
    };
    let unknown: Vec<String> = object
        .keys()
        .filter(|key| !KNOWN.contains(&key.as_str()))
        .map(|key| format!("'{key}'"))
        .collect();
    if !unknown.is_empty() {
        return Some(format!(
            "Unrecognized key(s) in object: {} (server \"{server_name}\")",
            unknown.join(", ")
        ));
    }
    if let Some(args) = object.get("args") {
        let bad = !args.is_array()
            || args.as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.as_str().is_none_or(str::is_empty))
            });
        if bad {
            return Some(format!(
                "Invalid input: expected an array of non-empty strings for args (server \"{server_name}\")"
            ));
        }
    }
    if let Some(mapping) = object.get("extensionToLanguage") {
        let bad = !mapping.is_object()
            || mapping.as_object().is_some_and(|entries| {
                entries.iter().any(|(extension, language)| {
                    !extension.starts_with('.')
                        || extension.chars().count() < 2
                        || language.as_str().is_none_or(str::is_empty)
                })
            });
        if bad {
            return Some(format!(
                "File extensions must start with dot (e.g., \".ts\", not \"ts\") (server \"{server_name}\")"
            ));
        }
    }
    if let Some(transport) = object.get("transport")
        && !matches!(transport.as_str(), Some("stdio" | "socket"))
    {
        return Some(format!(
            "Invalid enum value for transport (server \"{server_name}\")"
        ));
    }
    for key in ["startupTimeout", "shutdownTimeout"] {
        if let Some(timeout) = object.get(key)
            && !json_positive_int(timeout)
        {
            return Some(format!(
                "{key} must be a positive integer (server \"{server_name}\")"
            ));
        }
    }
    if let Some(max_restarts) = object.get("maxRestarts")
        && !json_nonnegative_int(max_restarts)
    {
        return Some(format!(
            "maxRestarts must be a non-negative integer (server \"{server_name}\")"
        ));
    }
    None
}

/// Insert `(name, config)` into an ordered merge, reproducing
/// `Object.assign(servers, …)` on a plain object (`lspPluginIntegration.ts:73`,
/// `:117`): a repeated key keeps the position of its FIRST appearance and takes
/// the LATER value. Proven by oracle cases `A` and `C`
/// (`.tmp-vim-probe/lsp-plugin-sources-oracle.ts`): `.lsp.json` keys come first
/// in their own order, manifest keys after, and a collision resolves to the
/// manifest value at the `.lsp.json` slot. Position matters because
/// `LSPServerManager` routes an extension to the first server that claimed it
/// (`LSPServerManager.ts:107-117`).
fn merge_lsp_servers(
    servers: &mut Vec<(String, crate::tools::lsp_tool::LspServerConfig)>,
    incoming: Vec<(String, crate::tools::lsp_tool::LspServerConfig)>,
) {
    for (name, config) in incoming {
        match servers.iter_mut().find(|(existing, _)| *existing == name) {
            Some(slot) => slot.1 = config,
            None => servers.push((name, config)),
        }
    }
}

/// Apply the *whole* `LspServerConfigSchema` to one entry: the rules serde
/// cannot express ([`lsp_schema_problem`]) plus the ones it can (`command`
/// present, non-empty and unspaced, `extensionToLanguage` present and
/// non-empty). zod runs both identically for a `.lsp.json` and for an inline
/// record — only the *blast radius* of a failure differs between the two call
/// sites, which is what [`load_lsp_document`] and [`load_lsp_inline_entries`]
/// each encode.
///
/// Takes the order-preserving `Json` node rather than a `Value` so callers never
/// have to alphabetize a record to reach this function; the conversion to `Value`
/// happens here, for one config, where key order is irrelevant (legacy stores
/// `extensionToLanguage` in a plain object and the Rust struct in a `HashMap`).
///
/// Deliberately does NOT include the `restartOnCrash`/`shutdownTimeout` throws
/// that [`crate::tools::lsp_tool::validate_server_config`] also makes: those happen
/// later, in `createLSPServerInstance` (`LSPServerInstance.ts:95-103`), inside
/// `LSPServerManager.initialize`'s per-server `try/catch` (`:136-144`), so one such
/// server must not take its siblings with it. See [`registrable_lsp_servers`].
fn parse_lsp_entry(
    name: &str,
    node: &crate::tools::json_ordered::Json,
) -> Result<crate::tools::lsp_tool::LspServerConfig, String> {
    let value: Value = serde_json::from_str(&node.to_string_indent(0)).unwrap_or(Value::Null);
    if let Some(problem) = lsp_schema_problem(name, &value) {
        return Err(problem);
    }
    let config: crate::tools::lsp_tool::LspServerConfig = match serde_json::from_value(value) {
        Ok(config) => config,
        Err(error) => return Err(format!("{error} (server \"{name}\")")),
    };
    // zod's remaining required-field rules, mirrored so a config that serde filled
    // with `#[serde(default)]` is not accepted where legacy would reject it:
    // `command: z.string().min(1).refine(no spaces unless absolute)`
    // (`schemas.ts:710-728`), `extensionToLanguage: … .refine(len > 0)` (`:733-740`).
    if config.command.is_empty() {
        return Err(format!(
            "Invalid input: expected a non-empty string, received \"\" (server \"{name}\")"
        ));
    }
    if config.command.contains(' ') && !config.command.starts_with('/') {
        return Err(format!(
            "Command should not contain spaces. Use args array for arguments. (server \"{name}\")"
        ));
    }
    if config.extension_to_language.is_empty() {
        return Err(format!(
            "extensionToLanguage must have at least one mapping (server \"{name}\")"
        ));
    }
    Ok(config)
}

/// Load one `.lsp.json`-shaped document (the file form, used at both
/// `lspPluginIntegration.ts:68-70` and `:164-166`): ONE
/// `z.record(string, LspServerConfigSchema()).safeParse`, so a single bad entry
/// rejects the entire document and its valid siblings are lost with it. Oracle
/// `K`: `good` did not survive `bad`'s failure (result `undefined`, 1 error);
/// oracle `L`: the same pair written inline survives this loop, though
/// `PluginManifestSchema` has already rejected the manifest that carried it —
/// the loop is a second gate for descriptors that did not come from
/// [`load`], not a way around the first.
///
/// An empty object is `Ok(vec![])` — zero servers, no error, since
/// `Object.keys(servers).length > 0` is what turns the record into `undefined`
/// (`:121`), and `undefined` and `{}` both mean "contribute nothing".
fn load_lsp_document(
    parsed: &crate::tools::json_ordered::Json,
) -> Result<Vec<(String, crate::tools::lsp_tool::LspServerConfig)>, String> {
    // Iterated through the order-preserving model, NOT a `serde_json::Value`:
    // without the `preserve_order` feature that type stores objects in a
    // `BTreeMap`, while legacy's `Object.entries` order is insertion order — which
    // is what `LSPServerManager` uses to route an extension to the FIRST server
    // that claimed it (`LSPServerManager.ts:107-117`). Oracle `C` proves the order
    // survives (`.lsp.json`'s `z` before the manifest's `a`). Alphabetizing here
    // would silently change which server answers for a contested extension.
    let Some(entries) = parsed.as_object() else {
        return Err("Invalid input: expected record".to_string());
    };
    let mut accepted = Vec::new();
    let mut problems = Vec::new();
    for (name, node) in entries {
        match parse_lsp_entry(name, node) {
            Ok(config) => accepted.push((name.clone(), config)),
            Err(problem) => problems.push(problem),
        }
    }
    if problems.is_empty() {
        Ok(accepted)
    } else {
        // zod aggregates every issue in one `result.error.message`.
        Err(problems.join("; "))
    }
}

/// Parse and load a `.lsp.json`-shaped file from disk, keeping the read, parse and
/// validation failures distinct the way legacy's `catch` and `safeParse` arms do.
fn load_lsp_document_file(
    path: &Path,
) -> Result<Vec<(String, crate::tools::lsp_tool::LspServerConfig)>, LspDocumentFailure> {
    let text =
        fs::read_to_string(path).map_err(|error| LspDocumentFailure::Read(error.to_string()))?;
    let parsed = crate::tools::json_ordered::Json::parse(&text)
        .map_err(|error| LspDocumentFailure::Parse(error.to_string()))?;
    load_lsp_document(&parsed).map_err(LspDocumentFailure::Validation)
}

/// Load the inline manifest form (`lspPluginIntegration.ts:200-218`): a loop over
/// `Object.entries(decl)`, each entry validated and inserted independently, so a
/// bad entry is reported under its own name and the good ones survive (oracle `L`,
/// whose error carried `serverName: "bad"` rather than `".lsp.json"`). A manifest
/// from [`load`] cannot reach this with a bad entry — `lspServers` is validated by
/// `PluginManifestSchema` first — so this is a defensive re-check, exactly as it
/// is in legacy.
fn load_lsp_inline_entries(
    declaration: &crate::tools::json_ordered::Json,
) -> (
    Vec<(String, crate::tools::lsp_tool::LspServerConfig)>,
    Vec<(String, String)>,
) {
    let Some(entries) = declaration.as_object() else {
        return (
            Vec::new(),
            vec![(
                String::new(),
                "Invalid input: expected record, received a non-object inline lspServers entry"
                    .to_string(),
            )],
        );
    };
    let mut accepted = Vec::new();
    let mut problems = Vec::new();
    for (name, node) in entries {
        match parse_lsp_entry(name, node) {
            Ok(config) => accepted.push((name.clone(), config)),
            Err(problem) => problems.push((name.clone(), problem)),
        }
    }
    (accepted, problems)
}

/// Layer 4: drop the configs that would not survive registration, which legacy
/// checks AFTER env resolution, so a server whose only fault is one of these does
/// not count toward "a pool exists". This is what keeps the advertising predicate
/// honest: a plugin whose only server sets `restartOnCrash` registers ZERO
/// instances, `isLspConnected()` is false, and legacy hides the tool.
///
/// These are exactly the four throws reachable from `initialize()`'s per-server
/// body, in source order — `!config.command` (`LSPServerManager.ts:92-96`),
/// empty/absent `extensionToLanguage` (`:97-104`), then
/// `createLSPServerInstance`'s `restartOnCrash` / `shutdownTimeout`
/// (`LSPServerInstance.ts:95-103`) — and the `try/catch` at `:136-144` drops only
/// that server, so the rest of the map still registers.
///
/// Deliberately NOT `validate_server_config`, even though the Rust pool runs that
/// (`rust/tools/lsp_tool.rs:1500`): it also bundles zod's "command should not
/// contain spaces" rule, which in legacy runs at *schema* time on the raw value
/// (`schemas.ts:713-725`), before `resolvePluginLspEnvironment` expands `${VAR}`.
/// The shape probe showed exactly that case — `command: "${LSP_ORACLE_SPACEY}"`
/// with the var set to `has space` passed zod and reached the scoped output with a
/// spaced command, and legacy registers it. Re-checking the rule post-resolution
/// here would drop a server legacy keeps, so the space rule stays only in
/// [`parse_lsp_entry`] where it belongs. The pool's use of it is a divergence in
/// that module, not something this predicate should copy.
///
/// Returns the survivors and one `(name, reason)` per dropped server.
///
/// Scope note: this filters *registration* only. `initialize()` populates the
/// extension→server map (`:107-117`) BEFORE calling `createLSPServerInstance`
/// (`:120`), and the catch does not undo it, so a dropped server still leaves its
/// extensions routed to a name with no instance — a call-path artifact of legacy,
/// invisible to `isLspConnected()`, which reads the instance map (`:104-105`). That
/// is the right target for an advertising predicate.
fn registrable_lsp_servers(
    servers: Vec<(String, crate::tools::lsp_tool::LspServerConfig)>,
) -> (
    Vec<(String, crate::tools::lsp_tool::LspServerConfig)>,
    Vec<(String, String)>,
) {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for (name, config) in servers {
        let reason = if config.command.is_empty() {
            Some(format!("Server {name} missing required 'command' field"))
        } else if config.extension_to_language.is_empty() {
            Some(format!(
                "Server {name} missing required 'extensionToLanguage' field"
            ))
        } else if config.restart_on_crash.is_some() {
            Some(format!(
                "LSP server '{name}': restartOnCrash is not yet implemented. Remove this field from the configuration."
            ))
        } else if config.shutdown_timeout.is_some() {
            Some(format!(
                "LSP server '{name}': shutdownTimeout is not yet implemented. Remove this field from the configuration."
            ))
        } else {
            None
        };
        match reason {
            None => kept.push((name, config)),
            Some(reason) => dropped.push((name, reason)),
        }
    }
    (kept, dropped)
}

/// One rejected LSP declaration, in the two strings legacy keeps apart: the text
/// it writes to the log and the `validationError` it records on the
/// `lsp-config-invalid` `PluginError` (`lspPluginIntegration.ts:77-104`).
struct LspSourceError {
    message: String,
    validation_error: String,
}

/// Which declaration a failure belongs to. The wrapper legacy puts around the
/// underlying zod/JSON text depends on it: `Failed to read/parse .lsp.json in
/// plugin {name}` for the default file, `Failed to read/parse LSP config from
/// {decl} in plugin {name}` for a manifest path, and `… inline server "{name}" …`
/// for an inline record entry (`lspPluginIntegration.ts:75,90,171,190,207`).
#[derive(Clone, Copy)]
enum LspSource<'a> {
    /// `<plugin>/.lsp.json`
    DefaultFile,
    /// A `manifest.lspServers` path declaration (`./other.json`).
    ManifestFile(&'a str),
    /// One entry of an inline `manifest.lspServers` record.
    Inline(&'a str),
}

/// A failure from [`load_lsp_document_file`], before it is attributed to a
/// source. Legacy's `catch` distinguishes the read/parse arm from the zod
/// `safeParse` arm because their recorded `validationError` differs.
enum LspDocumentFailure {
    Read(String),
    Parse(String),
    Validation(String),
}

impl LspSource<'_> {
    /// `catch` around `readFile`/`jsonParse` (`lspPluginIntegration.ts:86-106`,
    /// `:184-199`).
    fn read_failure(self, plugin: &str, detail: &str) -> LspSourceError {
        let message = match self {
            LspSource::DefaultFile => {
                format!("Failed to read/parse .lsp.json in plugin {plugin}: {detail}")
            }
            LspSource::ManifestFile(declaration) => {
                format!(
                    "Failed to read/parse LSP config from {declaration} in plugin {plugin}: {detail}"
                )
            }
            LspSource::Inline(name) => {
                format!(
                    "Failed to read/parse LSP config from inline server \"{name}\" in plugin {plugin}: {detail}"
                )
            }
        };
        LspSourceError {
            message,
            validation_error: format!("Failed to parse JSON: {detail}"),
        }
    }

    /// The `safeParse` arm (`lspPluginIntegration.ts:75-84`, `:171-180`,
    /// `:207-215`).
    fn validation_failure(self, plugin: &str, detail: &str) -> LspSourceError {
        let message = match self {
            LspSource::DefaultFile => {
                format!("LSP config validation failed for .lsp.json in plugin {plugin}: {detail}")
            }
            LspSource::ManifestFile(declaration) => {
                format!(
                    "LSP config validation failed for {declaration} in plugin {plugin}: {detail}"
                )
            }
            LspSource::Inline(name) => {
                format!(
                    "LSP config validation failed for inline server \"{name}\" in plugin {plugin}: {detail}"
                )
            }
        };
        LspSourceError {
            message,
            validation_error: detail.to_owned(),
        }
    }

    fn document_failure(self, plugin: &str, failure: LspDocumentFailure) -> LspSourceError {
        match failure {
            LspDocumentFailure::Read(detail) | LspDocumentFailure::Parse(detail) => {
                self.read_failure(plugin, &detail)
            }
            LspDocumentFailure::Validation(detail) => self.validation_failure(plugin, &detail),
        }
    }
}

fn lsp_diagnostic(path: &Path, server_name: &str, problem: LspSourceError) -> PluginDiagnostic {
    PluginDiagnostic {
        path: path.to_path_buf(),
        message: problem.message,
        field: format!("lspServers.{server_name}"),
        severity: PluginDiagnosticSeverity::Error,
        validation_error: Some(problem.validation_error),
        kind: None,
    }
}

/// A report that has only the one string legacy logs (a whole-plugin resolution
/// throw, or a registration-time drop).
fn lsp_diagnostic_text(path: &Path, server_name: &str, message: &str) -> PluginDiagnostic {
    PluginDiagnostic {
        path: path.to_path_buf(),
        message: message.to_owned(),
        field: format!("lspServers.{server_name}"),
        severity: PluginDiagnosticSeverity::Error,
        validation_error: None,
        kind: None,
    }
}

/// `validatePathWithinPlugin` (`lspPluginIntegration.ts:28-45`) plus the
/// `RelativeJSONPath` shape the manifest schema requires
/// (`schemas.ts:162` `z.string().startsWith('./')`, `:167` `.endsWith('.json')`,
/// applied at `:799-802`). Proven by oracle `R`: `PluginManifestSchema` accepts
/// `"./ok.json"` and rejects `"other.json"`, `"../up.json"` and `"/abs.json"` with
/// `must start with "./"`.
///
/// One recorded divergence in *classification*, not outcome. Legacy rejects the
/// whole manifest at load (`pluginLoader.ts:987-1004` throws on a
/// `PluginManifestSchema` failure), so a plugin declaring `lspServers:
/// "other.json"` is not enabled at all and loses its commands, skills and MCP
/// servers too. The Rust `load()` does not run the zod manifest schema — that is a
/// separate, larger parity question — so here a bad path yields zero LSP servers
/// from that declaration and a diagnostic, leaving the plugin's other components
/// alone. Tightening `load()` to match is not this lane's call to make silently.
///
/// Also note the guard is stricter than legacy's own traversal check
/// (`rel.startsWith('..')` on the *resolved* path, so `./a/../../b.json` is allowed
/// when it lands back inside the root) because it reuses [`safe_plugin_path`],
/// which canonicalizes and therefore also rejects a path that does not exist.
/// Legacy reads such a path and reports a parse failure instead; either way the
/// declaration contributes zero servers.
fn lsp_path_within_plugin(root: &Path, declaration: &str) -> Result<PathBuf> {
    if !declaration.starts_with("./") || !declaration.ends_with(".json") {
        bail!("Invalid path: must be relative and within plugin directory");
    }
    // Legacy blocks a traversal here and `continue`s to the next declaration
    // (`lspPluginIntegration.ts:145-157`); the message is the one it logs at
    // `:146`.
    if declaration.split(['/', '\\']).any(|part| part == "..")
        || Path::new(declaration).is_absolute()
    {
        bail!("Invalid path: must be relative and within plugin directory");
    }
    // `root` here is the plain form discovery keeps for `${CLAUDE_PLUGIN_ROOT}`
    // (no `\\?\`); `safe_plugin_path` compares against a canonicalized path, so
    // hand it the canonical root instead of letting the prefix defeat the
    // containment test.
    let contained_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    safe_plugin_path(&contained_root, declaration)
}

/// Port of `loadPluginLspServers` (`lspPluginIntegration.ts:57-122`) plus
/// `loadLspServersFromManifest` (`:127-222`) for one plugin. Returns the
/// **unscoped** configs (legacy's `Record<string, LspServerConfig>`) in merge
/// order; the `plugin:{name}:` prefix is added later, by
/// [`add_plugin_scope_to_lsp_servers`], exactly as legacy splits it.
///
/// Two sources, in this order (`:63` then `:108`):
/// 1. `<root>/.lsp.json` — optional; `ENOENT` is skipped silently (`:86`), any
///    other read/parse/validation failure contributes nothing and is reported.
/// 2. `manifest.lspServers` — a `./x.json` path, an inline record, or an array
///    mixing both (`schemas.ts:797-820`).
///
/// A failure in either source never aborts the other (oracle `F`), and a plugin
/// with neither source contributes zero servers with zero diagnostics (oracle `I`).
/// The two layers differ in blast radius, and that difference is the whole point
/// of [`load_lsp_document`] vs [`load_lsp_inline_entries`].
pub fn load_plugin_lsp_servers(
    descriptor: &PluginDescriptor,
) -> (
    Vec<(String, crate::tools::lsp_tool::LspServerConfig)>,
    Vec<PluginDiagnostic>,
) {
    let mut diagnostics = Vec::new();
    // The root string legacy's `plugin.path` carries: absolute, no Rust verbatim
    // prefix. Since r124 the `${CLAUDE_PLUGIN_ROOT}` substitution used a
    // canonicalized path, which on Windows is `\\?\C:\...` — a string Node never
    // produces and a server can see in its argv/env.
    let root = plain_plugin_root(&descriptor.root);
    let mut servers = Vec::new();

    // 1. `<root>/.lsp.json` — the optional file. Absent is silent (`:86-87`);
    // present-and-bad is reported against the literal name `'.lsp.json'`
    // (`:80`, `:98`). `metadata` rather than `is_file`: legacy swallows ENOENT
    // and nothing else, so a directory or an unreadable file at that name is a
    // reported failure, not an absent source. (Measured on this host: reading a
    // directory fails with EISDIR in Node and a `PermissionDenied` io error here.)
    let default_path = root.join(LSP_CONFIG_FILENAME);
    match fs::metadata(&default_path) {
        Ok(_) => match load_lsp_document_file(&default_path) {
            Ok(configs) => merge_lsp_servers(&mut servers, configs),
            Err(failure) => diagnostics.push(lsp_diagnostic(
                &default_path,
                LSP_CONFIG_FILENAME,
                LspSource::DefaultFile.document_failure(&descriptor.name, failure),
            )),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => diagnostics.push(lsp_diagnostic(
            &default_path,
            LSP_CONFIG_FILENAME,
            LspSource::DefaultFile.read_failure(&descriptor.name, &error.to_string()),
        )),
    }

    // 2. `manifest.lspServers`. Read through the order-preserving model for the
    // same reason as the file form: the inline record's key order is what decides
    // extension routing. `load()` already parsed this manifest once, so a failure
    // to re-read it means the directory changed under us; contribute nothing rather
    // than guess.
    let declaration = fs::read_to_string(&descriptor.manifest)
        .ok()
        .and_then(|text| crate::tools::json_ordered::Json::parse(&text).ok())
        .and_then(|parsed| parsed.get("lspServers").cloned())
        .filter(|node| node != &crate::tools::json_ordered::Json::Null);
    let Some(declaration) = declaration else {
        return (servers, diagnostics);
    };
    use crate::tools::json_ordered::Json as Ordered;
    let mut from_manifest = Vec::new();
    // A bare string, a bare record, or an array mixing the two
    // (`schemas.ts:799-818`, normalized to an array at
    // `lspPluginIntegration.ts:139`).
    let declarations: Vec<&Ordered> = match &declaration {
        Ordered::Array(items) => items.iter().collect(),
        other => vec![other],
    };
    for item in declarations {
        // `typeof decl === 'string'` at `lspPluginIntegration.ts:142`.
        match item {
            Ordered::String(path) => match lsp_path_within_plugin(&root, path) {
                // File form: one document, all-or-nothing (oracle `K`).
                Ok(file) => match load_lsp_document_file(&file) {
                    Ok(configs) => from_manifest.extend(configs),
                    Err(failure) => diagnostics.push(lsp_diagnostic(
                        &root,
                        path,
                        LspSource::ManifestFile(path.as_str())
                            .document_failure(&descriptor.name, failure),
                    )),
                },
                // Oracle `E`: traversal is reported and this declaration is
                // skipped; sibling declarations in an array still load (`:157`).
                // The recorded text is the one legacy puts on the error object
                // (`validationError`, `:151`); it logs the security line beside it.
                Err(error) => diagnostics.push(lsp_diagnostic(
                    &root,
                    path,
                    LspSource::ManifestFile(path.as_str())
                        .validation_failure(&descriptor.name, &error.to_string()),
                )),
            },
            // Inline form: per-entry, survivors kept (oracle `L`).
            node => {
                let (accepted, problems) = load_lsp_inline_entries(node);
                for (name, problem) in problems {
                    diagnostics.push(lsp_diagnostic(
                        &root,
                        &name,
                        LspSource::Inline(name.as_str())
                            .validation_failure(&descriptor.name, &problem),
                    ));
                }
                from_manifest.extend(accepted);
            }
        }
    }
    merge_lsp_servers(&mut servers, from_manifest);
    (servers, diagnostics)
}

/// The path string legacy's `plugin.path` holds: absolute and plain. Discovery
/// hands `descriptor.root` in already-usable form, so only the `\\?\` form is
/// stripped — the same normalization
/// `agents.rs::strip_windows_verbatim_prefix` makes for the `@include` renderer.
/// It must NOT canonicalize: on Windows that returns the 8.3 short name for a
/// temp/profile path (`ADMINI~1`), while legacy injects the discovered path
/// verbatim into `CLAUDE_PLUGIN_ROOT` (`lspPluginIntegration.ts:267`).
fn plain_plugin_root(root: &Path) -> PathBuf {
    plain_path(root)
}

/// [`plain_plugin_root`]'s string normalization, for a path already known to be
/// absolute (the MCPB extraction directory).
fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// Port of `addPluginScopeToLspServers` (`lspPluginIntegration.ts:298-315`):
/// prefix each name with `plugin:{pluginName}:` so two plugins shipping a server
/// of the same name do not overwrite each other. Legacy also stamps
/// `scope: 'dynamic'` and `source: pluginName` on each config
/// (`:307-311`); both are dropped here on evidence, not convenience —
/// `LspServerConfig` has no such fields (`rust/tools/lsp_tool.rs:530-560`) and
/// `ScopedLspServerConfig` is `Record<string, unknown>`
/// (`src/services/lsp/types.ts:1`), with nothing in `src/services/lsp/` or
/// `src/tools/LSPTool/` ever reading `.scope` or `.source` off an LSP config
/// (grep: the only hits are `diag.source`, a diagnostic field).
pub fn add_plugin_scope_to_lsp_servers(
    servers: Vec<(String, crate::tools::lsp_tool::LspServerConfig)>,
    plugin_name: &str,
) -> Vec<(String, crate::tools::lsp_tool::LspServerConfig)> {
    servers
        .into_iter()
        .map(|(name, config)| (scoped_lsp_server_name(plugin_name, &name), config))
        .collect()
}

/// Port of `resolvePluginLspEnvironment` (`lspPluginIntegration.ts:229-292`):
/// substitute `${CLAUDE_PLUGIN_ROOT}` / `${CLAUDE_PLUGIN_DATA}`, then
/// `${user_config.KEY}`, then general `${VAR}`/`${VAR:-default}` expansion, over
/// `command`, every `args` element, every `env` value except the two injected
/// plugin paths, and `workspaceFolder` — in that order (`:237-251`).
///
/// The ordering is load-bearing in one case the caller must not paper over:
/// a `${user_config.X}` reference in a config whose manifest does NOT declare
/// `userConfig` is left literal (`:343-345` gates the lookup, oracle `Q1`), but if
/// the manifest DOES declare it and the key is not saved,
/// `substituteUserConfigVariables` throws (`pluginOptionsStorage.ts:362-366`) and
/// `config.ts:33-41` swallows that **per plugin** — the whole plugin contributes
/// zero servers, which is oracle `Q2`. That throw surfaces here as `Err` and is
/// the reason the two public entry points below differ.
///
/// `CLAUDE_PLUGIN_DATA` uses [`plugin_data_dir_path`] (pure) rather than
/// [`get_plugin_data_dir`] (which `mkdir`s), so evaluating the advertising
/// predicate never creates a directory. Legacy calls the mkdir variant eagerly
/// here (`:268`, `pluginDirectories.ts:108-123`); the substituted *string* is the
/// same either way, and the value is only ever an environment variable, so the
/// divergence is the side effect and nothing observable about it.
fn resolve_plugin_lsp_environment(
    mut config: crate::tools::lsp_tool::LspServerConfig,
    plugin_root: &Path,
    plugin_source: &str,
    plugins_dir: &Path,
    user_config: Option<&Value>,
) -> Result<crate::tools::lsp_tool::LspServerConfig> {
    let root_text = plugin_root.to_string_lossy().into_owned();
    let data_text = plugin_data_dir_path(plugins_dir, plugin_source)
        .to_string_lossy()
        .into_owned();
    // `substitutePluginVariables` normalizes `\` to `/` on win32
    // (`pluginOptionsStorage.ts:330-331`: `process.platform === 'win32' ? …`);
    // this port only builds for Windows, so the fold is unconditional. It applies
    // to the two *substituted* values only — the injected `CLAUDE_PLUGIN_ROOT`
    // env entry is the raw `plugin.path` (`lspPluginIntegration.ts:267`), which
    // is what the shape probe printed with backslashes intact.
    let forward = |value: &str| value.replace('\\', "/");

    let resolve = |value: &str| -> Result<String> {
        // `substitutePluginVariables` replaces the two plugin paths *in the input*
        // (pluginOptionsStorage.ts:332-342), so the string starts as `value`.
        let mut resolved = value
            .replace("${CLAUDE_PLUGIN_ROOT}", &forward(&root_text))
            .replace("${CLAUDE_PLUGIN_DATA}", &forward(&data_text));
        if let Some(user_config) = user_config {
            // `substituteUserConfigVariables`: every `${user_config.KEY}` must be
            // present in the saved values or this throws (`:362-366`).
            while let Some(start) = resolved.find("${user_config.") {
                let rest = &resolved[start + "${user_config.".len()..];
                let Some(end) = rest.find('}') else { break };
                let key = &rest[..end];
                let Some(replacement) = user_config.get(key).and_then(|value| match value {
                    Value::String(text) => Some(text.clone()),
                    Value::Null | Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
                    // `String(object)` in JS, i.e. "[object Object]".
                    other => Some(other.to_string()),
                }) else {
                    bail!(
                        "Missing required user configuration value: {key}. This should have been validated before variable substitution."
                    );
                };
                resolved = format!(
                    "{}{replacement}{}",
                    &resolved[..start],
                    &resolved[start + "${user_config.".len() + end + 1..]
                );
            }
        }
        // `expandEnvVarsInString` last (`:247`); a reference with no value and no
        // default stays verbatim, which is why `LSP_ORACLE_MISSING` came back
        // unchanged in the shape probe.
        Ok(crate::mcp::expand_env_vars_in_string(&resolved).expanded)
    };

    if !config.command.is_empty() {
        config.command = resolve(&config.command)?;
    }
    if let Some(args) = config.args.as_mut() {
        for arg in args.iter_mut() {
            *arg = resolve(arg)?;
        }
    }
    let mut env = config.env.take().unwrap_or_default();
    // The two injected keys are added BEFORE the loop and skipped by it
    // (`:266-275`), so a plugin cannot override `CLAUDE_PLUGIN_ROOT` and have it
    // expanded against itself.
    let mut merged = std::collections::HashMap::new();
    merged.insert(
        "CLAUDE_PLUGIN_ROOT".to_string(),
        plugin_root.to_string_lossy().into_owned(),
    );
    merged.insert(
        "CLAUDE_PLUGIN_DATA".to_string(),
        plugin_data_dir_path(plugins_dir, plugin_source)
            .to_string_lossy()
            .into_owned(),
    );
    for (key, value) in env.drain() {
        merged.insert(key, value);
    }
    for key in merged.keys().cloned().collect::<Vec<_>>() {
        if key == "CLAUDE_PLUGIN_ROOT" || key == "CLAUDE_PLUGIN_DATA" {
            continue;
        }
        let value = merged[&key].clone();
        merged.insert(key, resolve(&value)?);
    }
    config.env = Some(merged);
    if let Some(folder) = config.workspace_folder.take() {
        config.workspace_folder = Some(resolve(&folder)?);
    }
    Ok(config)
}

/// Saved `${user_config.KEY}` values for a plugin, or `None` when its manifest
/// declares no `userConfig` schema. Legacy reads them through
/// `loadPluginOptions(getPluginStorageId(plugin))` (`lspPluginIntegration.ts:344`),
/// which merges `settings.pluginConfigs[id].options` with keychain secrets
/// (`pluginOptionsStorage.ts:56-93`). Only the settings-file half is portable
/// here — the Rust CLI has no secure-storage backend, so a `sensitive: true`
/// option resolves to nothing and the caller's `Err` path (a whole-plugin dropout,
/// oracle `Q2`) is what an operator of this build actually sees for such a plugin.
fn plugin_user_config(config_root: &Path, plugin_source: &str) -> Option<Value> {
    let settings = fs::read_to_string(config_root.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())?;
    settings
        .get("pluginConfigs")?
        .get(plugin_source)?
        .get("options")
        .cloned()
}

/// Port of `getPluginLspServers` (`lspPluginIntegration.ts:322-358`): the two
/// sources of [`load_plugin_lsp_servers`], then environment resolution, then the
/// `plugin:{name}:{server}` scope.
///
/// `Err` is the oracle-`Q2` case — a config referencing a `${user_config.KEY}` the
/// plugin declared but never filled in. Legacy lets it escape to
/// `config.ts:33-41`, which drops the *plugin* and keeps the others, so callers
/// that enumerate several directories must catch per plugin rather than abort.
pub fn plugin_lsp_servers(
    descriptor: &PluginDescriptor,
    config_root: &Path,
    plugins_dir: &Path,
) -> (Result<ResolvedLspServers, String>, Vec<PluginDiagnostic>) {
    let (unscoped, diagnostics) = load_plugin_lsp_servers(descriptor);
    let source = descriptor
        .plugin_id
        .clone()
        .unwrap_or_else(|| inline_plugin_id(descriptor));
    // The gate, not an optimization: without it every plugin would read the
    // option store and any `${user_config.X}` reference would throw
    // (`lspPluginIntegration.ts:337-345`).
    //
    // The gate is TRUTHINESS ONLY — legacy reads `if (plugin.manifest.userConfig)`
    // with no emptiness check, so a manifest declaring `"userConfig": {}` passes it
    // (`lsp-userconfig-gate-oracle.ts` P4: `undefined` → keys `["plugin:demo:s"]`,
    // `{}` → `THREW: "Missing required user configuration value: TOKEN"`, and
    // `PluginManifestSchema` accepts `{}`). Only JSON `null` is falsy alongside an
    // absent field; every value the manifest schema admits is a record, and `{}` is
    // a truthy record.
    //
    // The store lookup itself NEVER returns "no values object" once the gate
    // passes: legacy `loadPluginOptions` is `settings.pluginConfigs?.[id]?.options
    // ?? {}` merged with keychain secrets (`pluginOptionsStorage.ts:56-77`), so an
    // unsaved plugin gets `{}` — and `{}` makes every `${user_config.X}` reference
    // throw. Returning `None` for "declared but nothing saved" (the shape this had
    // before) silently skips substitution and lets a plugin legacy drops survive.
    let user_config = descriptor
        .user_config
        .as_ref()
        .filter(|schema| !schema.is_null())
        .map(|_| {
            plugin_user_config(config_root, &source)
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
        });
    let root = plain_plugin_root(&descriptor.root);
    let base = root.as_path();
    let mut scoped = Vec::new();
    for (name, config) in unscoped {
        // The throw is per plugin, not per server: legacy propagates it out of
        // `getPluginLspServers` and `config.ts:33-41` drops the whole plugin.
        match resolve_plugin_lsp_environment(
            config,
            base,
            &source,
            plugins_dir,
            user_config.as_ref(),
        ) {
            Ok(resolved) => scoped.push((name, resolved)),
            Err(error) => return (Err(error.to_string()), diagnostics),
        }
    }
    // `:357` — scope is applied after resolution, so a substitution never sees a
    // prefixed name.
    (
        Ok(add_plugin_scope_to_lsp_servers(scoped, &descriptor.name)),
        diagnostics,
    )
}

/// Port of `getAllLspServers()` (`src/services/lsp/config.ts:15-79`) over an
/// explicit list of plugin directories, then the registration filter
/// `LSPServerManager.initialize` applies to the merged result.
///
/// Three distinct failure radii, in the order legacy applies them:
/// * per plugin — a resolution throw drops that plugin and keeps the others
///   (`config.ts:33-41`);
/// * merge order — later plugins win a name collision via `Object.assign`
///   (`config.ts:45-62`), unreachable in practice because keys are scoped by
///   plugin name and [`discover`] rejects a duplicate name, but the ordering is
///   kept stable (`discover` sorts by name, `:664`) so extension routing is
///   deterministic;
/// * per server — a config `createLSPServerInstance` throws on is dropped without
///   taking its siblings (`LSPServerManager.ts:136-144`), which is why this runs
///   AFTER the merge, not inside the per-plugin loop.
pub fn resolve_all_plugin_lsp_servers(
    directories: &[PathBuf],
    config_root: &Path,
    plugins_dir: &Path,
) -> PluginLspServerReport {
    let mut report = PluginLspServerReport::default();
    let discovery = discover(directories);
    for descriptor in &discovery.plugins {
        let (servers, diagnostics) = plugin_lsp_servers(descriptor, config_root, plugins_dir);
        report.diagnostics.extend(diagnostics);
        match servers {
            Ok(servers) => merge_lsp_servers(&mut report.servers, servers),
            Err(error) => report.diagnostics.push(lsp_diagnostic_text(
                &descriptor.manifest,
                &descriptor.name,
                &error,
            )),
        }
    }
    let (kept, dropped) = registrable_lsp_servers(std::mem::take(&mut report.servers));
    report.servers = kept;
    for (name, reason) in dropped {
        report.diagnostics.push(lsp_diagnostic_text(
            Path::new(LSP_CONFIG_FILENAME),
            &name,
            &reason,
        ));
    }
    report.diagnostics.extend(discovery.diagnostics);
    report
}

/// The predicate the `LSP` advertising gate needs, from one resolved pass:
/// **would legacy register at least one server?** Returns the configs too so the
/// caller builds its `LspServerPool` from the same data rather than resolving
/// twice (the "one pass" the decision doc asks for,
/// `LSP_ADVERTISE_DECISION.md:160-163`).
///
/// This is legacy's bar, not an approximation. `isLspConnected()`
/// (`manager.ts:100-110`) asks for a non-empty server map with one entry not in
/// `error`, and `LSPServerManager.initialize()` only *creates* instances
/// (`LSPServerManager.ts:120-121`) which start in `'stopped'`
/// (`LSPServerInstance.ts:113`) — the child spawns lazily on first use
/// (`LSPServerManager.ts:215-233`). A configured, never-started server therefore
/// satisfies it, which the advertise probe recorded directly
/// (`isLspConnected with 1 STOPPED server: true`).
///
/// The caller still owes two things this cannot know: the `ENABLE_LSP_TOOL` env
/// gate, and the `--bare`/`CLAUDE_CODE_SIMPLE` half, under which
/// `initializeLspServerManager()` returns before making a manager at all
/// (`manager.ts:148-150`), so a pool built while bare would advertise something
/// legacy hides.
pub fn lsp_server_configs_for_advertising(
    directories: &[PathBuf],
    config_root: &Path,
    plugins_dir: &Path,
) -> Vec<(String, crate::tools::lsp_tool::LspServerConfig)> {
    resolve_all_plugin_lsp_servers(directories, config_root, plugins_dir).servers
}

/// Boolean view of [`lsp_server_configs_for_advertising`] for a caller that only
/// gates and does not need the pool.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn lsp_server_configs_present(
    directories: &[PathBuf],
    config_root: &Path,
    plugins_dir: &Path,
) -> bool {
    !lsp_server_configs_for_advertising(directories, config_root, plugins_dir).is_empty()
}

// ---------------------------------------------------------------------------
// plugin hooks
// ---------------------------------------------------------------------------

/// Load a plugin's hooks into the Rust process-hook runner.
///
/// The hooks document uses the legacy settings shape, so parsing, matcher
/// semantics, `if` conditions, `once`, `async` and the exit-code contract all
/// come from [`crate::hooks`]. `${CLAUDE_PLUGIN_ROOT}` is expanded to the
/// canonical plugin root, which is also the working directory for command
/// hooks. Hook types without a runner (prompt, agent) are reported through
/// `ProcessHooks::unsupported` rather than dropped.
pub fn load_plugin_hooks(descriptor: &PluginDescriptor) -> Result<crate::hooks::ProcessHooks> {
    let root = descriptor
        .root
        .canonicalize()
        .context("plugin root disappeared")?;
    let mut hooks = crate::hooks::ProcessHooks::new();
    // `loadedHookPaths` (`pluginLoader.ts:1615`): legacy tracks every hooks file
    // already merged, keyed on `realpath`, and seeds the set with the standard
    // `hooks/hooks.json` because that file is read unconditionally below
    // (`:1619-1628`). The set is what stops a manifest from re-emitting a file
    // the plugin has already contributed — the standard file named again, or
    // the same additional file listed twice — which is observable, since hooks
    // accumulate into a list rather than a name-keyed map
    // (`hooks.rs::ProcessHooks::add_command`).
    //
    // Canonical paths, not the manifest's spelling: a symlink, a `.`/`..`
    // segment or a different letter case all reach the same file, and legacy
    // resolves before comparing (`:1690`). `canonicalize` here is the same
    // operation `safe_plugin_path` already performs on each path it returns.
    let mut loaded_hook_paths: HashSet<PathBuf> = HashSet::new();
    let default_path = root.join("hooks").join("hooks.json");
    if default_path.is_file() {
        merge_plugin_hook_file(
            descriptor,
            &root,
            &default_path,
            &mut hooks,
            &mut loaded_hook_paths,
        )
        .with_context(|| format!("plugin {} hooks are invalid", descriptor.name))?;
    }

    let manifest: Value = serde_json::from_str(&read_text_with_limit(
        &descriptor.manifest,
        MAX_PLUGIN_MANIFEST_BYTES,
        "plugin manifest",
    )?)?;
    if let Some(spec) = manifest.get("hooks") {
        merge_plugin_hook_spec(descriptor, &root, spec, &mut hooks, &mut loaded_hook_paths)
            .with_context(|| format!("plugin {} hooks are invalid", descriptor.name))?;
    }

    // Stamp the plugin root and expand the template variable, matching
    // `execCommandHook`'s `${CLAUDE_PLUGIN_ROOT}` substitution.
    //
    // `command.source` carries the plugin **id**, not the bare manifest name:
    // legacy registers plugin hooks as `pluginId: plugin.source`
    // (`loadPluginHooks.ts:77-79`), and `plugin.source` is `name@marketplace`
    // (`pluginLoader.ts:874`) or `name@inline` for `--plugin-dir` plugins
    // (`:2965`). The id is what the persistent data dir is keyed by —
    // `getPluginDataDir` sanitizes the whole id into `data/{name}-{marketplace}`
    // (`pluginDirectories.ts:92-100`) — so a bare name here would resolve
    // `${CLAUDE_PLUGIN_DATA}` to the wrong directory once a runner consumes it.
    let plugin_root = root.to_string_lossy().into_owned();
    let plugin_source = descriptor
        .plugin_id
        .clone()
        .unwrap_or_else(|| inline_plugin_id(descriptor));
    hooks.map_commands(|_, command| {
        command.cwd = Some(root.clone());
        command.source = Some(plugin_source.clone());
        command.program = command
            .program
            .replace("${CLAUDE_PLUGIN_ROOT}", &plugin_root);
        command.args = command
            .args
            .iter()
            .map(|arg| arg.replace("${CLAUDE_PLUGIN_ROOT}", &plugin_root))
            .collect();
        if let Some(url) = &command.http_url {
            command.http_url = Some(url.replace("${CLAUDE_PLUGIN_ROOT}", &plugin_root));
        }
        // Messages and dedup keys read `command_text()`, which prefers the
        // unwrapped configured command (`crate::hooks::HookCommand`). Expand the
        // template there too, or a plugin hook would report the literal
        // `${CLAUDE_PLUGIN_ROOT}` where legacy shows the expanded path.
        if let Some(raw) = &mut command.display_command {
            *raw = raw.replace("${CLAUDE_PLUGIN_ROOT}", &plugin_root);
        }
    });
    Ok(hooks)
}

fn merge_plugin_hook_spec(
    descriptor: &PluginDescriptor,
    root: &Path,
    spec: &Value,
    hooks: &mut crate::hooks::ProcessHooks,
    loaded_paths: &mut HashSet<PathBuf>,
) -> Result<()> {
    match spec {
        Value::String(path) => {
            // `validatePluginPaths` records a `path-not-found` error and keeps
            // loading the plugin (`pluginLoader.ts:1265-1307`); the hooks file
            // is never handed to `loadPluginHooks`, whose first line throws
            // for a missing path (`:1228-1232`). A stale manifest entry must
            // therefore drop that one source, not fail the plugin — in
            // `main.rs` a `?` here aborts the whole session's plugin set.
            //
            // `safe_plugin_path` canonicalizes, so its first failure on a
            // missing entry is `NotFound`; every other failure (absolute path,
            // `..`, escape) is still fatal.
            let path = match safe_plugin_path(root, path) {
                Ok(path) => path,
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
                {
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            if !path.is_file() {
                return Ok(());
            }
            merge_plugin_hook_file(descriptor, root, &path, hooks, loaded_paths)
        }
        Value::Array(items) => {
            for item in items {
                merge_plugin_hook_spec(descriptor, root, item, hooks, loaded_paths)?;
            }
            Ok(())
        }
        Value::Object(_) => {
            let loaded = crate::hooks::load_hooks_settings(spec)?;
            hooks.extend(&loaded);
            Ok(())
        }
        _ => bail!("plugin hooks must be an object, array, or relative JSON path"),
    }
}

fn merge_plugin_hook_file(
    descriptor: &PluginDescriptor,
    root: &Path,
    path: &Path,
    hooks: &mut crate::hooks::ProcessHooks,
    loaded_paths: &mut HashSet<PathBuf>,
) -> Result<()> {
    let path = path.canonicalize()?;
    if !path.starts_with(root) || !path.is_file() {
        bail!("plugin hooks file must be inside the plugin root");
    }
    // Legacy skips a repeat outright (`pluginLoader.ts:1690`) — the file is not
    // re-read and its hooks are not merged a second time. Insert-then-check, so
    // the first sighting wins and every later one is a no-op.
    if !loaded_paths.insert(path.clone()) {
        return Ok(());
    }
    let value: Value = serde_json::from_str(&read_text_with_limit(
        &path,
        MAX_PLUGIN_HOOKS_BYTES,
        "plugin hooks file",
    )?)
    .with_context(|| format!("invalid plugin hooks file {}", path.display()))?;
    merge_plugin_hook_spec(descriptor, root, &value, hooks, loaded_paths)
}

fn safe_plugin_path(root: &Path, relative: &str) -> Result<PathBuf> {
    if relative.is_empty()
        || Path::new(relative).is_absolute()
        || relative.contains("://")
        || relative.split(['/', '\\']).any(|part| part == "..")
    {
        bail!("plugin path must be relative and stay inside the plugin root");
    }
    let path = root.join(relative);
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(root) {
        bail!("plugin path escaped the plugin root");
    }
    Ok(canonical)
}

// ---------------------------------------------------------------------------
// marketplace documents
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarketplaceOwner {
    pub name: Option<String>,
    pub email: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarketplacePlugin {
    pub name: String,
    /// Raw `source` value: a relative path string, or an object with a
    /// `source` discriminator. The schema's object arms are `npm`, `pip`,
    /// `url`, `github` and `git-subdir` (`schemas.ts:1062-1161`);
    /// `directory`, `file` and `git` are not kinds at all — legacy spells a git
    /// repository `url` (`pluginLoader.ts:948`), so that is the only spelling
    /// this field admits.
    ///
    /// A string source **must** start with `./` — `PluginSourceSchema`'s only
    /// string arm is `RelativePath` (`schemas.ts:162`), so a bare spelling never
    /// parses ([`parse_marketplace_manifest`] hard-fails and
    /// [`validate_marketplace`] reports it at `plugins.<i>.source`).
    pub source: Value,
    pub description: Option<String>,
    pub version: Option<String>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    /// Require the plugin folder to contain its own manifest.
    pub strict: bool,
    /// Dependencies declared by the entry itself.
    ///
    /// `PluginMarketplaceEntrySchema` is `PluginManifestSchema().partial()
    /// .extend({...})` (`schemas.ts:1254-1284`), so the entry may carry the
    /// manifest's `dependencies` field, and an install driven from the entry
    /// has to install that closure. Parsed by the same [`parse_dependencies`]
    /// the plugin manifest uses, so `demo@tools@^1.2` normalizes identically
    /// in both shapes (`DependencyRefSchema`, `schemas.ts:1367-1390`).
    pub dependencies: Vec<PluginDependency>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarketplaceManifest {
    pub name: String,
    pub owner: Option<MarketplaceOwner>,
    pub plugins: Vec<MarketplacePlugin>,
    pub force_remove_deleted_plugins: bool,
    /// `metadata.pluginRoot`: base directory for relative plugin sources.
    pub plugin_root: Option<String>,
    pub description: Option<String>,
    pub allow_cross_marketplace_dependencies_on: Vec<String>,
    /// Directory the manifest was read from; relative sources resolve here.
    pub root: PathBuf,
    pub manifest_path: PathBuf,
}

/// `MarketplaceNameSchema` (`schemas.ts:216-246`) with the schema's own
/// messages, first failure wins in the schema's refine order. Legacy runs this
/// inside `PluginMarketplaceSchema().safeParse`, which is the **load gate**
/// (`parseFileWithSchema` throws `ConfigParseError: Invalid schema: ...`), so
/// [`parse_marketplace_manifest`] hard-fails on it and
/// [`validate_marketplace`] reports it as a problem.
///
/// The path-safety refine matters beyond cosmetics: the marketplace name is a
/// directory name under `marketplaces/` (`marketplaceManager.ts:1709` joins it
/// onto the cache dir, guarded there by the same rule) and, in
/// `known_marketplaces.json`, a JSON key next to the sentinels `inline` and
/// `builtin` this CLI builds ids with.
fn marketplace_name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("Marketplace must have a name");
    }
    if name.contains(' ') {
        return Some(
            "Marketplace name cannot contain spaces. Use kebab-case (e.g., \"my-marketplace\")",
        );
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") || name == "." {
        return Some(
            "Marketplace name cannot contain path separators (/ or \\), \"..\" sequences, or be \".\"",
        );
    }
    if is_blocked_official_name(name) {
        return Some("Marketplace name impersonates an official Anthropic/Claude marketplace");
    }
    if name.to_lowercase() == "inline" {
        return Some("Marketplace name \"inline\" is reserved for --plugin-dir session plugins");
    }
    if name.to_lowercase() == BUILTIN_MARKETPLACE_NAME {
        return Some("Marketplace name \"builtin\" is reserved for built-in plugins");
    }
    None
}

/// `ALLOWED_OFFICIAL_MARKETPLACE_NAMES` (`schemas.ts:19-28`): reserved for
/// Anthropic's own marketplaces, and therefore exempt from the impersonation
/// check.
const ALLOWED_OFFICIAL_MARKETPLACE_NAMES: [&str; 8] = [
    "claude-code-marketplace",
    "claude-code-plugins",
    "claude-plugins-official",
    "anthropic-marketplace",
    "anthropic-plugins",
    "agent-skills",
    "life-sciences",
    "knowledge-work-plugins",
];

/// `isBlockedOfficialName` (`schemas.ts:87-101`): the allowlist (compared
/// lowercased), then a ban on every character outside printable ASCII
/// (homograph defence, `NON_ASCII_PATTERN`), then
/// `BLOCKED_OFFICIAL_NAME_PATTERN` (`schemas.ts:71-72`):
///
/// ```text
/// /(?:official[^a-z0-9]*(anthropic|claude)
///  |(?:anthropic|claude)[^a-z0-9]*official
///  |^(?:anthropic|claude)[^a-z0-9]*(marketplace|plugins|official))/i
/// ```
///
/// Spelled as a matcher so the module stays regex-free. Under `/i`, `[^a-z0-9]`
/// is "any character that is not an ASCII letter or digit", so each alternative
/// is "keyword, skip non-alphanumerics, keyword" — the skip cannot jump over an
/// alphanumeric, and once the non-ASCII check above has passed the text is
/// plain ASCII, which is why `as_bytes` slices are safe here.
fn is_blocked_official_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    if ALLOWED_OFFICIAL_MARKETPLACE_NAMES.contains(&lower.as_str()) {
        return false;
    }
    if name
        .chars()
        .any(|character| !matches!(character, '\u{20}'..='\u{7E}'))
    {
        return true;
    }
    let text = lower.as_bytes();
    let skip_non_alphanumeric = |mut index: usize| {
        while index < text.len() && !text[index].is_ascii_alphanumeric() {
            index += 1;
        }
        index
    };
    let matches_at =
        |index: usize, word: &[u8]| text.get(index..).is_some_and(|rest| rest.starts_with(word));
    // `official … anthropic|claude`, any occurrence.
    let mut search_from = 0;
    while let Some(found) = text[search_from..]
        .windows(b"official".len())
        .position(|window| window == b"official")
    {
        let position = search_from + found;
        let next = skip_non_alphanumeric(position + b"official".len());
        if matches_at(next, b"anthropic") || matches_at(next, b"claude") {
            return true;
        }
        search_from = position + 1;
    }
    // `anthropic|claude … official`, any occurrence.
    for head in [b"anthropic".as_slice(), b"claude".as_slice()] {
        let mut search_from = 0;
        while let Some(found) = text[search_from..]
            .windows(head.len())
            .position(|window| window == head)
        {
            let position = search_from + found;
            let next = skip_non_alphanumeric(position + head.len());
            if matches_at(next, b"official") {
                return true;
            }
            search_from = position + 1;
        }
    }
    // `^anthropic|claude … marketplace|plugins|official`.
    for head in [b"anthropic".as_slice(), b"claude".as_slice()] {
        if matches_at(0, head) {
            let next = skip_non_alphanumeric(head.len());
            if matches_at(next, b"marketplace")
                || matches_at(next, b"plugins")
                || matches_at(next, b"official")
            {
                return true;
            }
        }
    }
    false
}

/// Resolve a marketplace manifest from a path that *already names* a manifest
/// file, or from a directory containing `.claude-plugin/marketplace.json`
/// (preferred) or `marketplace.json`.
///
/// This is the **cached-read** resolver and it deliberately has **no extension
/// requirement**, because legacy's cached reader has none: `readCachedMarketplace`
/// (`marketplaceManager.ts:2058-2074`) tries `installLocation/.claude-plugin/
/// marketplace.json`, and on `ENOENT`/`ENOTDIR` falls back to `installLocation`
/// itself — with no suffix test anywhere. That fallback is load-bearing for a
/// `url` marketplace, because legacy's own add path renames the downloaded
/// `{tempName}.json` to `finalCachePath = join(cacheDir, marketplace.name)`
/// (`:1709`, renamed at `:1738`), i.e. an **extensionless** file. Probed:
/// a `url` entry whose `installLocation` is `marketplaces/url-bare` reads OK
/// under legacy, so a suffix gate here would reject state legacy itself wrote.
///
/// The strict `.json` rule that *does* exist in legacy belongs to the **add
/// input** boundary, not to this function — see [`add_local_marketplace`] and
/// `parseMarketplaceInput.ts:126-140`. Collapsing the two gates into this one
/// was the defect: it made the read path as strict as the add path.
pub fn marketplace_manifest_path(path: &Path) -> Result<PathBuf> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if path.is_dir() {
        let nested = path.join(".claude-plugin").join("marketplace.json");
        if nested.is_file() {
            return Ok(nested);
        }
        let flat = path.join("marketplace.json");
        if flat.is_file() {
            return Ok(flat);
        }
        bail!(
            "marketplace directory is missing .claude-plugin/marketplace.json: {}",
            path.display()
        );
    }
    bail!("marketplace path does not exist: {}", path.display())
}

pub fn load_marketplace_manifest(path: &Path) -> Result<MarketplaceManifest> {
    let manifest_path = marketplace_manifest_path(path)?;
    let value: Value = serde_json::from_str(&read_text_with_limit(
        &manifest_path,
        MAX_PLUGIN_MANIFEST_BYTES,
        "marketplace manifest",
    )?)
    .with_context(|| format!("invalid marketplace manifest {}", manifest_path.display()))?;
    let root = manifest_path
        .parent()
        .map(|parent| {
            // `.claude-plugin/marketplace.json` -> the plugin root above it.
            if parent.file_name().and_then(|name| name.to_str()) == Some(".claude-plugin") {
                parent.parent().unwrap_or(parent).to_path_buf()
            } else {
                parent.to_path_buf()
            }
        })
        .unwrap_or_else(|| PathBuf::from("."));
    // Canonicalize so relative plugin sources can be containment-checked
    // against a resolved root.
    let root = root.canonicalize().unwrap_or(root);
    let canonical_manifest = manifest_path
        .canonicalize()
        .with_context(|| format!("could not resolve {}", manifest_path.display()))?;
    if !canonical_manifest.starts_with(&root) {
        bail!(
            "marketplace manifest escaped the marketplace root: {}",
            manifest_path.display()
        );
    }
    parse_marketplace_manifest(&value, root, manifest_path)
}

/// One field of a `PluginSourceSchema` object arm, as the schema declares it.
#[derive(Clone, Copy)]
enum SourceField {
    /// `z.string()` — required, rejects a missing field.
    RequiredString,
    /// `z.string().min(1)` — `git-subdir`'s `path`.
    RequiredNonEmptyString,
    /// `z.string().optional()`
    OptionalString,
    /// `z.string().url().optional()`
    OptionalUrl,
    /// `gitSha().optional()`
    OptionalGitSha,
}

/// `PluginSourceSchema` (`schemas.ts:1062-1161`) applied to one marketplace
/// entry's `source`.
///
/// The union has one string arm (`RelativePath`, `z.string().startsWith('./')`,
/// `schemas.ts:162`) and exactly five object arms: `npm`, `pip`, `url`,
/// `github`, `git-subdir`. There is no `directory`, `file` or `git` object arm —
/// each is rejected with a bare `Invalid input` at the source path.
///
/// `url` is the schema's only git spelling: legacy's executor reads it through
/// `installFromGit` (`pluginLoader.ts:948`), and that is what the fetch path and
/// the integration fixture `tests/plugin_fetch_lane_r83.rs` use for clones.
///
/// Probed against the real schema under bun (`PluginSourceSchema().safeParse`):
///
/// ```text
/// "./a"                                            -> OK
/// "a"                                              -> Invalid string: must start with "./"
/// 42                                               -> Invalid input
/// {"source":"directory","path":"x"}                -> Invalid input
/// {"source":"file","path":"x"}                     -> Invalid input
/// {"source":"git","url":"u"}                       -> Invalid input
/// {"source":"npm"}                                 -> Invalid input
/// {"source":"npm","package":42}                    -> Invalid input
/// {"source":"npm","package":"x","version":5}       -> Invalid input
/// {"source":"npm","package":"x","registry":"nope"} -> registry: Invalid URL
/// {"source":"git-subdir","url":"u"}                -> Invalid input
/// {"source":"git-subdir","url":"u","path":""}      -> path: Too small: expected string to have >=1 characters
/// {"source":"url","url":"u","sha":"abc"}           -> sha: Too small: expected string to have >=40 characters,
///                                                     sha: Must be a full 40-character lowercase git commit SHA
/// ```
///
/// [`union_violations`] reproduces that split: a branch failing a shape check is
/// hard and loses the union, while a lone branch failing only checks keeps its
/// own paths and messages. Unknown keys are stripped, as `z.object` does, so an
/// extra field never rejects an entry.
fn plugin_source_violations(path: &[String], value: &Value) -> Vec<Violation> {
    let string_arm = match value {
        Value::String(text) => relative_path_violations(path, text, None),
        _ => vec![type_violation(path, "string", Some(value))],
    };
    let Some(object) = value.as_object() else {
        return union_violations(path, vec![string_arm]);
    };
    union_violations(
        path,
        vec![
            string_arm,
            // `package` is `NpmPackageNameSchema().or(z.string())`
            // (`schemas.ts:1070-1074`), so any string is accepted.
            source_object_arm(
                path,
                object,
                "npm",
                &[
                    ("package", SourceField::RequiredString),
                    ("version", SourceField::OptionalString),
                    ("registry", SourceField::OptionalUrl),
                ],
            ),
            source_object_arm(
                path,
                object,
                "pip",
                &[
                    ("package", SourceField::RequiredString),
                    ("version", SourceField::OptionalString),
                    ("registry", SourceField::OptionalUrl),
                ],
            ),
            source_object_arm(
                path,
                object,
                "url",
                &[
                    ("url", SourceField::RequiredString),
                    ("ref", SourceField::OptionalString),
                    ("sha", SourceField::OptionalGitSha),
                ],
            ),
            source_object_arm(
                path,
                object,
                "github",
                &[
                    ("repo", SourceField::RequiredString),
                    ("ref", SourceField::OptionalString),
                    ("sha", SourceField::OptionalGitSha),
                ],
            ),
            source_object_arm(
                path,
                object,
                "git-subdir",
                &[
                    ("url", SourceField::RequiredString),
                    ("path", SourceField::RequiredNonEmptyString),
                    ("ref", SourceField::OptionalString),
                    ("sha", SourceField::OptionalGitSha),
                ],
            ),
        ],
    )
}

/// One object arm of [`plugin_source_violations`]: the `source` literal, then
/// the fields the arm declares.
fn source_object_arm(
    path: &[String],
    object: &serde_json::Map<String, Value>,
    kind: &str,
    fields: &[(&str, SourceField)],
) -> Vec<Violation> {
    match object.get("source") {
        Some(Value::String(found)) if found == kind => {}
        // A literal mismatch aborts the branch. Its own message never reaches
        // the caller: a hard failure in every branch is what makes the union
        // report `Invalid input` at the source path.
        Some(_) => {
            return vec![Violation::hard(
                &child_path(path, "source"),
                format!("Invalid input: expected \"{kind}\""),
            )];
        }
        None => {
            return vec![type_violation(&child_path(path, "source"), "string", None)];
        }
    }
    let mut issues = Vec::new();
    for &(field, shape) in fields {
        let field_path = child_path(path, field);
        let value = object.get(field);
        match (shape, value) {
            (SourceField::RequiredString, None) | (SourceField::RequiredNonEmptyString, None) => {
                issues.push(type_violation(&field_path, "string", None));
            }
            (SourceField::RequiredString, Some(value)) if !value.is_string() => {
                issues.push(type_violation(&field_path, "string", Some(value)));
            }
            (SourceField::RequiredNonEmptyString, Some(Value::String(text))) => {
                if text.is_empty() {
                    issues.push(Violation::soft(
                        &field_path,
                        "Too small: expected string to have >=1 characters",
                    ));
                }
            }
            (SourceField::RequiredNonEmptyString, Some(value)) => {
                issues.push(type_violation(&field_path, "string", Some(value)));
            }
            (SourceField::OptionalString, Some(value)) if !value.is_string() => {
                issues.push(type_violation(&field_path, "string", Some(value)));
            }
            (SourceField::OptionalUrl, Some(Value::String(text))) => {
                if !is_url(text) {
                    issues.push(Violation::soft(&field_path, "Invalid URL"));
                }
            }
            (SourceField::OptionalUrl, Some(value)) => {
                issues.push(type_violation(&field_path, "string", Some(value)));
            }
            (SourceField::OptionalGitSha, Some(value)) => {
                issues.extend(git_sha_violations(&field_path, value));
            }
            _ => {}
        }
    }
    issues
}

/// `gitSha` (`schemas.ts:1046-1054`): `.length(40)` then the lowercase-hex
/// regex. Both are checks (`continue: true`), so a bad SHA surfaces both
/// messages instead of the union's `Invalid input`.
fn git_sha_violations(path: &[String], value: &Value) -> Vec<Violation> {
    let Some(sha) = value.as_str() else {
        return vec![type_violation(path, "string", Some(value))];
    };
    let mut issues = Vec::new();
    match sha.chars().count() {
        length if length < 40 => issues.push(Violation::soft(
            path,
            "Too small: expected string to have >=40 characters",
        )),
        length if length > 40 => issues.push(Violation::soft(
            path,
            "Too big: expected string to have <=40 characters",
        )),
        _ => {}
    }
    if !(sha.len() == 40
        && sha
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    {
        issues.push(Violation::soft(
            path,
            "Must be a full 40-character lowercase git commit SHA",
        ));
    }
    issues
}

/// Parse an already-decoded marketplace document. `root` is the directory
/// relative plugin sources resolve against.
pub fn parse_marketplace_manifest(
    value: &Value,
    root: PathBuf,
    manifest_path: PathBuf,
) -> Result<MarketplaceManifest> {
    let object = value
        .as_object()
        .context("marketplace manifest must be a JSON object")?;
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .context("marketplace manifest requires a name")?;
    // `PluginMarketplaceSchema`'s name refines (`schemas.ts:216-246`): legacy
    // refuses to load such a marketplace at all, so this is a hard error, not a
    // `validate_marketplace` note.
    if let Some(problem) = marketplace_name_problem(name) {
        bail!("{problem}");
    }
    let owner = object.get("owner").and_then(|owner| {
        owner.as_object().map(|owner| MarketplaceOwner {
            name: owner.get("name").and_then(Value::as_str).map(str::to_owned),
            email: owner
                .get("email")
                .and_then(Value::as_str)
                .map(str::to_owned),
            url: owner.get("url").and_then(Value::as_str).map(str::to_owned),
        })
    });
    let plugins = object
        .get("plugins")
        .and_then(Value::as_array)
        .context("marketplace manifest requires a plugins array")?;
    let mut parsed = Vec::with_capacity(plugins.len());
    for (index, entry) in plugins.iter().enumerate() {
        let entry = entry
            .as_object()
            .context("marketplace plugin entry must be an object")?;
        let plugin_name = entry
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .context("marketplace plugin entry requires a name")?;
        // `PluginMarketplaceEntrySchema` (`schemas.ts:1254-1285`): the only
        // name refine is the space rule — unlike the marketplace name, a plugin
        // entry name may contain path separators and dots (the install cache
        // sanitizes them per component).
        if plugin_name.contains(' ') {
            bail!("Plugin name cannot contain spaces. Use kebab-case (e.g., \"my-plugin\")");
        }
        let source = entry
            .get("source")
            .cloned()
            .with_context(|| format!("marketplace plugin '{plugin_name}' requires a source"))?;
        // `PluginSourceSchema` (`schemas.ts:1062-1161`) is the gate legacy
        // applies to every entry source when it parses the document through
        // `PluginMarketplaceSchema` (`parseFileWithSchema`,
        // `marketplaceManager.ts:1372-1406`), before anything is cached, so this
        // is a load failure. The envelope below is that function's
        // `Invalid schema: <file> <path>: <message>` text (`:1399`), with the
        // issues joined the way it joins them (`, `).
        let source_path = vec!["plugins".to_owned(), index.to_string(), "source".to_owned()];
        let source_issues = plugin_source_violations(&source_path, &source);
        if !source_issues.is_empty() {
            bail!(
                "Invalid schema: {} {}",
                manifest_path.display(),
                source_issues
                    .iter()
                    .map(|issue| format!("{}: {}", issue.path.join("."), issue.message))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        parsed.push(MarketplacePlugin {
            name: plugin_name.to_owned(),
            source,
            description: entry
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            version: entry
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_owned),
            category: entry
                .get("category")
                .and_then(Value::as_str)
                .map(str::to_owned),
            tags: entry
                .get("tags")
                .and_then(Value::as_array)
                .map(|tags| {
                    tags.iter()
                        .filter_map(|tag| tag.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            strict: entry.get("strict").and_then(Value::as_bool).unwrap_or(true),
            dependencies: parse_dependencies(entry.get("dependencies").cloned())?,
        });
    }
    let metadata = object.get("metadata");
    Ok(MarketplaceManifest {
        name: name.to_owned(),
        owner,
        plugins: parsed,
        force_remove_deleted_plugins: object
            .get("forceRemoveDeletedPlugins")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        plugin_root: metadata
            .and_then(|metadata| metadata.get("pluginRoot"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        description: metadata
            .and_then(|metadata| metadata.get("description"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        allow_cross_marketplace_dependencies_on: object
            .get("allowCrossMarketplaceDependenciesOn")
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        root,
        manifest_path,
    })
}

/// Schema- and content-level validation of an already-decoded marketplace
/// document, the way `claude plugin validate` reports it.
///
/// Errors carry the `PluginMarketplaceSchema` refines plus the duplicate-name
/// check (`validatePlugin.ts:428-439`) and the `PluginSourceSchema` spelling of
/// each entry's `source`; warnings mirror
/// `validateMarketplaceManifest`'s warning block (`validatePlugin.ts:414-498`):
/// an empty `plugins` array, a missing `metadata.description`, and a
/// local-source entry whose declared version disagrees with the plugin's own
/// manifest — the case `calculatePluginVersion` silently resolves in favor of
/// the manifest. Severities let a caller print the legacy error/warning blocks
/// without guessing (`src/cli/handlers/plugins.ts:73-98`).
pub fn validate_marketplace(manifest: &MarketplaceManifest) -> Vec<PluginDiagnostic> {
    let mut diagnostics = Vec::new();
    if let Some(problem) = marketplace_name_problem(&manifest.name) {
        diagnostics.push(marketplace_diagnostic(
            manifest,
            "name",
            problem,
            PluginDiagnosticSeverity::Error,
        ));
    }
    if manifest.owner.is_none() {
        diagnostics.push(marketplace_diagnostic(
            manifest,
            "owner",
            "marketplace manifest requires an owner",
            PluginDiagnosticSeverity::Error,
        ));
    }
    if manifest.plugins.is_empty() {
        diagnostics.push(marketplace_diagnostic(
            manifest,
            "plugins",
            "Marketplace has no plugins defined",
            PluginDiagnosticSeverity::Warning,
        ));
    }
    let mut seen = BTreeSet::new();
    for (index, plugin) in manifest.plugins.iter().enumerate() {
        if !seen.insert(plugin.name.as_str()) {
            diagnostics.push(marketplace_diagnostic(
                manifest,
                format!("plugins.{index}.name"),
                format!(
                    "Duplicate plugin name \"{}\" found in marketplace",
                    plugin.name
                ),
                PluginDiagnosticSeverity::Error,
            ));
        }
        if plugin.name.contains(' ') {
            diagnostics.push(marketplace_diagnostic(
                manifest,
                format!("plugins.{index}.name"),
                "Plugin name cannot contain spaces. Use kebab-case (e.g., \"my-plugin\")",
                PluginDiagnosticSeverity::Error,
            ));
        }
        // `PluginSourceSchema` (`schemas.ts:1062-1161`), the same union the
        // loader gates on. Reporting its issues — instead of a private list of
        // "known kinds" — keeps `plugin validate`'s error block equal to what
        // legacy's safeParse produces for a manifest assembled without
        // [`parse_marketplace_manifest`]: a bare string keeps its `./` message,
        // and a `directory`/`file` object — neither of which is a schema arm —
        // is the union's own `Invalid input` at `plugins.<i>.source`.
        let source_path = vec!["plugins".to_owned(), index.to_string(), "source".to_owned()];
        for issue in plugin_source_violations(&source_path, &plugin.source) {
            diagnostics.push(marketplace_diagnostic(
                manifest,
                issue.path.join("."),
                issue.message,
                PluginDiagnosticSeverity::Error,
            ));
        }
        // Version mismatch warning (`validatePlugin.ts:441-487`): only local
        // string sources are checked — remote sources would need cloning — and
        // an unreadable plugin.json is someone else's error to report.
        if let Some(entry_version) = &plugin.version
            && let Value::String(source) = &plugin.source
            && source.starts_with("./")
            && let Ok(raw) = fs::read_to_string(
                manifest
                    .root
                    .join(source)
                    .join(".claude-plugin/plugin.json"),
            )
            && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
            && let Some(manifest_version) = parsed.get("version").and_then(Value::as_str)
            && manifest_version != entry_version
        {
            diagnostics.push(marketplace_diagnostic(
                manifest,
                format!("plugins.{index}.version"),
                format!(
                    "Entry declares version \"{entry_version}\" but {source}/.claude-plugin/plugin.json says \"{manifest_version}\". \
                     At install time, plugin.json wins (calculatePluginVersion precedence) — the entry version is silently ignored. \
                     Update this entry to \"{manifest_version}\" to match."
                ),
                PluginDiagnosticSeverity::Warning,
            ));
        }
    }
    if manifest.description.is_none() {
        diagnostics.push(marketplace_diagnostic(
            manifest,
            "metadata.description",
            "No marketplace description provided. Adding a description helps users understand what this marketplace offers",
            PluginDiagnosticSeverity::Warning,
        ));
    }
    diagnostics
}

/// One [`PluginDiagnostic`] about a marketplace document. The `path` is always
/// the manifest the finding belongs to; `field` is the legacy `ValidationError`
/// path shape (`plugins.0.name`, `metadata.description`, ...), as
/// `plugins.ts:81` renders it (`error.path: error.message`).
fn marketplace_diagnostic(
    manifest: &MarketplaceManifest,
    field: impl Into<String>,
    message: impl Into<String>,
    severity: PluginDiagnosticSeverity,
) -> PluginDiagnostic {
    PluginDiagnostic {
        path: manifest.manifest_path.clone(),
        message: message.into(),
        field: field.into(),
        severity,
        validation_error: None,
        kind: None,
    }
}

/// Resolve a plugin's on-disk source directory for **local** sources.
///
/// This is the containment-checked resolver for the one source kind that needs
/// no fetch: the relative path string (`RelativePath`, the union's only string
/// arm). `PluginSourceSchema` has no `directory`, `file` or `git` object arm, so
/// there is no object form that resolves in place. Remote kinds (`github`,
/// `url`, `npm`, `pip`, `git-subdir`) belong to
/// [`materialize_plugin_source`], which fetches first and then applies the same
/// containment rules to the fetched tree. They fail here with a message naming
/// that entry point so a caller can never mistake this function for the full
/// resolver.
pub fn resolve_local_plugin_source(
    manifest: &MarketplaceManifest,
    plugin: &MarketplacePlugin,
) -> Result<PathBuf> {
    let base = match &manifest.plugin_root {
        Some(root) => {
            let root = root.trim_start_matches("./");
            let candidate = manifest.root.join(root);
            if !candidate.starts_with(&manifest.root) {
                bail!("marketplace metadata.pluginRoot escaped the marketplace root");
            }
            candidate
        }
        None => manifest.root.clone(),
    };
    let relative = match &plugin.source {
        Value::String(path) => path.clone(),
        Value::Object(object) => match object.get("source").and_then(Value::as_str) {
            Some(kind @ ("github" | "url" | "npm" | "pip" | "git-subdir")) => bail!(
                "plugin {} source '{}' is remote: resolve it through \
                 plugins::materialize_plugin_source, which performs the fetch",
                plugin.name,
                kind
            ),
            // `directory`, `file` and `git` have no `PluginSourceSchema` arm, so
            // [`parse_marketplace_manifest`] rejects them before install.
            // Legacy's executor would land on `cachePlugin`'s default arm
            // (`pluginLoader.ts:962`).
            Some(_) => bail!(
                "plugin {} source: Unsupported plugin source type",
                plugin.name
            ),
            None => bail!(
                "plugin {} source object requires a source field",
                plugin.name
            ),
        },
        _ => bail!("plugin {} source must be a string or object", plugin.name),
    };
    let candidate = base.join(relative.trim_start_matches("./"));
    let canonical = candidate.canonicalize().with_context(|| {
        format!(
            "plugin {} source does not exist: {}",
            plugin.name,
            candidate.display()
        )
    })?;
    if !canonical.starts_with(&manifest.root) {
        bail!(
            "plugin {} source escaped the marketplace root: {}",
            plugin.name,
            relative
        );
    }
    Ok(canonical)
}

// ---------------------------------------------------------------------------
// known marketplaces
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KnownMarketplace {
    pub name: String,
    /// Raw source object (`{"source": "url", "url": ...}` or `{"source": "file",
    /// "path": ...}`), matching the legacy `known_marketplaces.json` entry.
    pub source: Value,
    pub install_location: PathBuf,
    /// `lastUpdated` ISO-8601 stamp, written by `addMarketplaceSource`
    /// (`marketplaceManager.ts:1917`) and refreshed by `refreshMarketplace`
    /// (`marketplaceManager.ts:2298`). `None` for an entry written before this
    /// field existed, so a rewrite leaves such an entry without a stale stamp.
    pub last_updated: Option<String>,
    /// `autoUpdate` (`setMarketplaceAutoUpdate`,
    /// `marketplaceManager.ts:1917-1918`): `None` when the file never recorded
    /// a choice, which is what lets [`is_marketplace_auto_update`] apply the
    /// official-marketplace default. Dropping this field on read would turn
    /// autoupdate back on for a marketplace the user explicitly turned off.
    #[serde(rename = "autoUpdate", skip_serializing_if = "Option::is_none")]
    pub auto_update: Option<bool>,
}

// ---------------------------------------------------------------------------
// plugin source fetch — src/utils/plugins/pluginLoader.ts
// ---------------------------------------------------------------------------

/// Environment variable that pins the git executable used for plugin fetches.
///
/// Not a legacy name: legacy resolves git with `whichSync('git') || 'git'`
/// (`src/utils/git.ts:212-216`). It exists here for the same reason the tests
/// need it — a process whose `PATH` has no git must be provable to fail with
/// the *git-missing* message rather than whatever a half-configured clone
/// produces, and a test cannot remove git from the host's `PATH`.
pub const PLUGIN_GIT_EXE_ENV: &str = "CODENESS_PLUGIN_GIT_EXE";

/// `GIT_NO_PROMPT_ENV` (`marketplaceManager.ts:510-513`): a fetch must fail
/// rather than block on a credential prompt that no one is there to answer.
const GIT_TERMINAL_PROMPT: &str = "0";
/// Keep submodule and redirect fetches on transports this installer validates.
const GIT_ALLOWED_PROTOCOLS: &str = "https:http:file:ssh";

/// What a fetched plugin source produced.
///
/// `path` is the directory that holds the plugin tree (after applying the
/// source's `path` subdirectory, if any). `cleanup` names the fetched root that
/// the caller must remove once it has copied the tree — legacy deletes the
/// temporary cache directory the same way (`cachePlugin`'s `rm` in the catch
/// block, `pluginLoader.ts:929-941`, and the `.git` removal at
/// `pluginInstallationHelpers.ts:328-331`).
#[derive(Debug)]
pub struct FetchedPluginSource {
    pub path: PathBuf,
    pub cleanup: Option<PathBuf>,
    /// HEAD of the clone, captured before `.git` is removed. Legacy uses it as
    /// the version when neither `plugin.json` nor the marketplace entry names
    /// one (`calculatePluginVersion` step 3/4, `pluginVersioning.ts:64-97`), and
    /// records it in `installed_plugins.json` as `gitCommitSha`.
    pub git_commit_sha: Option<String>,
}

/// Fetch a plugin source that is not on the local filesystem.
///
/// Mirrors `cachePlugin` (`pluginLoader.ts:918-965`) for the kinds that can be
/// implemented without a new crate dependency:
///
/// * `github` — availability check, shallow clone into a temporary directory,
///   verify the clone contains a plugin manifest, then hand the tree back.
///   `installFromGitHub` (`pluginLoader.ts:645-678`) synthesizes the URL and
///   delegates to `gitClone` (`:536-643`).
/// * `url` — legacy treats this as a **git** URL (`pluginLoader.ts:947-948`,
///   `installFromGit(source.url, …)`), not an archive download. It is the
///   schema's only git spelling, so a clone over `url` is the same fetch path
///   the `github` arm uses; an archive URL is refused by the named bail because
///   unpacking it needs a zip/tar reader this crate does not have.
/// * `npm` / `pip` — a package-manager install into a temporary directory,
///   gated on that manager being on `PATH`. Legacy supports npm and throws
///   "Python package plugins are not yet supported" for pip (`:959-960`).
///
/// The returned tree is **untrusted input**. Nothing in this function executes
/// anything from it: git and the package manager are the system binaries, and
/// the tree is only ever read/copied afterwards. Validation of the plugin
/// manifest is the caller's step ([`load`], which every install path already
/// runs on the staged tree).
/// `git_override` is the value of [`PLUGIN_GIT_EXE_ENV`], or `None` to read it
/// from the environment. It is a parameter rather than a hidden `env::var` read
/// so tests can exercise the "git is absent" and "git is absent but the source
/// is local" paths without mutating process-global state from a
/// multi-threaded test binary.
pub fn fetch_plugin_source(
    source: &Value,
    temp_root: &Path,
    git_override: Option<PathBuf>,
) -> Result<FetchedPluginSource> {
    let object = source.as_object().context(
        "plugin source must be a relative path or source object; \
         a fetched source is always an object",
    )?;
    let kind = object
        .get("source")
        .and_then(Value::as_str)
        .context("plugin source object is missing source")?;
    match kind {
        "github" => {
            let repo = object
                .get("repo")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("GitHub plugin source is missing repo")?;
            // `installFromGitHub` (`pluginLoader.ts:667-676`): the repo must be
            // `owner/name` over a fixed character set BEFORE it is pasted into
            // an SSH URL, so a crafted repo cannot add its own URL syntax.
            if !is_github_repo(repo) {
                bail!("Invalid GitHub repository format: {repo}. Expected format: owner/repo");
            }
            let git_url = if crate::analytics::is_env_truthy(
                std::env::var("CLAUDE_CODE_REMOTE").ok().as_deref(),
            ) {
                format!("https://github.com/{repo}.git")
            } else {
                format!("git@github.com:{repo}.git")
            };
            clone_plugin_repository(&git_url, object, temp_root, git_override.clone())
        }
        "url" => {
            // `validateGitUrl` (`pluginLoader.ts:468-490`): only https/http/
            // file and `git@host:` URLs. The check runs before the URL reaches
            // git so a shell-ish or `ext::` transport never gets the chance.
            let url = object
                .get("url")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("git plugin source is missing url")?;
            validate_git_url(url)?;
            clone_plugin_repository(url, object, temp_root, git_override.clone())
        }
        "npm" => fetch_package_source("npm", object, temp_root),
        "pip" => {
            // Legacy's own state (`pluginLoader.ts:959-960`) — a named bail, not
            // an absence. This port keeps the same refusal so a pip source is
            // never half-materialized.
            bail!("Python package plugins are not yet supported")
        }
        "git-subdir" => {
            let url = object
                .get("url")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("git-subdir plugin source is missing url")?;
            let subdir = object
                .get("path")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .context("git-subdir plugin source is missing path")?;
            if path_escapes(subdir) {
                bail!("git-subdir plugin path is unsafe: {subdir}");
            }
            // `resolveGitSubdirUrl` (`pluginLoader.ts:684-691`): GitHub
            // shorthand or any validated git URL.
            let git_url = if is_github_repo(url) {
                if crate::analytics::is_env_truthy(
                    std::env::var("CLAUDE_CODE_REMOTE").ok().as_deref(),
                ) {
                    format!("https://github.com/{url}.git")
                } else {
                    format!("git@github.com:{url}.git")
                }
            } else {
                validate_git_url(url)?;
                url.to_owned()
            };
            let fetched =
                clone_plugin_repository(&git_url, object, temp_root, git_override.clone())?;
            let root = fetched
                .cleanup
                .clone()
                .unwrap_or_else(|| fetched.path.clone());
            let subdir_path = root.join(subdir);
            let canonical = subdir_path.canonicalize().with_context(|| {
                format!(
                    "git-subdir plugin source has no '{}' directory in the clone",
                    subdir
                )
            })?;
            // The subdirectory must be inside the clone; `..` was refused above,
            // and a symlink inside the clone is the remaining way out.
            if !canonical.starts_with(&root) || !canonical.is_dir() {
                bail!("git-subdir plugin source is outside the cloned repository");
            }
            Ok(FetchedPluginSource {
                path: canonical,
                cleanup: fetched.cleanup,
                git_commit_sha: fetched.git_commit_sha,
            })
        }
        other => bail!("plugin source '{other}' is unavailable in the Rust CLI"),
    }
}

/// `installFromGitHub`'s repo test (`pluginLoader.ts:667-673`), byte-for-byte:
/// exactly one `/`, and every character an ASCII alphanumeric or `-_.` or the
/// separator itself.
fn is_github_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !owner.is_empty()
        && !name.is_empty()
        && repo
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || matches!(value, '-' | '_' | '.' | '/'))
}

/// `validateGitUrl` (`pluginLoader.ts:468-490`). Accepts `https:`, `http:`,
/// `file:` and `git@host:` URLs and refuses everything else with legacy's
/// message, so `ext::sh -c …` and `ssh://`-with-a-command cannot reach git.
fn validate_git_url(url: &str) -> Result<()> {
    if is_scp_like_git_url(url) {
        return Ok(());
    }
    match reqwest::Url::parse(url) {
        Ok(parsed) => {
            if matches!(parsed.scheme(), "https" | "http" | "file") {
                Ok(())
            } else {
                bail!(
                    "Invalid git URL protocol: {}:. Only HTTPS, HTTP, file:// and SSH (git@) URLs are supported.",
                    parsed.scheme()
                )
            }
        }
        Err(_) => bail!("Invalid git URL: {url}"),
    }
}

/// `^git@[a-zA-Z0-9.-]+:` from `validateGitUrl`'s fallback.
fn is_scp_like_git_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("git@") else {
        return false;
    };
    let Some((host, path)) = rest.split_once(':') else {
        return false;
    };
    !host.is_empty()
        && !path.is_empty()
        && host
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || matches!(value, '.' | '-'))
}

/// Clone `git_url` into a temporary directory under `temp_root`, honouring the
/// source object's `ref` and `sha`.
///
/// Mirrors `gitClone` (`pluginLoader.ts:536-643`):
/// availability check → `git clone --depth 1 --recurse-submodules
/// --shallow-submodules [--branch ref] [--no-checkout]` → for a `sha`, a shallow
/// `fetch --depth 1 origin <sha>` with an `--unshallow` fallback, then
/// `checkout <sha>` → require a plugin manifest → return the tree.
///
/// A `sha` without a valid 40-hex spelling is refused before git sees it, which
/// is the same constraint `gitSha()` puts on the schema (`schemas.ts:1046-1054`)
/// and the reason a SHA cannot be used to smuggle a revision expression.
fn clone_plugin_repository(
    git_url: &str,
    source: &serde_json::Map<String, Value>,
    temp_root: &Path,
    git_override: Option<PathBuf>,
) -> Result<FetchedPluginSource> {
    let reference = source.get("ref").and_then(Value::as_str);
    // Validate the arguments BEFORE the availability check, so a malformed
    // source is reported as malformed on every host, whether or not git is
    // installed.
    let sha = match source.get("sha").and_then(Value::as_str) {
        Some(sha) => {
            if sha.len() != 40 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
                bail!("plugin source sha must be a full 40-character hexadecimal commit SHA");
            }
            Some(sha)
        }
        None => None,
    };
    let git = resolve_git_executable(git_override.as_deref())?;
    let temp = unique_fetch_dir(temp_root, "git")?;
    let mut args = vec![
        "-c".to_owned(),
        "protocol.ext.allow=never".to_owned(),
        "clone".to_owned(),
        "--depth".to_owned(),
        "1".to_owned(),
        "--recurse-submodules".to_owned(),
        "--shallow-submodules".to_owned(),
    ];
    if let Some(reference) = reference {
        args.push("--branch".to_owned());
        args.push(reference.to_owned());
    }
    if sha.is_some() {
        // `gitClone`'s `--no-checkout` when a SHA will be checked out later.
        args.push("--no-checkout".to_owned());
    }
    args.push("--".to_owned());
    args.push(git_url.to_owned());
    args.push(temp.to_string_lossy().into_owned());
    let clone = run_git(&git, &args, None)?;
    if !clone.status_success {
        let _ = remove_tree(&temp);
        bail!(
            "Failed to clone repository: {}",
            git_failure_text(&clone, git_url)
        );
    }
    if let Some(sha) = sha {
        let shallow = run_git(
            &git,
            &["fetch", "--depth", "1", "origin", sha]
                .map(str::to_owned)
                .to_vec(),
            Some(&temp),
        )?;
        if !shallow.status_success {
            // Servers without arbitrary-SHA fetch support: try the full history.
            let unshallow = run_git(
                &git,
                &["fetch".to_owned(), "--unshallow".to_owned()],
                Some(&temp),
            )?;
            if !unshallow.status_success {
                let _ = remove_tree(&temp);
                bail!(
                    "Failed to fetch commit {sha}: {}",
                    git_failure_text(&unshallow, git_url)
                );
            }
        }
        let checkout = run_git(&git, &["checkout".to_owned(), sha.to_owned()], Some(&temp))?;
        if !checkout.status_success {
            let _ = remove_tree(&temp);
            bail!(
                "Failed to checkout commit {sha}: {}",
                git_failure_text(&checkout, git_url)
            );
        }
        let revision = head_revision(&git, &temp);
        if revision.eq_ignore_ascii_case(sha) {
            // Pinned as requested.
        } else {
            let _ = remove_tree(&temp);
            bail!("Fetched commit does not match the pinned SHA {sha} (HEAD is {revision})");
        }
    }
    // A clone with no manifest is not a plugin. Legacy reaches the same verdict
    // one step later — `cachePlugin` throws
    // "Plugin has an invalid manifest file at …" / "Failed to parse manifest"
    // (`pluginLoader.ts:993-1033`) — but it does so after copying the whole tree
    // into the cache. Checking here keeps a bad remote from ever landing in the
    // cache, and the caller's own [`load`] still validates the content.
    if !has_plugin_manifest(&temp) {
        let _ = remove_tree(&temp);
        bail!(
            "plugin source repository does not contain a plugin manifest \
             (.claude-plugin/plugin.json or plugin.json)"
        );
    }
    // Captured now, because the caller removes the fetch scratch — and with it
    // `.git` — before the versioned copy is written, exactly as legacy removes
    // `.git` from the cached tree (`pluginInstallationHelpers.ts:328-331`).
    let revision = head_revision(&git, &temp);
    Ok(FetchedPluginSource {
        path: temp.clone(),
        cleanup: Some(temp),
        git_commit_sha: Some(revision),
    })
}

/// `git rev-parse HEAD` inside a finished clone, or `"unknown"` when the clone
/// has no readable HEAD.
///
/// Legacy reads the same value through `getHeadForDir` (`gitFilesystem.ts`,
/// used by `calculatePluginVersion`, `pluginVersioning.ts:70-97`) and falls back
/// rather than failing an otherwise good install, which is why this cannot
/// return an error.
fn head_revision(git: &str, directory: &Path) -> String {
    let mut command = std::process::Command::new(git);
    command
        .args(["rev-parse", "HEAD"])
        .current_dir(directory)
        .env("GIT_TERMINAL_PROMPT", GIT_TERMINAL_PROMPT)
        .env("GIT_ASKPASS", "")
        .env("GIT_ALLOW_PROTOCOL", GIT_ALLOWED_PROTOCOLS)
        .stdin(std::process::Stdio::null());
    match command.output() {
        Ok(output) if output.status.success() => {
            let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if sha.is_empty() {
                UNKNOWN_PLUGIN_VERSION.to_owned()
            } else {
                sha
            }
        }
        _ => UNKNOWN_PLUGIN_VERSION.to_owned(),
    }
}

/// `installFromNpm` (`pluginLoader.ts:492-526`), plus the pip arm of this
/// port's own `commands.rs` path: install into a temporary prefix with scripts
/// disabled, then return the package directory.
///
/// npm is gated on the binary being on `PATH`; a missing manager is a named
/// failure, never a silent success. `--ignore-scripts` is load-bearing security:
/// a fetched package must not execute its own install hooks, and legacy's
/// `npm install` (`pluginLoader.ts:512`) does not pass it — this port is
/// stricter, deliberately, because the package is untrusted input.
fn fetch_package_source(
    manager: &str,
    source: &serde_json::Map<String, Value>,
    temp_root: &Path,
) -> Result<FetchedPluginSource> {
    let package = source
        .get("package")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .context("package plugin source is missing package")?;
    if !command_on_path(manager) {
        bail!("{manager} plugin source requires {manager} to be installed and on PATH");
    }
    let version = source.get("version").and_then(Value::as_str);
    let registry = source.get("registry").and_then(Value::as_str);
    let temp = unique_fetch_dir(temp_root, manager)?;
    let mut command = std::process::Command::new(manager);
    command.args([
        "install",
        "--prefix",
        &temp.to_string_lossy(),
        "--no-save",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ]);
    let spec = version
        .map(|version| format!("{package}@{version}"))
        .unwrap_or_else(|| package.to_owned());
    command.arg(spec);
    if let Some(registry) = registry {
        command.args(["--registry", registry]);
    }
    let output = command
        .output()
        .with_context(|| format!("{manager} plugin install requires {manager}"))?;
    if !output.status.success() {
        let _ = remove_tree(&temp);
        bail!(
            "{manager} plugin install failed for '{package}': {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let package_path = npm_package_dir(&temp, package);
    let Ok(canonical) = package_path.canonicalize() else {
        let _ = remove_tree(&temp);
        bail!("{manager} package did not materialize a plugin directory");
    };
    Ok(FetchedPluginSource {
        path: canonical,
        cleanup: Some(temp),
        git_commit_sha: None,
    })
}

/// `{prefix}/node_modules/{package}`, with the scoped `@scope/name` split out
/// the way npm lays it out.
fn npm_package_dir(prefix: &Path, package: &str) -> PathBuf {
    let modules = prefix.join("node_modules");
    match package
        .strip_prefix('@')
        .and_then(|rest| rest.split_once('/'))
    {
        Some((scope, name)) => modules.join(format!("@{scope}")).join(name),
        None => modules.join(package),
    }
}

/// True when `directory` (or one of the two manifest locations legacy checks)
/// is a plugin tree.
fn has_plugin_manifest(directory: &Path) -> bool {
    directory.join(".claude-plugin/plugin.json").is_file()
        || directory.join("plugin.json").is_file()
}

/// A `..` path component, in either separator spelling.
fn path_escapes(path: &str) -> bool {
    path.split(['/', '\\']).any(|part| part == "..")
}

/// `whichSync(command)`: walk `PATH`, and on Windows try every `PATHEXT`
/// extension (`src/utils/which.ts:12-30`). Legacy's own
/// `isCommandAvailable` (`gitAvailability.ts:21-27`) is this same lookup.
pub fn command_on_path(command: &str) -> bool {
    if let Some(override_path) = std::env::var_os(PLUGIN_GIT_EXE_ENV)
        && command == "git"
        && !override_path.is_empty()
    {
        return Path::new(&override_path).is_file();
    }
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let extensions: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(str::to_owned)
        .collect();
    for directory in std::env::split_paths(&path) {
        if directory.join(command).is_file() {
            return true;
        }
        for extension in &extensions {
            if directory.join(format!("{command}{extension}")).is_file() {
                return true;
            }
            if directory
                .join(format!("{command}{}", extension.to_lowercase()))
                .is_file()
            {
                return true;
            }
        }
    }
    false
}

/// The git binary, or legacy's availability error.
///
/// `checkGitAvailable` is called by the legacy install path before a clone
/// (`pluginLoader.ts:725-730` uses it verbatim for `git-subdir`), and the
/// message there is the shape reused here.
fn resolve_git_executable(git_override: Option<&Path>) -> Result<String> {
    let configured = match git_override {
        Some(path) => Some(path.to_path_buf()),
        None => std::env::var_os(PLUGIN_GIT_EXE_ENV).map(PathBuf::from),
    };
    if let Some(override_path) = configured {
        if !override_path.is_file() {
            bail!(
                "{PLUGIN_GIT_EXE_ENV} points at {} which is not a file; \
                 plugin sources that need git cannot be fetched",
                override_path.display()
            );
        }
        return Ok(override_path.to_string_lossy().into_owned());
    }
    if !command_on_path("git") {
        bail!(
            "git is required to fetch github/url plugin sources but was not found on PATH. \
             Install git and try again."
        );
    }
    Ok("git".to_owned())
}

/// One finished `git` invocation.
struct GitInvocation {
    status_success: bool,
    stderr: String,
}

/// Run `git` with the no-prompt environment, captured output and a bounded wait.
///
/// The timeout matches legacy's `getPluginGitTimeoutMs`
/// (`marketplaceManager.ts:515-526`): `CLAUDE_CODE_PLUGIN_GIT_TIMEOUT_MS` when
/// it parses to a positive integer, else 120 s. Legacy's `execFileNoThrowWithCwd`
/// kills the child at the deadline; this does the same.
fn run_git(git: &str, args: &[String], cwd: Option<&Path>) -> Result<GitInvocation> {
    let mut command = std::process::Command::new(git);
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", GIT_TERMINAL_PROMPT)
        .env("GIT_ASKPASS", "")
        .env("GIT_ALLOW_PROTOCOL", GIT_ALLOWED_PROTOCOLS)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = command.spawn().with_context(|| {
        format!("could not run {git}: git is required to fetch github/url plugin sources")
    })?;
    let mut pipe = child
        .stderr
        .take()
        .context("git stderr pipe was not captured")?;
    // Drain stderr on its own thread: a chatty clone that fills the pipe buffer
    // would otherwise block forever while this thread waits on `try_wait`.
    let reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        buffer
    });
    let timeout = plugin_git_timeout();
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    bail!(
                        "git clone timed out after {}s. The repository may be too large for the \
                         current timeout; set CLAUDE_CODE_PLUGIN_GIT_TIMEOUT_MS to increase it.",
                        timeout.as_secs()
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = reader.join();
                return Err(error).context("git wait failed");
            }
        }
    };
    let stderr = reader.join().unwrap_or_default();
    Ok(GitInvocation {
        status_success: status.success(),
        stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
    })
}

/// `getPluginGitTimeoutMs` (`marketplaceManager.ts:515-526`).
fn plugin_git_timeout() -> std::time::Duration {
    let parsed = std::env::var("CLAUDE_CODE_PLUGIN_GIT_TIMEOUT_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|value| *value > 0);
    std::time::Duration::from_millis(parsed.unwrap_or(120_000))
}

/// The failure text legacy puts after its own prefix (`pluginLoader.ts:558-566`
/// throws `Failed to clone repository: ${stderr}`). An empty stderr falls back
/// to the exit description, because git can fail without writing one
/// (`marketplaceManager.ts:975-982`), and the URL is redacted before it is
/// embedded — `redactUrlCredentials` (`marketplaceManager.ts:1213-1232`).
fn git_failure_text(invocation: &GitInvocation, git_url: &str) -> String {
    let redacted = redact_url_credentials(git_url);
    if invocation.stderr.trim().is_empty() {
        return format!(
            "git exited with a failure status and wrote no stderr (source: {redacted}). \
             Run with --debug to see the full command."
        );
    }
    invocation.stderr.replace(git_url, &redacted)
}

/// `redactUrlCredentials` (`marketplaceManager.ts:1213-1232`): on http(s) URLs
/// both user and password become `***`; anything else passes through.
fn redact_url_credentials(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return url.to_owned();
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return url.to_owned();
    }
    if parsed.username().is_empty() && parsed.password().is_none() {
        return url.to_owned();
    }
    if !parsed.username().is_empty() {
        let _ = parsed.set_username("***");
    }
    if parsed.password().is_some() {
        let _ = parsed.set_password(Some("***"));
    }
    parsed.to_string()
}

/// A unique, not-yet-existing directory under `temp_root` for one fetch.
///
/// `temp_root` is the plugin cache directory the caller already owns (legacy
/// stages inside `cache/`, `pluginLoader.ts:917-921`), so the fetch is on the
/// same filesystem as the final versioned path and the rename cannot hit EXDEV.
fn unique_fetch_dir(temp_root: &Path, kind: &str) -> Result<PathBuf> {
    fs::create_dir_all(temp_root)
        .with_context(|| format!("could not create {}", temp_root.display()))?;
    let path = temp_root.join(format!(
        ".fetch-{kind}-{}-{}",
        std::process::id(),
        now_millis()
    ));
    if path.exists() {
        bail!("fetch scratch directory already exists: {}", path.display());
    }
    Ok(path)
}

/// Materialize a marketplace entry's source: the relative path string resolves
/// in place, and remote kinds (`github`/`url`/`npm`/`pip`/`git-subdir`, plus
/// the `git` spelling legacy's `cachePlugin` does not have) are fetched into a
/// scratch directory under the plugin cache.
///
/// This is the single resolver both install entry points share —
/// [`install_plugin`] and `codeness plugin install`'s
/// `commands.rs::materialize_plugin_source` — so a source kind can never be
/// remote in one and local in the other. Legacy splits the same work between
/// `cachePlugin` (`pluginLoader.ts:918-965`) for remote sources and
/// `validatePathWithinBase` + `copyDir` for local ones
/// (`pluginInstallationHelpers.ts:87-107`, `pluginLoader.ts:414-434`); the
/// containment guarantee is preserved here by delegating local resolution to
/// [`resolve_local_plugin_source`].
///
/// The caller owns `cleanup` and must remove it after copying the tree. On
/// failure the fetched tree is removed here, so a bad remote never leaves
/// scratch behind.
pub fn materialize_plugin_source(
    config_root: &Path,
    manifest: &MarketplaceManifest,
    plugin: &MarketplacePlugin,
) -> Result<FetchedPluginSource> {
    materialize_plugin_source_with_git(config_root, manifest, plugin, None)
}

/// [`materialize_plugin_source`] with the git executable supplied explicitly
/// (see [`fetch_plugin_source`] for why this is a parameter).
pub fn materialize_plugin_source_with_git(
    config_root: &Path,
    manifest: &MarketplaceManifest,
    plugin: &MarketplacePlugin,
    git_override: Option<PathBuf>,
) -> Result<FetchedPluginSource> {
    let kind = plugin
        .source
        .as_object()
        .and_then(|object| object.get("source"))
        .and_then(Value::as_str);
    if !matches!(kind, Some("github" | "url" | "npm" | "pip" | "git-subdir")) {
        // A relative string source resolves in place, with the containment
        // checks `resolve_local_plugin_source` applies. An object that is not
        // one of the fetchable kinds (a `directory`/`file`/`git` object, say)
        // has no schema arm and is refused there.
        return Ok(FetchedPluginSource {
            path: resolve_local_plugin_source(manifest, plugin)?,
            cleanup: None,
            git_commit_sha: None,
        });
    }
    let scratch = plugin_content_root(config_root).join(PLUGIN_CACHE_SUBDIR);
    fetch_plugin_source(&plugin.source, &scratch, git_override)
}

/// `{config_root}/plugins`.
///
/// Deliberately the *unresolved* form, because it is where the two **state
/// files** live (`installed_plugins.json`, `known_marketplaces.json`) and every
/// reader must agree on it. The duplication this used to guard against — a
/// second, older copy of the plugins root inside `commands.rs`
/// (`marketplace_config_path`, commands.rs:2467) — is gone: that function now
/// calls [`known_marketplaces_path`] here, so `codeness plugin install` and
/// activation cannot disagree about where the marketplace list and the
/// installation records are.
///
/// **Content** does *not* use this function: it follows the fully resolved
/// legacy `getPluginsDirectory` (`pluginDirectories.ts:53-63`), which also
/// applies `CLAUDE_CODE_PLUGIN_CACHE_DIR` and the cowork switch, so that the
/// orphan sweep can walk it. See [`plugin_content_root`].
pub fn plugins_directory(config_root: &Path) -> PathBuf {
    config_root.join(PLUGINS_DIR_NAME)
}

pub fn known_marketplaces_path(config_root: &Path) -> PathBuf {
    plugins_directory(config_root).join("known_marketplaces.json")
}

pub fn marketplace_cache_dir(config_root: &Path) -> PathBuf {
    plugins_directory(config_root).join("marketplaces")
}

pub fn read_known_marketplaces(config_root: &Path) -> Result<BTreeMap<String, KnownMarketplace>> {
    let path = known_marketplaces_path(config_root);
    let value = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .with_context(|| format!("invalid marketplace configuration {}", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    let Some(entries) = value.as_object() else {
        return Ok(BTreeMap::new());
    };
    let mut marketplaces = BTreeMap::new();
    for (name, entry) in entries {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let Some(install_location) = entry.get("installLocation").and_then(Value::as_str) else {
            continue;
        };
        marketplaces.insert(
            name.clone(),
            KnownMarketplace {
                name: name.clone(),
                source: entry.get("source").cloned().unwrap_or(Value::Null),
                install_location: PathBuf::from(install_location),
                last_updated: entry
                    .get("lastUpdated")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                auto_update: entry.get("autoUpdate").and_then(Value::as_bool),
            },
        );
    }
    Ok(marketplaces)
}

/// Write `known_marketplaces.json`, preserving the legacy entry shape.
pub fn write_known_marketplaces(
    config_root: &Path,
    marketplaces: &BTreeMap<String, KnownMarketplace>,
) -> Result<()> {
    let path = known_marketplaces_path(config_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let mut object = serde_json::Map::new();
    for (name, marketplace) in marketplaces {
        let mut entry = serde_json::json!({
            "source": marketplace.source,
            "installLocation": marketplace.install_location.to_string_lossy(),
        });
        if let Some(last_updated) = &marketplace.last_updated
            && let Some(entry) = entry.as_object_mut()
        {
            entry.insert("lastUpdated".into(), Value::String(last_updated.clone()));
        }
        if let Some(auto_update) = marketplace.auto_update
            && let Some(entry) = entry.as_object_mut()
        {
            entry.insert("autoUpdate".into(), Value::Bool(auto_update));
        }
        object.insert(name.clone(), entry);
    }
    let text = serde_json::to_string_pretty(&Value::Object(object))?;
    write_atomic(&path, &text)?;
    Ok(())
}

/// Register a marketplace that already lives on disk (a `marketplace.json`
/// file or a directory containing one).
///
/// The **add** boundary is stricter than the cached-read resolver on purpose.
/// `parseMarketplaceInput.ts:126-140` accepts a file input only when the path
/// ends in `.json` (`:127-133`, error `File path must point to a .json file
/// (marketplace.json), but got: …`) and otherwise records `directory`
/// (`:134-135`). That gate lives here rather than inside
/// [`marketplace_manifest_path`] because the two legacy call sites have
/// different strictness: refusing an extensionless *user argument* is correct,
/// while refusing an extensionless *cached file legacy itself wrote* is not.
pub fn add_local_marketplace(
    config_root: &Path,
    path: &Path,
    requested_name: Option<&str>,
) -> Result<KnownMarketplace> {
    if path.is_file() && path.extension().and_then(|value| value.to_str()) != Some("json") {
        bail!(
            "File path must point to a .json file (marketplace.json), but got: {}",
            path.display()
        );
    }
    let manifest = load_marketplace_manifest(path)?;
    if let Some(requested) = requested_name
        && requested != manifest.name
    {
        bail!(
            "marketplace name mismatch: manifest declares '{}', requested '{requested}'",
            manifest.name
        );
    }
    let name = manifest.name.clone();
    // `parseMarketplaceInput.ts:126-135` records the kind of the INPUT path -- a
    // directory is `directory`, a .json file is `file` -- and the install
    // location is that same resolved input path, not the manifest inside it.
    //
    // Legacy resolves with `path.resolve` (`parseMarketplaceInput.ts:104-106`),
    // which only makes the path absolute and normalizes separators/`..`; it does
    // NOT resolve symlinks or Windows short names the way `fs.realpathSync`
    // (and Rust's `canonicalize`) would. The difference is observable because
    // `seedDirFor` compares install locations as plain strings against
    // `getPluginSeedDirs()` (`marketplaceManager.ts:496-503`), so a canonicalized
    // location can stop matching a seed dir that legacy does match. Resolve the
    // Node way and use `exists` as the existence check `fs.stat` provides.
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("could not read the current directory")?
            .join(path)
    };
    let canonical = PathBuf::from(crate::sandbox::host_normalize(
        &resolved.to_string_lossy(),
        cfg!(windows),
    ));
    if !canonical.exists() {
        bail!("marketplace disappeared: {}", path.display());
    }
    let source_kind = if canonical.is_dir() {
        "directory"
    } else {
        "file"
    };
    let mut known = read_known_marketplaces(config_root)?;
    known.insert(
        name.clone(),
        KnownMarketplace {
            name: name.clone(),
            source: serde_json::json!({
                "source": source_kind,
                "path": canonical.to_string_lossy(),
            }),
            install_location: canonical,
            // `addMarketplaceSource` records `lastUpdated: new Date()
            // .toISOString()` on every add (`marketplaceManager.ts:1914-1918`).
            last_updated: Some(now_iso8601()),
            // A user-added local marketplace starts on the default: legacy's
            // `isMarketplaceAutoUpdate` falls back to "official only", so
            // writing nothing is what keeps third-party marketplaces off.
            auto_update: None,
        },
    );
    write_known_marketplaces(config_root, &known)?;
    known
        .remove(&name)
        .context("marketplace entry disappeared after write")
}

/// Remove a marketplace from the configuration and perform legacy's full
/// `removeMarketplaceSource` cleanup (`marketplaceManager.ts:1937-2050`).
///
/// Steps, in legacy's order:
///
/// 1. The entry must exist, else `Marketplace '${name}' not found`
///    (`marketplaceManager.ts:1939-1941`).
/// 2. A seed-registered entry refuses removal with the re-registration
///    guidance (`marketplaceManager.ts:1943-1951`).
/// 3. Remove it from `known_marketplaces.json`.
/// 4. Only the marketplace's own cache goes —
///    `{marketplacesDir}/{name}` and `{marketplacesDir}/{name}.json`
///    (`marketplaceManager.ts:1961-1967`) — never the user's own directory at
///    `installLocation`.
/// 5. The **user-settings** leg of the settings cleanup: the marketplace key
///    leaves `extraKnownMarketplaces` and every `plugin@name` id leaves
///    `enabledPlugins` (`marketplaceManager.ts:1971-2028`). Legacy repeats
///    this for the project and local sources too; those legs need the caller's
///    working directory, which this entry point does not have (see the wiring
///    note on [`remove_marketplace_in`] and
///    [`cleanup_marketplace_project_settings`]).
/// 6. Every plugin installed from the marketplace leaves
///    `installed_plugins.json` ([`remove_all_plugins_for_marketplace`],
///    `installedPluginsManager.ts:746-780`); each orphaned version is stamped
///    `.orphaned_at` (`cacheUtils.ts:56-64`) and each removed id loses its
///    stored options ([`delete_plugin_options`],
///    `pluginOptionsStorage.ts:210-272`) and its `${CLAUDE_PLUGIN_DATA}`
///    directory (`pluginDirectories.ts:168-178`).
///
/// Steps 5-6 are best-effort cleanup: legacy logs a settings-write failure
/// and continues (`marketplaceManager.ts:2018-2028`), and
/// [`delete_plugin_options`] never throws, so a cleanup failure never turns
/// a completed removal into a reported error.
pub fn remove_marketplace(config_root: &Path, name: &str) -> Result<KnownMarketplace> {
    remove_marketplace_in(config_root, name, &PluginDirEnv::from_env())
}

/// [`remove_marketplace`] with the plugin-directory environment supplied, so
/// the seed-registry guard and the data-dir resolution are testable without
/// mutating the process environment (the `uninstall_plugin_scope_in`
/// convention in this module).
///
/// **Wiring note (project/local settings legs).** Legacy cleans
/// `extraKnownMarketplaces`/`enabledPlugins` in the user, project and local
/// settings sources alike (`marketplaceManager.ts:1973-2028`). This function
/// cleans only the user leg, because it receives `config_root` but no working
/// directory, and the project/local legs live at
/// `{cwd}/.claude/settings.json` and `{cwd}/.claude/settings.local.json`.
/// The two legs live in [`cleanup_marketplace_project_settings`], which a
/// caller holding a cwd must call itself — the CLI's
/// `remove_marketplace_text_in` in `commands.rs` (at the time of writing it
/// calls [`remove_marketplace`] around `commands.rs:2153-2169` without the
/// project/local legs) should, after a successful removal, call
/// `cleanup_marketplace_project_settings(&cwd, name)` with the session cwd
/// (`getOriginalCwd()` in legacy, `settings.ts:244-248`). Neither file may
/// fail the removal: both legs are best-effort, so the call site must ignore
/// any error there rather than propagating it.
pub fn remove_marketplace_in(
    config_root: &Path,
    name: &str,
    env: &PluginDirEnv,
) -> Result<KnownMarketplace> {
    let mut known = read_known_marketplaces(config_root)?;
    // `getSeedDir` guard (`marketplaceManager.ts:1943-1951`): a marketplace
    // registered from a read-only seed directory resurrects on next startup,
    // so removing it is a category error, checked before anything is written.
    let entry = known
        .get(name)
        .with_context(|| format!("Marketplace '{name}' not found"))?;
    if let Some(seed_dir) = seed_dir_for(env, &entry.install_location) {
        bail!(
            "Marketplace '{name}' is registered from the read-only seed directory \
             ({}) and will be re-registered on next startup. \
             To stop using its plugins: claude plugin disable <plugin>@{name}",
            seed_dir.display()
        );
    }
    let removed = known
        .remove(name)
        .with_context(|| format!("Marketplace '{name}' not found"))?;
    write_known_marketplaces(config_root, &known)?;
    let cache_dir = marketplace_cache_dir(config_root);
    remove_tree(&cache_dir.join(name))?;
    let json_cache = cache_dir.join(format!("{name}.json"));
    match fs::remove_file(&json_cache) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("could not remove {}", json_cache.display()));
        }
    }
    // The extra cleanup. Nothing below may fail the removal: legacy has
    // already written the config away by this point and treats the rest as
    // best-effort cleanup.
    cleanup_marketplace_user_settings(config_root, name);
    let (orphaned_paths, removed_plugin_ids) =
        remove_all_plugins_for_marketplace(config_root, name).unwrap_or_default();
    for path in &orphaned_paths {
        // Best-effort, matching the uninstall path's note-carrying shape in
        // legacy (`cacheUtils.ts:59-63` swallows the write error into a log).
        let _ = mark_plugin_version_orphaned_now(path);
    }
    let plugins_dir = env.plugins_directory(config_root);
    for plugin_id in &removed_plugin_ids {
        delete_plugin_options(config_root, plugin_id);
        // `deletePluginDataDir` (`pluginDirectories.ts:168-178`): the failure
        // note is returned for display, and removal continues.
        let _ = delete_plugin_data_dir(&plugins_dir, plugin_id);
    }
    Ok(removed)
}

/// `seedDirFor` (`marketplaceManager.ts:496-503`): the seed directory an
/// install location sits in, if any. Legacy compares install locations as
/// strings against `getPluginSeedDirs()` — equality or a `sep`-bounded
/// prefix — without canonicalization, so this does the same on the lossy
/// spelling rather than chasing symlinks it never chased.
fn seed_dir_for(env: &PluginDirEnv, install_location: &Path) -> Option<PathBuf> {
    let location = install_location.to_string_lossy();
    let separator = std::path::MAIN_SEPARATOR.to_string();
    env.seed_dirs().into_iter().find(|seed| {
        let seed = seed.to_string_lossy();
        location == seed || location.starts_with(&format!("{seed}{separator}"))
    })
}

/// Remove every `installed_plugins.json` entry whose id ends in
/// `@{marketplace_name}` (`installedPluginsManager.ts:746-780`).
///
/// Returns the orphaned install paths (unioned across entries, like the
/// legacy `Set`) and the removed ids, both in sorted order. The state file is
/// saved once, and only when something was removed. Unlike
/// [`load_installed_plugins`]'s `parse_plugin_identifier` validation, legacy
/// matches by suffix only, so an id the parser would reject is still removed
/// when it ends in the suffix; the suffix check below does exactly that.
pub fn remove_all_plugins_for_marketplace(
    config_root: &Path,
    marketplace_name: &str,
) -> Result<(Vec<PathBuf>, Vec<String>)> {
    let suffix = format!("@{marketplace_name}");
    let mut installed = load_installed_plugins(config_root)?;
    let mut orphaned: BTreeSet<PathBuf> = BTreeSet::new();
    let mut removed_ids: Vec<String> = Vec::new();
    for id in installed.plugins.keys().cloned().collect::<Vec<_>>() {
        if !id.ends_with(&suffix) {
            continue;
        }
        if let Some(entries) = installed.plugins.remove(&id) {
            for entry in &entries {
                orphaned.insert(entry.install_path.clone());
            }
            removed_ids.push(id);
        }
    }
    if !removed_ids.is_empty() {
        removed_ids.sort();
        save_installed_plugins(config_root, &installed)?;
    }
    Ok((orphaned.into_iter().collect(), removed_ids))
}

/// Delete all stored option values for one plugin (`pluginOptionsStorage.ts:210-272`).
///
/// The non-sensitive half leaves `pluginConfigs[plugin_id]` in the user
/// settings (`{config_root}/settings.json` — the same document
/// [`plugin_user_config`] reads); the sensitive half leaves
/// `pluginSecrets[plugin_id]` and every `pluginSecrets[plugin_id/...]` entry
/// (per-server composite keys from the MCPB user-config split) in the secure
/// storage document. The secure document is the Rust CLI's own
/// [`crate::mcp::MCP_OAUTH_STORE_FILENAME`] file (the MCP OAuth side of that
/// document already has the same `config_root`; legacy keeps both subtrees in
/// one `.credentials.json`, `plainTextStorage.ts:13-17`).
///
/// Best-effort by contract: legacy logs and never throws ("current
/// uninstall succeeded; don't surface a confusing failure"), so a missing or
/// unparseable file means "nothing stored" rather than an error, exactly as
/// `storage.read()` returning `null` does.
pub fn delete_plugin_options(config_root: &Path, plugin_id: &str) {
    delete_settings_plugin_options(config_root, plugin_id);
    delete_secure_plugin_secrets(config_root, plugin_id);
}

/// The settings half of [`delete_plugin_options`]: drop
/// `pluginConfigs[plugin_id]` from `{config_root}/settings.json`.
///
/// Legacy writes this as an `undefined` merge (`pluginOptionsStorage.ts:229-245`);
/// a direct key removal is the same net effect for a document this CLI
/// rewrites whole. A sibling staying behind keeps the parent object, even
/// when it becomes empty, matching the merge's shape.
fn delete_settings_plugin_options(config_root: &Path, plugin_id: &str) {
    let path = config_root.join("settings.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut document) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let Some(object) = document.as_object_mut() else {
        return;
    };
    let Some(configs) = object.get_mut("pluginConfigs") else {
        return;
    };
    let Some(configs) = configs.as_object_mut() else {
        return;
    };
    if configs.remove(plugin_id).is_none() {
        return;
    }
    // Nothing stored means nothing written: a file that never had the id
    // keeps its exact bytes rather than being reformatted by the cleanup.
    let Ok(text) = serde_json::to_string_pretty(&document) else {
        return;
    };
    let _ = write_atomic(&path, &text);
}

/// The secure-storage half of [`delete_plugin_options`]: drop
/// `pluginSecrets[plugin_id]` and `pluginSecrets[plugin_id/...]` from the
/// Rust secure document (`pluginOptionsStorage.ts:247-271`).
///
/// `/` is a safe composite prefix because plugin ids are `name@marketplace`
/// and never contain `/`, so `starts_with(plugin_id + "/")` cannot pick up a
/// different plugin's secrets — the comment legacy puts on its own filter.
fn delete_secure_plugin_secrets(config_root: &Path, plugin_id: &str) {
    let path = crate::mcp::McpOAuthStore::path_in(config_root);
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut document) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let Some(object) = document.as_object_mut() else {
        return;
    };
    let Some(secrets) = object.get_mut("pluginSecrets") else {
        return;
    };
    let Some(secrets) = secrets.as_object_mut() else {
        return;
    };
    let prefix = format!("{plugin_id}/");
    let removed = secrets.remove(plugin_id).is_some();
    let composite: Vec<String> = secrets
        .keys()
        .filter(|key| key.starts_with(&prefix))
        .cloned()
        .collect();
    let composite_count = composite.len();
    for key in composite {
        secrets.remove(&key);
    }
    if !removed && composite_count == 0 {
        return;
    }
    if secrets.is_empty() {
        // Legacy stores `undefined` (the key disappears) when nothing
        // survives (`pluginOptionsStorage.ts:259-264`).
        object.remove("pluginSecrets");
    }
    // The secure document's POSIX `chmod 0600` (`plainTextStorage.ts:44-69`,
    // mirrored by `McpOAuthStore::save`) has no Windows equivalent — the single
    // flag `Permissions` carries there is read-only, not access control — so the
    // unix arm was deleted with the non-Windows targets (round 120).
    let _ = write_atomic(&path, &serde_json::to_string(&document).unwrap_or_default());
}

/// The user-settings leg of `removeMarketplaceSource`'s settings cleanup
/// (`marketplaceManager.ts:1971-2028`): drop `extraKnownMarketplaces[name]`
/// from `{config_root}/settings.json` and every `enabledPlugins` key ending
/// in `@{name}` from `{config_root}/config.json` (where this CLI keeps the
/// map — [`enabled_plugin_ids`]).
///
/// Best-effort for all cases, the same discipline as
/// [`delete_plugin_options`]: a missing or unparseable file is simply not
/// cleaned. The project/local legs are owed at the call site; see
/// [`remove_marketplace_in`].
fn cleanup_marketplace_user_settings(config_root: &Path, name: &str) {
    remove_key_from_settings_object(
        &config_root.join("settings.json"),
        "extraKnownMarketplaces",
        name,
        None,
    );
    let suffix = format!("@{name}");
    remove_key_from_settings_object(
        &config_root.join("config.json"),
        "enabledPlugins",
        "",
        Some(&suffix),
    );
}

/// The project/local legs of `removeMarketplaceSource`'s settings cleanup
/// (`marketplaceManager.ts:1971-2028`): the same two removals the user leg
/// does, applied to `{cwd}/.claude/settings.json` (project) and
/// `{cwd}/.claude/settings.local.json` (local), in that order — the file
/// pair `getSettingsForSource('projectSettings' | 'localSettings')` reads
/// (`settings.ts:283-307`). Legacy iterates all three sources and only
/// writes a file whose `extraKnownMarketplaces`/`enabledPlugins` actually
/// changed (`marketplaceManager.ts:1983-2028`), logging a settings-write
/// failure and continuing; this function keeps that discipline by never
/// failing at all.
///
/// Best-effort for all cases, the same as [`remove_marketplace_in`]'s other
/// legs: a missing, unparseable, or unwritable file is not cleaned and is
/// not an error. Both stems live in the same document in these two files
/// (unlike the user leg, where this CLI keeps `enabledPlugins` in
/// `config.json`); sibling keys and the file's other content survive
/// verbatim.
///
/// Public because the caller that owns the working directory is the only
/// one that can supply it: `commands.rs`'s `remove_marketplace_text_in`
/// resolves the cwd (`getOriginalCwd()` in legacy) and must call this
/// after [`remove_marketplace`] succeeds, ignoring any error there. The
/// project root must be a plain directory path — never a file — for either
/// leg to find a document.
pub fn cleanup_marketplace_project_settings(project_root: &Path, name: &str) {
    let settings_dir = project_root.join(".claude");
    for file_name in ["settings.json", "settings.local.json"] {
        let path = settings_dir.join(file_name);
        remove_key_from_settings_object(&path, "extraKnownMarketplaces", name, None);
        let suffix = format!("@{name}");
        remove_key_from_settings_object(&path, "enabledPlugins", "", Some(&suffix));
    }
}

/// Remove one key set from a JSON document at `path`: either one key
/// (`remove` set) or every key with a suffix (`suffix` set). The parent
/// object is kept even when emptied, matching legacy's `undefined` merge.
/// A missing or unparseable file, or a document without the stem, is left
/// byte-for-byte untouched.
fn remove_key_from_settings_object(path: &Path, stem: &str, key: &str, suffix: Option<&str>) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(mut document) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let Some(object) = document.as_object_mut() else {
        return;
    };
    let Some(parent) = object.get_mut(stem) else {
        return;
    };
    let Some(parent) = parent.as_object_mut() else {
        return;
    };
    let before = parent.len();
    if let Some(suffix) = suffix {
        parent.retain(|candidate, _| !candidate.ends_with(suffix));
    } else {
        parent.remove(key);
    }
    if parent.len() == before {
        return;
    }
    let Ok(text) = serde_json::to_string_pretty(&document) else {
        return;
    };
    let _ = write_atomic(path, &text);
}

// ---------------------------------------------------------------------------
// available plugins
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AvailablePlugin {
    pub id: String,
    pub name: String,
    pub marketplace: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub installed: bool,
    pub enabled: bool,
    pub manifest_path: PathBuf,
}

/// List every plugin declared by every known marketplace, annotated with
/// install and enable state.
pub fn available_plugins(config_root: &Path) -> Result<Vec<AvailablePlugin>> {
    let installed = load_installed_plugins(config_root)?;
    let enabled = enabled_plugin_ids(config_root)?;
    let mut available = Vec::new();
    for (name, marketplace) in read_known_marketplaces(config_root)? {
        let manifest = match load_marketplace_manifest(&marketplace.install_location) {
            Ok(manifest) => manifest,
            Err(_) => continue,
        };
        for plugin in &manifest.plugins {
            let id = format!("{}@{name}", plugin.name);
            available.push(AvailablePlugin {
                id: id.clone(),
                name: plugin.name.clone(),
                marketplace: name.clone(),
                version: plugin.version.clone(),
                description: plugin.description.clone(),
                category: plugin.category.clone(),
                tags: plugin.tags.clone(),
                installed: installed.is_installed(&id),
                enabled: enabled.contains(&id),
                manifest_path: manifest.manifest_path.clone(),
            });
        }
    }
    available.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(available)
}

// ---------------------------------------------------------------------------
// installation state (`installed_plugins.json`, schema V2)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginScope {
    Managed,
    User,
    Project,
    Local,
}

impl PluginScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "managed" => Ok(Self::Managed),
            "user" => Ok(Self::User),
            "project" => Ok(Self::Project),
            "local" => Ok(Self::Local),
            other => bail!("unsupported plugin scope: {other}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginInstallationEntry {
    pub scope: PluginScope,
    #[serde(rename = "projectPath", skip_serializing_if = "Option::is_none")]
    pub project_path: Option<PathBuf>,
    #[serde(rename = "installPath")]
    pub install_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(rename = "installedAt", skip_serializing_if = "Option::is_none")]
    pub installed_at: Option<String>,
    #[serde(rename = "lastUpdated", skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<String>,
    #[serde(rename = "gitCommitSha", skip_serializing_if = "Option::is_none")]
    pub git_commit_sha: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstalledPlugins {
    /// Plugin id (`name@marketplace`) to its per-scope installations.
    pub plugins: BTreeMap<String, Vec<PluginInstallationEntry>>,
}

impl InstalledPlugins {
    pub fn is_installed(&self, id: &str) -> bool {
        self.plugins
            .get(id)
            .is_some_and(|entries| !entries.is_empty())
    }

    /// The installation matching a scope, if any.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn installation(&self, id: &str, scope: PluginScope) -> Option<&PluginInstallationEntry> {
        self.plugins
            .get(id)?
            .iter()
            .find(|entry| entry.scope == scope)
    }

    /// The installation matching both scope and project path, which is the
    /// identity legacy uses (`inst.scope === scope && inst.projectPath ===
    /// projectPath`, `pluginOperations.ts:459-462`, `:871-874`). User-scope
    /// entries carry no project path, so a caller passing `None` matches them.
    pub fn installation_at(
        &self,
        id: &str,
        scope: PluginScope,
        project_path: Option<&Path>,
    ) -> Option<&PluginInstallationEntry> {
        self.plugins
            .get(id)?
            .iter()
            .find(|entry| entry.scope == scope && entry.project_path.as_deref() == project_path)
    }

    /// The scope legacy reports for an id when the caller did not name one:
    /// `getPluginInstallationFromV2` (`pluginOperations.ts:258-298`) checks
    /// `local` then `project` **at the current working directory**, then
    /// `user`, and only then the first recorded entry.
    ///
    /// The pre-fix shape (`entries.first()`) answers `user` for a
    /// `[user, project]` list, so `plugin uninstall … --scope local` named the
    /// wrong scope and never reached the project-scope branch that points at
    /// `.doge/settings.json` (`pluginOperations.ts:483-497`).
    pub fn reported_scope(&self, id: &str, cwd: &Path) -> Option<PluginScope> {
        let entries = self.plugins.get(id)?;
        let at_cwd = |scope: PluginScope| {
            entries
                .iter()
                .find(|entry| entry.scope == scope && entry.project_path.as_deref() == Some(cwd))
        };
        at_cwd(PluginScope::Local)
            .or_else(|| at_cwd(PluginScope::Project))
            .or_else(|| {
                entries
                    .iter()
                    .find(|entry| entry.scope == PluginScope::User)
            })
            .or_else(|| entries.first())
            .map(|entry| entry.scope)
    }

    /// Add or replace the installation for a plugin id at one scope.
    pub fn add(&mut self, id: &str, entry: PluginInstallationEntry) {
        let entries = self.plugins.entry(id.to_owned()).or_default();
        match entries
            .iter_mut()
            .find(|existing| existing.scope == entry.scope)
        {
            Some(existing) => *existing = entry,
            None => entries.push(entry),
        }
    }

    /// Add or replace one installation keyed by scope **and** project path.
    ///
    /// [`Self::add`] keys on scope only, which is the shape the old user-only
    /// CLI needed. Legacy keeps a list per plugin and matches the pair, so the
    /// same id can legitimately be installed at `project` scope in two
    /// different working directories (`installedPluginsManager.ts:537-573`).
    pub fn add_at(&mut self, id: &str, entry: PluginInstallationEntry) {
        let entries = self.plugins.entry(id.to_owned()).or_default();
        match entries.iter_mut().find(|existing| {
            existing.scope == entry.scope
                && existing.project_path.as_deref() == entry.project_path.as_deref()
        }) {
            Some(existing) => *existing = entry,
            None => entries.push(entry),
        }
    }

    /// Remove the installation matching a scope and project path, returning it.
    pub fn remove_at(
        &mut self,
        id: &str,
        scope: PluginScope,
        project_path: Option<&Path>,
    ) -> Option<PluginInstallationEntry> {
        let entries = self.plugins.get_mut(id)?;
        let index = entries.iter().position(|entry| {
            entry.scope == scope && entry.project_path.as_deref() == project_path
        })?;
        let removed = entries.remove(index);
        if entries.is_empty() {
            self.plugins.remove(id);
        }
        Some(removed)
    }

    /// Remove every installation of a plugin id, returning how many were
    /// removed.
    pub fn remove(&mut self, id: &str) -> usize {
        self.plugins.remove(id).map_or(0, |entries| entries.len())
    }

    pub fn installed_ids(&self) -> Vec<String> {
        self.plugins.keys().cloned().collect()
    }
}

pub fn installed_plugins_path(config_root: &Path) -> PathBuf {
    plugins_directory(config_root).join("installed_plugins.json")
}

/// Every plugin id the state file records.
pub fn installed_plugin_ids(config_root: &Path) -> Vec<String> {
    load_installed_plugins(config_root)
        .map(|installed| installed.installed_ids())
        .unwrap_or_default()
}

/// The path `installed_plugins.json` records for an id, whether or not it is on
/// disk. Legacy distinguishes the two cases (`plugin-cache-miss` is reported
/// with the recorded path, `pluginLoader.ts:2130-2138`), so callers that must
/// check containment before touching the filesystem need the raw value.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn recorded_content_path(config_root: &Path, plugin_id: &str) -> Option<PathBuf> {
    resolve_installed_content_path(&load_installed_plugins(config_root).ok()?, plugin_id)
}

/// The plugins directory plugin **content** lives under, resolved through the
/// legacy `getPluginsDirectory` precedence (`pluginDirectories.ts:53-63`).
///
/// Content deliberately follows the *resolved* root — the same root the orphan
/// sweep walks (`cleanup_orphaned_plugin_versions` calls
/// `env.try_plugins_directory`) and the same root `active_plugin_dirs` already
/// used for its install lookups — because a version cache the sweep cannot see
/// is a cache that is never reaped. The two **state files**
/// (`installed_plugins.json`, `known_marketplaces.json`) stay under the
/// unresolved [`plugins_directory`]; moving them is a separate decision (see
/// the note on [`plugins_directory`]) and is *not* a content-layout question.
pub fn plugin_content_root(config_root: &Path) -> PathBuf {
    plugins_directory_from_env(config_root)
}

/// `getVersionedCachePath` (`pluginLoader.ts:172-177`) on the live environment.
/// This is **the** location of a plugin's downloaded content:
/// `{pluginsDir}/cache/{sanitizedMarketplace}/{sanitizedPlugin}/{sanitizedVersion}`.
pub fn plugin_content_dir(config_root: &Path, plugin_id: &str, version: &str) -> PathBuf {
    get_versioned_cache_path(&plugin_content_root(config_root), plugin_id, version)
}

/// The parent of the version component — `{pluginsDir}/cache/{m}/{p}` — which
/// is how [`get_versioned_cache_path`] itself is spelled by
/// `probeSeedCacheAnyVersion` (`pluginLoader.ts:226`, `dirname(...)`).
pub fn plugin_content_family_dir(config_root: &Path, plugin_id: &str) -> PathBuf {
    get_versioned_cache_path(&plugin_content_root(config_root), plugin_id, "_")
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| plugin_content_root(config_root))
}

/// Directory a plugin id installs into: the version-scoped cache
/// (`getVersionedCachePath`, `pluginLoader.ts:139-166`).
///
/// The validating face of [`plugin_content_dir`]: the install surface rejects a
/// malformed id instead of letting it land in the `unknown` bucket, which is
/// where the lenient sanitizer inside [`get_versioned_cache_path_in`] would put
/// it. Called by [`move_staged_plugin_to_versioned_cache`], the single mutator
/// of version-cache content.
///
/// The version is a parameter because it is only known after the tree has been
/// read — legacy runs `calculatePluginVersion` *after* `cachePlugin` and then
/// renames into this path ([`stage_plugin_content_dir`] +
/// [`move_staged_plugin_to_versioned_cache`]).
pub fn plugin_install_dir(config_root: &Path, plugin_id: &str, version: &str) -> Result<PathBuf> {
    parse_plugin_identifier(plugin_id)?;
    Ok(plugin_content_dir(config_root, plugin_id, version))
}

/// Pre-refactor Rust content root (`{pluginsDir}/installed/{name}@{marketplace}`,
/// one flat directory per id, no version dimension).
///
/// Only two things read it now: [`migrate_legacy_install_layout`], which moves
/// its contents into the version cache, and [`plugin_candidates`], which still
/// lists such a tree so `plugin list` cannot go blank on a tree that failed to
/// migrate. **Nothing writes here any more** — an install that wrote to the
/// flat root would put content outside the orphan sweep's walk and inside no
/// versioned path.
pub fn legacy_install_root(config_root: &Path) -> PathBuf {
    plugin_content_root(config_root).join(LEGACY_INSTALL_SUBDIR)
}

/// Directory name of the pre-refactor flat content root.
pub const LEGACY_INSTALL_SUBDIR: &str = "installed";

/// `version = 'unknown'` (`installedPluginsManager.ts:1190`,
/// `registerPluginInstallation`'s `info.version || 'unknown'`, and
/// `calculatePluginVersion`'s last resort at `pluginVersioning.ts:105`): the
/// version segment used when nothing on disk or in the marketplace entry names
/// one.
pub const UNKNOWN_PLUGIN_VERSION: &str = "unknown";

/// Create an empty staging directory for a plugin tree that is being
/// materialized, under the cache root.
///
/// Legacy stages the same way: `cachePlugin` writes to a temporary directory
/// **inside `cache/`** (`pluginLoader.ts:917-922`, name from
/// `generateTemporaryCacheNameForPlugin` at `:905`) and
/// `cacheAndRegisterPlugin` only then renames it into
/// `cache/{m}/{p}/{v}` (`pluginInstallationHelpers.ts:142-202`), because the
/// version — and therefore the destination name — is not known until the
/// manifest has been read.
///
/// The name starts with a dot so it can never collide with a real versioned
/// path: the marketplace and plugin cache components are sanitized with
/// `[^a-zA-Z0-9\-_]` → `-` (`pluginLoader.ts:145-152`), so no id can produce a
/// component beginning with `.`.
///
/// Known and shared with legacy: a *concurrent* orphan sweep walks
/// `cache/*` as marketplaces and calls `removeIfEmpty` on each, and
/// `read_subdirs` counts directories only, so a staging tree that has files but
/// no subdirectories yet is exactly what that pass deletes
/// (`cacheUtils.ts:108-111,179-196`). Legacy's `temp_*` staging directories
/// have the same exposure; the sweep is a detached startup task and an install
/// is a separate invocation, so the window is a race in both implementations
/// rather than a difference between them.
pub fn stage_plugin_content_dir(config_root: &Path, suffix: &str) -> Result<PathBuf> {
    let cache = plugin_content_root(config_root).join(PLUGIN_CACHE_SUBDIR);
    fs::create_dir_all(&cache).with_context(|| format!("could not create {}", cache.display()))?;
    let sanitized = sanitize_cache_component(suffix, false);
    tempfile::Builder::new()
        .prefix(&format!(".stage-{sanitized}-"))
        .tempdir_in(&cache)
        .map(tempfile::TempDir::keep)
        .with_context(|| {
            format!(
                "could not create a staging directory under {}",
                cache.display()
            )
        })
}

/// Rename a fully materialized tree from `staged` into its versioned cache path,
/// replacing whatever is already at that version.
///
/// Mirrors `pluginInstallationHelpers.ts:165-202`: `mkdir` the parent,
/// `rm -rf` the destination, then `rename`. Because two installations (or two
/// scopes) may legitimately point at the same version directory, an existing
/// destination is replaced wholesale rather than merged.
///
/// The id is validated here rather than trusted from the caller. Legacy guards
/// the same step with `validatePathWithinBase`
/// (`pluginInstallationHelpers.ts:87-107`) instead of relying on every caller to
/// have parsed the id, and for good reason: an unvalidated id does not fail, it
/// silently lands in the `unknown` marketplace bucket
/// (`get_versioned_cache_path_in`'s `marketplace || 'unknown'`), which is a
/// plugin that installs, loads, and then cannot be found by id again.
///
/// Returns the final path. `staged` must not be inside the destination — the
/// staging names produced by [`stage_plugin_content_dir`] cannot be, since a
/// sanitized cache component never starts with `.`.
pub fn move_staged_plugin_to_versioned_cache(
    config_root: &Path,
    plugin_id: &str,
    version: &str,
    staged: &Path,
) -> Result<PathBuf> {
    let published = publish_staged_plugin_cache(config_root, plugin_id, version, staged)?;
    let destination = published.destination.clone();
    // Cleanup of the superseded tree is best-effort and never changes the
    // result of a publish that already succeeded.
    let _ = published.commit();
    Ok(destination)
}

/// A staged tree published into the version cache, with the previous tree kept
/// beside it until the caller has durably recorded the new installation.
pub(crate) struct PublishedPluginCache {
    pub destination: PathBuf,
    previous: Option<PathBuf>,
}

impl PublishedPluginCache {
    /// Remove the superseded tree after the installation record has been saved.
    pub(crate) fn commit(mut self) -> Result<()> {
        if let Some(previous) = self.previous.take() {
            remove_tree(&previous)?;
        }
        Ok(())
    }

    /// Undo publication while retaining the previous tree. Used when recording
    /// the installation fails after the content has already been swapped in.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub(crate) fn rollback(mut self) -> Result<()> {
        remove_tree(&self.destination)?;
        if let Some(previous) = self.previous.take() {
            fs::rename(&previous, &self.destination).with_context(|| {
                format!(
                    "could not restore previous plugin version {}",
                    previous.display()
                )
            })?;
        }
        Ok(())
    }
}

/// Publish a staged tree without deleting the tree it replaces. The caller
/// commits (deletes the backup) only after the state file is written, so a
/// failed install or state write cannot erase the previously working version.
pub(crate) fn publish_staged_plugin_cache(
    config_root: &Path,
    plugin_id: &str,
    version: &str,
    staged: &Path,
) -> Result<PublishedPluginCache> {
    let destination = plugin_install_dir(config_root, plugin_id, version)?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let previous = match fs::symlink_metadata(&destination) {
        Ok(_) => {
            let backup = destination.with_file_name(format!(
                ".replaced-{}-{}-{}",
                std::process::id(),
                now_millis(),
                destination
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("version")
            ));
            fs::rename(&destination, &backup).with_context(|| {
                format!(
                    "could not move existing cached version {} out of the way",
                    destination.display()
                )
            })?;
            Some(backup)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| {
                format!("could not inspect cached version {}", destination.display())
            });
        }
    };

    let published = match fs::rename(staged, &destination) {
        Ok(()) => Ok(()),
        Err(_) => {
            // A cross-device rename (a seed/override dir on another volume)
            // falls back to a copy, then drops the staging tree. Clean up a
            // partial copy before restoring the previous tree.
            copy_plugin_tree(staged, &destination).and_then(|()| remove_tree(staged))
        }
    };
    match published {
        Ok(()) => Ok(PublishedPluginCache {
            destination,
            previous,
        }),
        Err(error) => {
            let _ = remove_tree(&destination);
            if let Some(previous) = &previous {
                let _ = fs::rename(previous, &destination);
            }
            Err(error).with_context(|| {
                format!(
                    "could not publish {} to {}",
                    staged.display(),
                    destination.display()
                )
            })
        }
    }
}

/// Record (or replace) one installation in `installed_plugins.json`.
///
/// `installed_plugins.json` is legacy's **state file**, not a content directory
/// (`installedPluginsManager.ts`, `cacheUtils.ts:133-147` reads its
/// `installPath` values to decide what the sweep must not delete), so every
/// writer of version-cache content has to go through here or the sweep will
/// reap a live plugin.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn record_installation(
    config_root: &Path,
    plugin_id: &str,
    entry: PluginInstallationEntry,
) -> Result<()> {
    parse_plugin_identifier(plugin_id)?;
    let mut installed = load_installed_plugins(config_root)?;
    installed.add(plugin_id, entry);
    save_installed_plugins(config_root, &installed)
}

/// Record the user-scope installation of content that is already on disk.
///
/// The one thing every writer of version-cache content must do next, because
/// `installed_plugins.json` is what keeps the orphan sweep off a live plugin
/// (`cacheUtils.ts:133-147`) and what the loader reads back
/// (`pluginLoader.ts:2051-2059`). Timestamps are the legacy ISO-8601 strings
/// (`getCurrentTimestamp`, `pluginInstallationHelpers.ts:73-75`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn record_user_installation(
    config_root: &Path,
    plugin_id: &str,
    install_path: &Path,
    version: &str,
) -> Result<()> {
    record_user_installation_with_sha(config_root, plugin_id, install_path, version, None)
}

/// [`record_user_installation`] plus the `gitCommitSha` field.
///
/// Legacy records the SHA of a fetched git source
/// (`cacheAndRegisterPlugin` → `installedPluginsManager.ts`'s
/// `registerPluginInstallation`, fed by `getGitCommitSha`/the cached
/// `gitCommitSha`). The fetcher captures it before the scratch clone is
/// removed, so the install path can record it here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn record_user_installation_with_sha(
    config_root: &Path,
    plugin_id: &str,
    install_path: &Path,
    version: &str,
    git_commit_sha: Option<&str>,
) -> Result<()> {
    record_scoped_installation_with_sha(
        config_root,
        plugin_id,
        PluginScope::User,
        None,
        install_path,
        version,
        git_commit_sha,
    )
}

/// Record one installation at an explicit scope (and project path, for
/// `project`/`local`), replacing the entry with the same pair.
///
/// This is `registerPluginInstallation`'s scope+projectPath identity
/// (`installedPluginsManager.ts:400-430`): the user-scope writer above is the
/// `projectPath === undefined` case of this function.
pub fn record_scoped_installation_with_sha(
    config_root: &Path,
    plugin_id: &str,
    scope: PluginScope,
    project_path: Option<&Path>,
    install_path: &Path,
    version: &str,
    git_commit_sha: Option<&str>,
) -> Result<()> {
    parse_plugin_identifier(plugin_id)?;
    let stamp = now_iso8601();
    let mut installed = load_installed_plugins(config_root)?;
    installed.add_at(
        plugin_id,
        PluginInstallationEntry {
            scope,
            project_path: project_path.map(Path::to_path_buf),
            install_path: install_path.to_path_buf(),
            version: Some(version.to_owned()),
            installed_at: Some(stamp.clone()),
            last_updated: Some(stamp),
            git_commit_sha: git_commit_sha.map(str::to_owned),
        },
    );
    save_installed_plugins(config_root, &installed)
}

/// Repoint one installation at a new version, leaving every other scope's
/// record untouched.
///
/// `updateInstallationPathOnDisk` (`installedPluginsManager.ts:537-573`)
/// updates `installPath`, `version` and `lastUpdated`, and only touches
/// `gitCommitSha` when the caller supplied one. Returns `false` when no record
/// matches the scope/project pair, which legacy logs and ignores rather than
/// failing the update.
pub fn update_installation_path(
    config_root: &Path,
    plugin_id: &str,
    scope: PluginScope,
    project_path: Option<&Path>,
    new_path: &Path,
    new_version: &str,
    git_commit_sha: Option<&str>,
) -> Result<bool> {
    parse_plugin_identifier(plugin_id)?;
    let mut installed = load_installed_plugins(config_root)?;
    let Some(entry) = installed.plugins.get_mut(plugin_id).and_then(|entries| {
        entries
            .iter_mut()
            .find(|entry| entry.scope == scope && entry.project_path.as_deref() == project_path)
    }) else {
        return Ok(false);
    };
    entry.install_path = new_path.to_path_buf();
    entry.version = Some(new_version.to_owned());
    entry.last_updated = Some(now_iso8601());
    if let Some(sha) = git_commit_sha {
        entry.git_commit_sha = Some(sha.to_owned());
    }
    save_installed_plugins(config_root, &installed)?;
    Ok(true)
}

/// Drop every installation record for a plugin id, persisting the state file.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn forget_installation(config_root: &Path, plugin_id: &str) -> Result<usize> {
    parse_plugin_identifier(plugin_id)?;
    let mut installed = load_installed_plugins(config_root)?;
    let removed = installed.remove(plugin_id);
    if removed == 0 {
        return Ok(0);
    }
    save_installed_plugins(config_root, &installed)?;
    Ok(removed)
}

/// Where an installed plugin's content actually lives, per the state file.
///
/// Legacy's cache-only loader reads exactly this field and emits
/// `plugin-cache-miss` when it is absent or gone
/// (`pluginLoader.ts:2098-2140`); it never guesses a directory from the id.
pub fn resolve_installed_content_path(
    installed: &InstalledPlugins,
    plugin_id: &str,
) -> Option<PathBuf> {
    installed
        .plugins
        .get(plugin_id)
        .and_then(|entries| entries.first())
        .map(|entry| entry.install_path.clone())
}

/// The one directory a plugin id's content can be found in, for callers that
/// have only the id (`plugin enable`, `plugin uninstall`, `plugin list
/// --available`).
///
/// **The installation record is the only authority**, and a record whose
/// directory is gone is treated as not installed. Both halves are legacy's:
/// `uninstallPlugin` answers "not installed in {scope}" from
/// `installed_plugins.json` alone (`pluginOperations.ts:480-501`) and
/// `loadPluginFromMarketplaceEntryCacheOnly` reports `plugin-cache-miss` for a
/// recorded path that no longer exists (`pluginLoader.ts:2130-2138`). Nothing
/// probes the cache tree for "a directory that looks installed":
/// `resolvePluginPath`'s versionless fallback (`pluginLoader.ts:266-287`) goes
/// to the *legacy non-versioned* `cache/{plugin}` path, and the any-version
/// probe (`probeSeedCacheAnyVersion`, `:220-238`) is a **seed**-directory
/// mechanism for BYOC boots where the version is only knowable after cloning —
/// neither one licenses guessing an installed plugin from the primary cache.
/// Content with no record is therefore invisible here and is reaped by the
/// orphan sweep, which is exactly legacy's outcome.
pub fn installed_content_dir(config_root: &Path, plugin_id: &str) -> Option<PathBuf> {
    if parse_plugin_identifier(plugin_id).is_err() {
        return None;
    }
    migrate_legacy_install_layout(config_root);
    let installed = load_installed_plugins(config_root).ok()?;
    resolve_installed_content_path(&installed, plugin_id).filter(|path| path.is_dir())
}

/// What [`migrate_legacy_install_layout`] moved, so a caller can report it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayoutMigration {
    /// `(plugin id, new content path)` for every installation re-pointed.
    pub relocated: Vec<(String, PathBuf)>,
    /// Flat directories with no installation record at all. Legacy's
    /// [`cleanupLegacyCache`] precedent deletes these; this CLI parks them in
    /// the versioned cache as `unknown` so the 7-day sweep reaps them instead
    /// (see [`migrate_legacy_install_layout`]).
    pub unreferenced: Vec<(String, PathBuf)>,
    /// Lines legacy would have logged for a move that failed.
    pub notes: Vec<String>,
}

/// Move the pre-refactor flat content tree
/// (`{pluginsDir}/installed/{name}@{marketplace}`) into the legacy versioned
/// cache (`{pluginsDir}/cache/{m}/{p}/{v}`) and rewrite `installPath`
/// accordingly.
///
/// **Policy: relocate the content, never delete it, and never re-download it.**
/// The reason is legacy's own two precedents, applied to the one case where
/// they differ:
///
/// * After a *version upgrade* legacy keeps the superseded version directory,
///   stamps it `.orphaned_at` (`marketplaceManager.ts:2040-2041`,
///   `installedPluginsManager.ts:760-770`) and lets the 7-day sweep reap it
///   (`cacheUtils.ts:74-116`). Nothing is ever deleted out from under the user.
/// * The one time legacy actually changed layouts — V1 `installed_plugins.json`
///   to V2 — it recomputed each `installPath` with `getVersionedCachePath`
///   *instead of* honoring the old one, and then deleted legacy cache
///   directories that no installation referenced (`migrateV1ToV2` and
///   `cleanupLegacyCache`, `installedPluginsManager.ts:192-305`). It could
///   afford to destroy them because its content is always re-fetchable from a
///   marketplace.
///
/// This CLI's flat tree is a copy of a *local* marketplace directory that may
/// have moved or gone away, so "invalidate and reinstall" can fail in a way
/// legacy's cannot, and silently breaking a working plugin on upgrade is worse
/// than parking a stale copy. Hence: a directory that some record still
/// references is **moved** to the version its record names (or `unknown` when
/// the record has none — the same value `registerPluginInstallation` falls back
/// to, `pluginInstallationHelpers.ts:248`); a directory no record references is
/// moved too, into `unknown`, where the orphan sweep sees it and reaps it after
/// 7 days. Both cases preserve data and both converge on exactly the disk state
/// legacy reaches.
///
/// Idempotent and cheap when there is nothing to do: the flat root's absence is
/// the common case and returns early. It runs on every plugin-layout touch
/// point (activation and the marketplace commands) so a half-migrated tree is
/// not reachable from a CLI entry point.
pub fn migrate_legacy_install_layout(config_root: &Path) -> LayoutMigration {
    let mut migration = LayoutMigration::default();
    let flat_root = legacy_install_root(config_root);
    if !flat_root.is_dir() {
        return migration;
    }
    let mut installed = match load_installed_plugins(config_root) {
        Ok(installed) => installed,
        Err(error) => {
            // Without the state file there is no version to migrate *to*, and
            // guessing one would rewrite a user's paths from nothing. Legacy
            // bails on the same read (`cacheUtils.ts:133-147`).
            migration
                .notes
                .push(format!("Failed to load installed plugins: {error}"));
            return migration;
        }
    };
    let mut changed = false;

    // 1. Every recorded installation whose installPath is inside the flat root.
    for (id, entries) in &mut installed.plugins {
        for entry in entries {
            if !entry.install_path.starts_with(&flat_root) {
                continue;
            }
            let version = entry
                .version
                .clone()
                .unwrap_or_else(|| UNKNOWN_PLUGIN_VERSION.to_owned());
            match relocate_flat_install(&entry.install_path, config_root, id, &version) {
                Ok(destination) => {
                    if destination != entry.install_path {
                        entry.install_path = destination.clone();
                        changed = true;
                        migration.relocated.push((id.clone(), destination));
                    }
                }
                Err(note) => migration.notes.push(note),
            }
        }
    }

    // 2. Flat directories on disk that no record mentions.
    let referenced: BTreeSet<PathBuf> = installed
        .plugins
        .values()
        .flatten()
        .map(|entry| entry.install_path.clone())
        .collect();
    if let Ok(entries) = fs::read_dir(&flat_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || referenced.contains(&path) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            // The flat root was only ever written as `{name}@{marketplace}`, so
            // a directory whose name is not a valid id is not ours to interpret
            // — leave it exactly where it is.
            if parse_plugin_identifier(&name).is_err() {
                migration
                    .notes
                    .push(format!("Left unrecognized directory {}", path.display()));
                continue;
            }
            match relocate_flat_install(&path, config_root, &name, UNKNOWN_PLUGIN_VERSION) {
                Ok(destination) => {
                    // The state file is untouched here — this directory had no
                    // record — so `changed` stays false and the parked content
                    // is left for the sweep to stamp and reap.
                    migration.unreferenced.push((name, destination));
                }
                Err(note) => migration.notes.push(note),
            }
        }
    }

    // The orphan mark goes *after* the state rewrite, because a relocated path
    // that is still installed must not keep a marker (Pass 1 of the sweep
    // removes it anyway, `cacheUtils.ts:89-93`, but stamping a live plugin even
    // transiently is wrong).
    if changed {
        if let Err(error) = save_installed_plugins(config_root, &installed) {
            migration
                .notes
                .push(format!("Failed to rewrite installed plugins: {error}"));
        }
    }
    // An empty flat root goes, so the next call takes the early return.
    if flat_root.is_dir() && fs::read_dir(&flat_root).is_ok_and(|mut d| d.next().is_none()) {
        let _ = fs::remove_dir(&flat_root);
    }
    migration
}

/// Move one flat directory into `cache/{m}/{p}/{version}`.
///
/// A versioned destination that already exists wins over the flat copy (the
/// plugin was reinstalled after the layout switched, so the cache holds the
/// newer tree); the flat leftover is then deleted, which is the state legacy
/// reaches after the sweep reaps an orphan. Returns the final path, or a note
/// describing the failure — never an error, so a bad entry cannot abort the
/// whole migration or take down activation.
fn relocate_flat_install(
    source: &Path,
    config_root: &Path,
    plugin_id: &str,
    version: &str,
) -> std::result::Result<PathBuf, String> {
    let destination = plugin_content_dir(config_root, plugin_id, version);
    if destination == source {
        return Ok(destination);
    }
    if destination.exists() {
        return match remove_tree(source) {
            Ok(()) => Ok(destination),
            Err(error) => Err(format!(
                "Failed to discard superseded install {}: {error}",
                source.display()
            )),
        };
    }
    if let Some(parent) = destination.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            return Err(format!("Failed to create {}: {error}", parent.display()));
        }
    }
    match fs::rename(source, &destination) {
        Ok(()) => Ok(destination),
        Err(_) => match copy_plugin_tree(source, &destination) {
            Ok(()) => match remove_tree(source) {
                Ok(()) => Ok(destination),
                Err(error) => Err(format!(
                    "Copied {} to {} but could not remove the original: {error}",
                    source.display(),
                    destination.display()
                )),
            },
            Err(error) => Err(format!(
                "Failed to migrate {} to {}: {error}",
                source.display(),
                destination.display()
            )),
        },
    }
}

pub fn load_installed_plugins(config_root: &Path) -> Result<InstalledPlugins> {
    let path = installed_plugins_path(config_root);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(InstalledPlugins::default());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    let value: Value = serde_json::from_str(&text)
        .with_context(|| format!("invalid installed plugin state {}", path.display()))?;
    if let Some(version) = value.get("version").and_then(Value::as_u64)
        && version != INSTALLED_PLUGINS_SCHEMA_VERSION as u64
    {
        bail!(
            "unsupported installed_plugins.json version {version}; expected {INSTALLED_PLUGINS_SCHEMA_VERSION}"
        );
    }
    let mut installed = InstalledPlugins::default();
    let Some(plugins) = value.get("plugins").and_then(Value::as_object) else {
        return Ok(installed);
    };
    for (id, entries) in plugins {
        parse_plugin_identifier(id)?;
        let Some(entries) = entries.as_array() else {
            bail!("installed plugin '{id}' must map to an array of installations");
        };
        let mut parsed = Vec::with_capacity(entries.len());
        for entry in entries {
            let entry = entry
                .as_object()
                .with_context(|| format!("installed plugin '{id}' entry must be an object"))?;
            let scope = entry
                .get("scope")
                .and_then(Value::as_str)
                .with_context(|| format!("installed plugin '{id}' entry requires a scope"))?;
            let install_path = entry
                .get("installPath")
                .and_then(Value::as_str)
                .with_context(|| format!("installed plugin '{id}' entry requires installPath"))?;
            parsed.push(PluginInstallationEntry {
                scope: PluginScope::parse(scope)?,
                project_path: entry
                    .get("projectPath")
                    .and_then(Value::as_str)
                    .map(PathBuf::from),
                install_path: PathBuf::from(install_path),
                version: entry
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                installed_at: entry
                    .get("installedAt")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                last_updated: entry
                    .get("lastUpdated")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                git_commit_sha: entry
                    .get("gitCommitSha")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            });
        }
        installed.plugins.insert(id.clone(), parsed);
    }
    Ok(installed)
}

pub fn save_installed_plugins(config_root: &Path, installed: &InstalledPlugins) -> Result<()> {
    let path = installed_plugins_path(config_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let value = serde_json::json!({
        "version": INSTALLED_PLUGINS_SCHEMA_VERSION,
        "plugins": installed.plugins,
    });
    write_atomic(&path, &serde_json::to_string_pretty(&value)?)?;
    Ok(())
}

/// Atomically replace one plugin state/document file through
/// [`crate::fs_atomic::write_atomic`]. The old fixed `path.with_extension("tmp")`
/// name was predictable: two writers could race on the same temp file, and a
/// leftover `.tmp` was indistinguishable from content to a later reader.
fn write_atomic(path: &Path, text: &str) -> Result<()> {
    crate::fs_atomic::write_atomic(path, text.as_bytes(), &WriteOptions::default())
}

/// Read a bounded JSON/text document and reject non-UTF-8 input.
///
/// `fs::read_to_string` is unbounded, so a hostile local marketplace or plugin
/// can allocate arbitrary memory before the JSON parser reports an error. The
/// metadata check also catches the common case without reading the file.
fn read_text_with_limit(path: &Path, limit: u64, label: &str) -> Result<String> {
    let metadata =
        fs::metadata(path).with_context(|| format!("could not stat {label} {}", path.display()))?;
    if metadata.len() > limit {
        bail!(
            "{label} {} exceeds {} MiB",
            path.display(),
            limit / (1024 * 1024)
        );
    }
    let bytes =
        fs::read(path).with_context(|| format!("could not read {label} {}", path.display()))?;
    if bytes.len() as u64 > limit {
        bail!(
            "{label} {} exceeds {} MiB",
            path.display(),
            limit / (1024 * 1024)
        );
    }
    String::from_utf8(bytes).with_context(|| format!("{label} {} must be UTF-8", path.display()))
}

/// Copy a plugin tree, refusing symlinks so an installed plugin can never
/// point outside its own directory.
pub fn copy_plugin_tree(source: &Path, destination: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(source)
        .with_context(|| format!("could not stat {}", source.display()))?;
    if metadata.file_type().is_symlink() {
        bail!(
            "plugin source contains unsupported symlink: {}",
            source.display()
        );
    }
    if metadata.is_dir() {
        fs::create_dir_all(destination)
            .with_context(|| format!("could not create {}", destination.display()))?;
        let mut entries: Vec<_> = fs::read_dir(source)?.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            copy_plugin_tree(&entry.path(), &destination.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source, destination)
        .with_context(|| format!("could not copy {}", source.display()))?;
    Ok(())
}

/// Remove a `.git` directory from a staged plugin tree.
///
/// Legacy does exactly this after copying into the cache: `rm(gitPath, {
/// recursive: true, force: true })` on `join(cachePath, '.git')`
/// (`pluginInstallationHelpers.ts:328-331`). A `.git` in the versioned cache
/// would be dead weight at best and, for a fetched clone, a full second copy of
/// the history at worst — and the version was already read from it.
///
/// Shared by [`install_staged_plugin`] and the CLI's own install path
/// (`commands.rs::install_local_plugin`) so neither can forget it.
pub fn strip_git_directory(staged: &Path) -> Result<()> {
    let git_dir = staged.join(".git");
    match fs::symlink_metadata(&git_dir) {
        Ok(_) => remove_tree(&git_dir),
        Err(_) => Ok(()),
    }
}

/// Install a plugin from a known marketplace.
///
/// Content lands at the legacy versioned cache path
/// `{pluginsDir}/cache/{sanitizedMarketplace}/{sanitizedPlugin}/{sanitizedVersion}`
/// (`getVersionedCachePath`, `pluginLoader.ts:139-177`), recorded in the
/// **state file** `installed_plugins.json` as `installPath` — which is what
/// `loadPluginFromMarketplaceEntryCacheOnly` reads back
/// (`pluginLoader.ts:2098-2140`) and what the orphan sweep protects
/// (`cacheUtils.ts:133-147`). When the marketplace entry is not `strict`, a
/// manifest is synthesized from the entry so the installed directory is
/// loadable either way.
///
/// Order matches `cacheAndRegisterPlugin` (`pluginInstallationHelpers.ts:128-226`):
/// materialize → compute the version from what was materialized (`calculatePluginVersion`:
/// manifest version, then marketplace entry version, then `'unknown'`) → rename
/// into the versioned path → record the state. The version cannot be known
/// before the tree exists, which is exactly why the install goes through a
/// staging directory.
///
/// Two legacy guards run first. `assertInstallableScope` refuses the `managed`
/// scope (`pluginOperations.ts:90-98`), and zip-cache mode
/// (`CLAUDE_CODE_PLUGIN_USE_ZIP_CACHE`) is refused because this CLI cannot
/// reproduce it — see [`ensure_zip_cache_mode_supported`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn install_plugin(
    config_root: &Path,
    plugin_id: &str,
    scope: PluginScope,
) -> Result<PluginInstallationEntry> {
    ensure_installable_scope(scope)?;
    ensure_zip_cache_mode_supported(&PluginDirEnv::from_env())?;
    let (plugin_name, marketplace_name) = parse_plugin_identifier(plugin_id)?;
    // `installResolvedPlugin`'s policy gate (`pluginInstallationHelpers.ts:365-368`):
    // a managed-settings `enabledPlugins[pluginId] === false` blocks the install
    // at every scope before any content is fetched or recorded. This is the
    // same chokepoint-purpose check as legacy's, so a blocked plugin cannot
    // reach the cache even when a caller skipped its own guard.
    if is_plugin_blocked_by_policy_in(
        &crate::config::SettingsPaths::for_default_dir(config_root),
        plugin_id,
    ) {
        bail!(
            "Plugin \"{plugin_id}\" is blocked by your organization's policy and cannot be installed"
        );
    }
    let known = read_known_marketplaces(config_root)?;
    let marketplace = known.get(&marketplace_name).with_context(|| {
        format!(
            "marketplace '{marketplace_name}' is not configured (known: {})",
            known.keys().cloned().collect::<Vec<_>>().join(", ")
        )
    })?;
    let manifest = load_marketplace_manifest(&marketplace.install_location)?;
    let plugin = manifest
        .plugins
        .iter()
        .find(|plugin| plugin.name == plugin_name)
        .with_context(|| {
            format!("plugin '{plugin_name}' not found in marketplace '{marketplace_name}'")
        })?;
    // Local sources resolve in place; remote kinds are fetched into a scratch
    // directory under the cache first (see [`materialize_plugin_source`]).
    let fetched = materialize_plugin_source(config_root, &manifest, plugin)?;

    // Stage under the cache root, then rename into the versioned path — never
    // write straight into `cache/{m}/{p}/{v}`, because an interrupted install
    // would leave a directory that looks like a live version of the plugin.
    let staged = stage_plugin_content_dir(config_root, &format!("install-{plugin_id}"))?;
    let outcome = install_staged_plugin(
        config_root,
        plugin_id,
        scope,
        plugin,
        &fetched.path,
        &staged,
        fetched.git_commit_sha.as_deref(),
    );
    // The fetch scratch is ours whether the install worked or not: the staged
    // copy already holds everything the versioned path needs.
    if let Some(cleanup) = &fetched.cleanup {
        let _ = remove_tree(cleanup);
    }
    if outcome.is_err() {
        // On success `move_staged_plugin_to_versioned_cache` consumed it; on
        // any failure it is still there and must not survive as a fake version.
        let _ = remove_tree(&staged);
    }
    outcome
}

/// `assertInstallableScope` (`pluginOperations.ts:90-98`): plugins cannot be
/// installed to `managed` scope (that one is written only from managed
/// settings), and the message lists the three scopes that can.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn ensure_installable_scope(scope: PluginScope) -> Result<()> {
    if matches!(scope, PluginScope::Managed) {
        bail!(
            "Invalid scope \"{}\". Must be one of: user, project, local",
            scope.as_str()
        );
    }
    Ok(())
}

/// Refuse the zip-cache install mode (`CLAUDE_CODE_PLUGIN_USE_ZIP_CACHE`).
///
/// **Evidence that the mode is reachable, not dead.** In legacy the conversion
/// at `pluginInstallationHelpers.ts:204-209` is gated by
/// `isPluginZipCacheEnabled()` alone — not by the source kind — and
/// `cacheAndRegisterPlugin` is the path every install takes, including a
/// marketplace entry whose source is a relative local directory
/// (`installResolvedPlugin` resolves `localSourcePath` and calls it,
/// `pluginInstallationHelpers.ts:458-473`). The mode is *skipped* for local
/// *marketplaces* by the headless reconciler
/// (`isMarketplaceSourceSupportedByZipCache` excludes `file`/`directory`,
/// `zipCache.ts:402-406`), but a relative local source inside a supported
/// (cloned) marketplace still reaches the conversion. So it cannot be
/// dismissed as unreachable for local sources.
///
/// **Why this CLI refuses instead.** Reproducing it needs a zip writer (this
/// crate has none) and a matching read path: legacy extracts a recorded `.zip`
/// at load time (`pluginLoader.ts:2143`, `:2383`), while [`load`] reads
/// directories, so a `.zip` path recorded here could never be loaded again.
/// Recording a plain directory in that mode instead would silently diverge
/// from a legacy tree the user may share. The orphan sweep already skips the
/// whole mode (`cleanup_orphaned_plugin_versions`), so the mode is consistently
/// "explicitly unsupported" rather than half-supported.
///
/// **Dependency evidence (option B).** The lock has no `zip`, `tar`, or `zstd`
/// crate, and `flate2` supplies only raw DEFLATE, not a ZIP container. The
/// MCPB reader added beside [`load_mcpb_bundle`] now owns a *read* path
/// (EOCD/central directory/local headers, stored + deflate, path-traversal and
/// zip-bomb guards), and `flate2` is a direct dependency for it. This mode
/// still cannot be supported: it needs a ZIP **writer** at install
/// (`convertDirectoryToZipInPlace`, `zipCache.ts:203-318`, including Unix mode
/// bits in `external_attr`), and its load path is a session temp directory
/// that a later `load` reads (`pluginLoader.ts:2143-2165`), not a per-bundle
/// content-addressed cache. Naming the refusal is the auditable choice here
/// rather than shipping a mode whose recorded `.zip` install path this CLI
/// could never load.
///
/// The exact legacy behaviour this refusal stands in for, in order:
/// `cacheAndRegisterPlugin` moves the staged plugin into
/// `cache/{marketplace}/{plugin}/{version}` then, when the env is truthy,
/// `convertDirectoryToZipInPlace` replaces that directory with
/// `{same path}.zip` — collect every file under the directory (skipping
/// `.git`, resolving symlinked files, skipping symlinked dirs),
/// `zipSync(..., { level: 6 })` with Unix mode bits (`os: 3`,
/// `attrs: mode << 16`), atomic tmp+rename write, delete the directory —
/// and records the `.zip` path as `installPath` in `installed_plugins.json`
/// (`pluginInstallationHelpers.ts:167-209`, `src/utils/plugins/zipCache.ts:
/// 203-318`). At load, `extractZipToDirectory` inflates that archive into a
/// per-session temp dir (`getSessionPluginCachePath`) before [`load`]-equivalent
/// reads it, restoring `+x` from the central directory, and a corrupt entry
/// is deleted so the next install recreates it (`pluginLoader.ts:2143-2165`,
/// `:2383-2401`). This CLI does none of that: it stays on directory-shaped
/// installs and refuses when the env is set, so a legacy-shared `plugins/`
/// tree is never misread as directory-shaped here.
///
/// Public because the CLI's own install path (`commands.rs::install_local_plugin`)
/// reaches the same conversion point — `cacheAndRegisterPlugin` is the single
/// cache writer every install path uses (`pluginInstallationHelpers.ts:458-473`)
/// — so both entry points must refuse the mode, not just [`install_plugin`].
pub fn ensure_zip_cache_mode_supported(env: &PluginDirEnv) -> Result<()> {
    if env.zip_cache_enabled() {
        bail!(
            "plugin zip-cache mode ({PLUGIN_ZIP_CACHE_ENV}) is not supported by this CLI: \
             it needs a zip writer/reader this build has no dependency for \
             (directory -> .zip at install, .zip -> session temp dir at load); \
             unset {PLUGIN_ZIP_CACHE_ENV} to install plugins"
        );
    }
    Ok(())
}

/// The body of [`install_plugin`], once the staging directory exists.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn install_staged_plugin(
    config_root: &Path,
    plugin_id: &str,
    scope: PluginScope,
    plugin: &MarketplacePlugin,
    source: &Path,
    staged: &Path,
    git_commit_sha: Option<&str>,
) -> Result<PluginInstallationEntry> {
    if source.is_dir() {
        copy_plugin_tree(source, staged)?;
        strip_git_directory(staged)?;
    } else {
        // A single-file source is a plugin manifest; keep the conventional
        // `.claude-plugin/plugin.json` layout around it.
        let manifest_dir = staged.join(".claude-plugin");
        fs::create_dir_all(&manifest_dir)?;
        fs::copy(source, manifest_dir.join("plugin.json"))?;
    }

    let installed_manifest = staged.join(".claude-plugin/plugin.json");
    if !installed_manifest.is_file() {
        if plugin.strict {
            bail!(
                "plugin '{plugin_id}' is strict but its source has no .claude-plugin/plugin.json"
            );
        }
        // Only the fields the entry actually declares. `serde_json::json!`
        // would turn the `Option`s into `null`, and `PluginManifestSchema`
        // rejects `"description": null` ("expected string, received null"),
        // so a synthesized manifest has to omit absent fields the way legacy's
        // `{...}` spread does.
        let mut synthesized = serde_json::Map::new();
        synthesized.insert("name".into(), Value::String(plugin.name.clone()));
        if let Some(version) = plugin.version.clone() {
            synthesized.insert("version".into(), Value::String(version));
        }
        if let Some(description) = plugin.description.clone() {
            synthesized.insert("description".into(), Value::String(description));
        }
        fs::create_dir_all(
            installed_manifest
                .parent()
                .context("installed manifest has no parent")?,
        )?;
        fs::write(
            &installed_manifest,
            serde_json::to_string_pretty(&Value::Object(synthesized))?,
        )?;
    }
    // Validate the staged tree and derive the version from it. Priority matches
    // `calculatePluginVersion` (`pluginVersioning.ts:36-106`): manifest version,
    // then the marketplace entry's, then the fetched git SHA (shortened to 12
    // characters, `:68-97`), then `'unknown'`. The local-source git probe
    // legacy runs at `:90-97` is deliberately absent: a local marketplace's own
    // checkout says nothing about the plugin's version and this CLI records no
    // `gitCommitSha` for a tree it did not fetch.
    let descriptor = load(staged)
        .with_context(|| format!("installed plugin '{plugin_id}' is invalid"))
        .map(|descriptor| with_plugin_id(descriptor, plugin_id))?;
    let version = descriptor
        .version
        .clone()
        .or_else(|| plugin.version.clone())
        .or_else(|| git_commit_sha.map(|sha| sha.chars().take(12).collect::<String>()))
        .unwrap_or_else(|| UNKNOWN_PLUGIN_VERSION.to_owned());
    // The descriptor's root names the staging path that the rename is about to
    // invalidate, so only its fields are used from here on.
    drop(descriptor);
    let mut installed = load_installed_plugins(config_root)?;
    let published = publish_staged_plugin_cache(config_root, plugin_id, &version, staged)?;
    let destination = published.destination.clone();
    let entry = PluginInstallationEntry {
        scope,
        project_path: match scope {
            PluginScope::Project | PluginScope::Local => std::env::current_dir().ok(),
            _ => None,
        },
        install_path: destination.clone(),
        version: Some(version),
        installed_at: Some(now_iso8601()),
        last_updated: Some(now_iso8601()),
        git_commit_sha: git_commit_sha.map(str::to_owned),
    };
    installed.add(plugin_id, entry.clone());
    if let Err(error) = save_installed_plugins(config_root, &installed) {
        published
            .rollback()
            .context("could not roll back plugin content after a state write failure")?;
        return Err(error);
    }
    // The state file is already durable; failing to delete the hidden backup
    // must not turn a successful install into an error.
    let _ = published.commit();
    Ok(entry)
}

/// Remove a plugin's installed directory and installation records.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn uninstall_plugin(config_root: &Path, plugin_id: &str) -> Result<usize> {
    uninstall_plugin_scope(config_root, plugin_id, false).map(|outcome| outcome.removed_scopes)
}

/// Uninstall, then apply the side effects legacy runs on the last scope
/// (`pluginOperations.ts:519-541`): remove the record from
/// `installed_plugins.json`, stamp the version no installation points at with
/// `.orphaned_at` ([`mark_plugin_version_orphaned`]), with `delete_data_dir`
/// remove the persistent `${CLAUDE_PLUGIN_DATA}` directory, and always wipe
/// the stored plugin options ([`delete_plugin_options`]).
///
/// Both are best-effort by contract — orphan marking swallows its write error
/// (`cacheUtils.ts:59-63`) and data-dir removal must never surface as "uninstall
/// failed" (`pluginDirectories.ts:162-167`) — so their failures arrive in
/// [`UninstallOutcome::notes`] rather than as an `Err`.
///
/// The version directory itself is **left on disk**, which is exactly what
/// legacy does (`pluginOperations.ts:525-527` marks and never unlinks): the
/// 7-day sweep reaps it, so a reinstall of the same version is a cache hit and a
/// mistake is recoverable. Before the cache-layout switch this CLI deleted the
/// content here instead, which was only safe because the flat directory held one
/// plugin and nothing else — a versioned cache directory is shared by every
/// scope that names that version, so deleting it from one uninstall could take
/// out another installation's content. Now that content is version-scoped, the
/// mark-and-leave behaviour is both the legacy one and the only correct one, and
/// it is what gives the orphan sweep something to sweep.
///
/// `last_scope` is always true because this CLI exposes only the `user` scope
/// for uninstall (`commands.rs:1244`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn uninstall_plugin_scope(
    config_root: &Path,
    plugin_id: &str,
    delete_data_dir: bool,
) -> Result<UninstallOutcome> {
    uninstall_plugin_scope_in(
        config_root,
        plugin_id,
        delete_data_dir,
        &PluginDirEnv::from_env(),
    )
}

/// Same, with the directory environment supplied so the data-dir side of an
/// uninstall is testable without mutating the process environment. Both the
/// live [`uninstall_plugin_scope`] and the removal itself resolve the plugins
/// directory through the legacy `getPluginsDirectory` precedence, and the
/// reported data-dir path is spelled by the environment's own
/// [`PluginDirEnv::plugin_data_dir_path`] — the same pure path
/// `getPluginDataDirSize`/`deletePluginDataDir` operate on
/// (`pluginDirectories.ts:92-100`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn uninstall_plugin_scope_in(
    config_root: &Path,
    plugin_id: &str,
    delete_data_dir: bool,
    env: &PluginDirEnv,
) -> Result<UninstallOutcome> {
    parse_plugin_identifier(plugin_id)?;
    let plugins_dir = env.plugins_directory(config_root);
    migrate_legacy_install_layout(config_root);
    let mut installed = load_installed_plugins(config_root)?;
    // Legacy removes one scope's record and orphans the version only when
    // nothing else points at it any more (`isLastScope`).
    let install_paths: Vec<PathBuf> = installed
        .plugins
        .get(plugin_id)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| entry.install_path.clone())
                .collect()
        })
        .unwrap_or_default();
    let removed = installed.remove(plugin_id);
    if removed == 0 {
        bail!("plugin '{plugin_id}' is not installed");
    }
    save_installed_plugins(config_root, &installed)?;
    let mut outcome = UninstallOutcome {
        removed_scopes: removed,
        last_scope: true,
        ..UninstallOutcome::default()
    };
    // The pre-switch flat directory is not version-scoped, so it is still this
    // plugin's private property and goes with the record; the versioned cache
    // path stays for the sweep.
    let flat = flat_install_dir_for(config_root, plugin_id);
    if flat.is_dir() {
        remove_tree(&flat)
            .with_context(|| format!("could not remove install directory {}", flat.display()))?;
    }
    for path in install_paths {
        if !path.exists() {
            // Nothing to mark: either the state file named a path that was
            // already deleted by hand, or a sweep reaped it first. Legacy's
            // `writeFile` would fail here and log; the note is that log.
            outcome.notes.push(format!(
                "Skipped .orphaned_at for {}: install directory {} no longer exists",
                plugin_id,
                path.display()
            ));
            continue;
        }
        match mark_plugin_version_orphaned_now(&path) {
            None => outcome.orphaned.push(path),
            Some(note) => outcome.notes.push(note),
        }
    }
    if delete_data_dir {
        // `getPluginDataDirSize` first, then `deletePluginDataDir` — the order
        // the interactive uninstall uses (`ManagePlugins.tsx:1057-1072`: the
        // size decides whether the confirm dialog is shown, and the delete
        // only runs after). There is no dialog here, so the measured size is
        // carried on the outcome for the caller to report. `None` means the
        // dir was absent or empty, the same "skip the prompt" answer legacy
        // gets (`pluginDirectories.ts:156-159`).
        let bytes = get_plugin_data_dir_size(&plugins_dir, plugin_id)
            .ok()
            .flatten()
            .map(|(bytes, _)| bytes);
        if let Some(note) = delete_plugin_data_dir(&plugins_dir, plugin_id) {
            outcome.notes.push(note);
        } else {
            outcome.data_dir_removed = Some(env.plugin_data_dir_path(config_root, plugin_id));
            outcome.data_dir_bytes = bytes;
        }
    }
    // Last scope: `deletePluginOptions` (`pluginOperations.ts:528-541`), run
    // outside the `deleteDataDir` guard because it needs only the id — the
    // stored options outlive every install of the plugin otherwise. It never
    // throws, so the uninstall's success stands either way.
    delete_plugin_options(config_root, plugin_id);
    Ok(outcome)
}

/// Remove **one** installation (scope + project path) and apply the last-scope
/// side effects only when no installation of the id remains.
///
/// This is the scoped face of [`uninstall_plugin_scope_in`], which removes
/// every record at once and was the correct shape while the CLI exposed only
/// `user`. With project/local installs live, removing the whole list would
/// uninstall a plugin from a scope the user never named. The order is
/// legacy's `uninstallPluginOp` (`pluginOperations.ts:505-541`): remove the
/// settings key, drop the V2 record for this scope, then — only if
/// `isLastScope` — mark the version orphaned, wipe stored options and delete
/// the data directory.
pub fn uninstall_plugin_entry_in(
    config_root: &Path,
    plugin_id: &str,
    scope: PluginScope,
    project_path: Option<&Path>,
    delete_data_dir: bool,
    env: &PluginDirEnv,
) -> Result<UninstallOutcome> {
    parse_plugin_identifier(plugin_id)?;
    let plugins_dir = env.plugins_directory(config_root);
    migrate_legacy_install_layout(config_root);
    let mut installed = load_installed_plugins(config_root)?;
    let Some(removed) = installed.remove_at(plugin_id, scope, project_path) else {
        bail!(
            "plugin '{plugin_id}' is not installed at {} scope",
            scope.as_str()
        );
    };
    let last_scope = !installed.is_installed(plugin_id);
    save_installed_plugins(config_root, &installed)?;
    let mut outcome = UninstallOutcome {
        removed_scopes: 1,
        last_scope,
        ..UninstallOutcome::default()
    };
    if !last_scope {
        // Another scope still points at this id: its content is live, so the
        // version must not be marked and the shared data dir must survive.
        return Ok(outcome);
    }
    let flat = flat_install_dir_for(config_root, plugin_id);
    if flat.is_dir() {
        remove_tree(&flat)
            .with_context(|| format!("could not remove install directory {}", flat.display()))?;
    }
    let path = removed.install_path;
    if !path.exists() {
        outcome.notes.push(format!(
            "Skipped .orphaned_at for {}: install directory {} no longer exists",
            plugin_id,
            path.display()
        ));
    } else {
        match mark_plugin_version_orphaned_now(&path) {
            None => outcome.orphaned.push(path),
            Some(note) => outcome.notes.push(note),
        }
    }
    if delete_data_dir {
        let bytes = get_plugin_data_dir_size(&plugins_dir, plugin_id)
            .ok()
            .flatten()
            .map(|(bytes, _)| bytes);
        if let Some(note) = delete_plugin_data_dir(&plugins_dir, plugin_id) {
            outcome.notes.push(note);
        } else {
            outcome.data_dir_removed = Some(env.plugin_data_dir_path(config_root, plugin_id));
            outcome.data_dir_bytes = bytes;
        }
    }
    delete_plugin_options(config_root, plugin_id);
    Ok(outcome)
}

/// Where the pre-refactor flat directory for an id would have been.
fn flat_install_dir_for(config_root: &Path, plugin_id: &str) -> PathBuf {
    legacy_install_root(config_root).join(plugin_id)
}

/// What one uninstall did, so the caller can print legacy's warnings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallOutcome {
    pub removed_scopes: usize,
    /// No installation of this id remained after removal, so the version was
    /// eligible for the orphan mark and data-dir cleanup.
    pub last_scope: bool,
    /// Version directories successfully stamped with `.orphaned_at`.
    pub orphaned: Vec<PathBuf>,
    pub data_dir_removed: Option<PathBuf>,
    /// Bytes the removed data dir held, measured before deletion with
    /// [`get_plugin_data_dir_size`] — the number the interactive confirm
    /// dialog shows (`ManagePlugins.tsx:1064-1070`). `None` when nothing was
    /// removed or the dir was absent/empty.
    pub data_dir_bytes: Option<u64>,
    pub notes: Vec<String>,
}

fn now_iso8601() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

// ---------------------------------------------------------------------------
// enable / disable state (`config.json` -> `enabledPlugins`)
// ---------------------------------------------------------------------------

pub fn config_path(config_root: &Path) -> PathBuf {
    config_root.join("config.json")
}

/// Read the enable-state document, recovering from a corrupt file.
///
/// This is on the startup path — `active_plugin_dirs` runs at `main.rs:213`,
/// before provider resolution — and a hand-edited or half-written
/// `~/.codeness/config.json` used to abort the whole CLI here: `codeness -p`
/// exited 1 with `invalid configuration JSON …` and stayed bricked until the
/// user repaired the file by hand. Legacy's `getConfig`
/// (`src/utils/config.ts:1470-1621`) never throws for a malformed file: it
/// warns, backs the bytes up, and returns defaults. So this read now goes
/// through [`crate::config::read_config_document_or_default`] and is
/// infallible for a malformed or unreadable file, yielding what a missing file
/// already yielded (`Value::Null`). A UTF-8 BOM is stripped first (legacy
/// `:1476`), so a PowerShell-authored config is valid rather than corrupted.
fn read_config(config_root: &Path) -> Result<Value> {
    Ok(crate::config::read_config_document_or_default(
        &config_path(config_root),
        &config_root.join("backups"),
    ))
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn write_config(config_root: &Path, value: &Value) -> Result<()> {
    let path = config_path(config_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(&path, &serde_json::to_string_pretty(value)?)?;
    Ok(())
}

/// Plugin ids explicitly enabled in `config.json`.
///
/// Entries whose key does not parse as `plugin@marketplace` are skipped rather
/// than rejected, matching the filter `loadPluginsFromMarketplaces` applies to
/// the same map (`pluginLoader.ts:1906-1910`: `PluginIdSchema().safeParse(key)`
/// must succeed). This map is read on the startup path
/// (`active_plugin_dirs`, `main.rs:129`), so a stale or hand-edited key is
/// inert state, not a reason to refuse to start.
pub fn enabled_plugin_ids(config_root: &Path) -> Result<BTreeSet<String>> {
    let value = read_config(config_root)?;
    let Some(entries) = value
        .get("enabledPlugins")
        .or_else(|| value.get("enabled_plugins"))
        .and_then(Value::as_object)
    else {
        return Ok(BTreeSet::new());
    };
    let mut enabled = BTreeSet::new();
    for (identifier, enabled_value) in entries {
        if enabled_value.as_bool() == Some(true) && parse_plugin_identifier(identifier).is_ok() {
            enabled.insert(identifier.clone());
        }
    }
    Ok(enabled)
}

/// Enable or disable a plugin by writing `enabledPlugins` in `config.json`.
/// A disabled plugin keeps its `false` entry so the choice survives restarts.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn set_plugin_enabled(config_root: &Path, plugin_id: &str, enabled: bool) -> Result<()> {
    parse_plugin_identifier(plugin_id)?;
    let mut value = read_config(config_root)?;
    if !value.is_object() {
        value = Value::Object(serde_json::Map::new());
    }
    let object = value
        .as_object_mut()
        .context("plugin configuration must be a JSON object")?;
    let entry = object
        .entry("enabledPlugins")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(serde_json::Map::new());
    }
    entry
        .as_object_mut()
        .context("enabledPlugins must be a JSON object")?
        .insert(plugin_id.to_owned(), Value::Bool(enabled));
    write_config(config_root, &value)
}

/// Enable or disable every installed plugin at once.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn set_all_plugins_enabled(config_root: &Path, enabled: bool) -> Result<Vec<String>> {
    let installed = load_installed_plugins(config_root)?;
    let ids = installed.installed_ids();
    for id in &ids {
        set_plugin_enabled(config_root, id, enabled)?;
    }
    Ok(ids)
}

/// Return explicit session plugin directories plus enabled user installations.
///
/// Installed plugins are only activated when their `enabledPlugins` entry is
/// true. `--bare` keeps the Rust CLI isolated from the default config, while
/// explicit `--plugin-dir` entries remain active in either mode. Built-in
/// plugins (`{name}@builtin`) are not installations — they are handled by
/// [`builtin_plugin_states`] — so activation ignores their entries, exactly as
/// `loadPluginsFromMarketplaces` does (`pluginLoader.ts:1911-1913`).
///
/// The content directory is resolved the way legacy resolves it — from the
/// `installPath` recorded in `installed_plugins.json`
/// (`pluginLoader.ts:2051-2059`, read back by
/// `loadPluginFromMarketplaceEntryCacheOnly` at `:2098-2140`) — and, when no
/// record names one, by probing `cache/{marketplace}/{plugin}/` for a single
/// version directory, which is `probeSeedCacheAnyVersion`'s rule
/// (`pluginLoader.ts:220-238`: exactly one version, otherwise ambiguous).
///
/// The install root is resolved through the legacy
/// `getPluginsDirectory` precedence (`pluginDirectories.ts:53-63`), so
/// `CLAUDE_CODE_PLUGIN_CACHE_DIR` and the cowork switch move it the same way
/// they move it in the TypeScript.
pub fn active_plugin_dirs(options: &crate::cli_args::Options) -> Result<Vec<PathBuf>> {
    let config_root = std::env::var_os("CODENESS_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| crate::config::home_dir().map(|path| path.join(".codeness")))
        .context("cannot locate the home directory; set CODENESS_CONFIG_DIR")?;
    active_plugin_dirs_from(options, &config_root)
}

fn active_plugin_dirs_from(
    options: &crate::cli_args::Options,
    config_root: &Path,
) -> Result<Vec<PathBuf>> {
    let mut directories = options.plugin_dir.clone();
    if options.bare {
        return Ok(directories);
    }
    // A tree written before the cache-layout switch is relocated on read, so
    // an upgrade never silently uninstalls the user's plugins. See
    // [`migrate_legacy_install_layout`] for why relocation and not invalidation.
    migrate_legacy_install_layout(config_root);
    // A corrupt `installed_plugins.json` must not brick startup. Legacy's
    // `loadInstalledPluginsV2` catches every read/parse/schema error and proceeds
    // with empty state (`installedPluginsManager.ts:352-362`), so the activation
    // path does the same — the warning and the backup come from the shared
    // recovering reader.
    //
    // The write paths keep the fallible `load_installed_plugins`: a save that
    // could not read the state it is about to replace must abort rather than
    // silently overwrite it, which is stricter than legacy on purpose. Nothing
    // that ever ran was bricks-the-CLI strict about this file.
    let installed = match load_installed_plugins(config_root) {
        Ok(installed) => installed,
        Err(error) => {
            let path = installed_plugins_path(config_root);
            if path.is_file() {
                crate::config::warn_and_backup_corrupted_config(
                    &path,
                    &config_root.join("backups"),
                );
            }
            eprintln!(
                "codeness: could not load installed plugin state ({}); continuing with none. {error}",
                path.display()
            );
            InstalledPlugins::default()
        }
    };
    for identifier in enabled_plugin_ids(config_root)? {
        // Built-in plugins are not installations. `getBuiltinPlugins()`
        // materializes them with the `builtin` sentinel in place of a path
        // (`builtinPlugins.ts:57-102`) and `loadPluginsFromMarketplaces`
        // excludes their entries from the marketplace loader
        // (`pluginLoader.ts:1911-1913`), so an enabled `{name}@builtin` entry
        // has no directory to resolve and must not be reported as a cache miss.
        // Probe against the real modules: the loader's predicate keeps
        // `demo@tools` and drops `alpha@builtin`; `@builtin` matches
        // case-sensitively, so `beta@BUILTIN` stays an ordinary marketplace id.
        if is_builtin_plugin_id(&identifier) {
            continue;
        }
        // The record is the whole answer, as in legacy
        // (`pluginLoader.ts:2051-2059` → `installEntry.installPath`): an
        // enabled id with no record, or a record whose content is gone, is a
        // `plugin-cache-miss` (`:2130-2138`), not something to go looking for
        // in the cache tree.
        let directory = match resolve_installed_content_path(&installed, &identifier)
            .filter(|path| path.is_dir())
        {
            Some(directory) => directory,
            None => bail!(
                "enabled plugin '{}' is missing from {}",
                identifier,
                plugin_content_family_dir(config_root, &identifier).display()
            ),
        };
        if !directories.iter().any(|existing| existing == &directory) {
            directories.push(directory);
        }
    }
    Ok(directories)
}

/// `probeSeedCache` / `probeSeedCacheAnyVersion` (`pluginLoader.ts:195-238`)
/// are **not** implemented here, and that is deliberate rather than an omission:
/// they let the *full* loader (which would otherwise clone or download) take a
/// pre-provisioned tree from `CLAUDE_CODE_PLUGIN_SEED_DIR` instead, and this CLI
/// installs only from local marketplace directories, so there is no fetch for a
/// seed to short-circuit. The cache-only loader that activation mirrors
/// (`pluginLoader.ts:2098-2140`) never consults seeds at all — it reads
/// `installPath` and reports `plugin-cache-miss`. Adding a seed read to the
/// resolver would therefore *diverge* from legacy, not converge on it: content
/// with no record is an orphan for the sweep, not an installation.
/// [`plugin_seed_dirs`] stays available for the fetch path when one lands.

// ---------------------------------------------------------------------------
// built-in plugins
// ---------------------------------------------------------------------------

/// A plugin that ships with the CLI. Built-in plugins appear alongside
/// marketplace plugins and can be enabled or disabled by the user; their id is
/// `{name}@builtin`.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct BuiltinPluginDefinition {
    pub name: String,
    pub description: String,
    pub version: Option<String>,
    pub default_enabled: bool,
    pub skills: Vec<String>,
    pub mcp_servers: Vec<String>,
    pub hooks_events: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct BuiltinPluginState {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: Option<String>,
    pub enabled: bool,
    pub skills: Vec<String>,
    pub mcp_servers: Vec<String>,
    pub hooks_events: Vec<String>,
}

/// Whether a plugin id refers to the built-in marketplace.
pub fn is_builtin_plugin_id(plugin_id: &str) -> bool {
    plugin_id.ends_with(&format!("@{BUILTIN_MARKETPLACE_NAME}"))
}

/// Resolve the enabled/disabled state of every registered built-in plugin.
///
/// Precedence matches `getBuiltinPlugins` (`builtinPlugins.ts:71-76`):
/// `userSetting !== undefined ? userSetting === true : (defaultEnabled ?? true)`.
/// A **present** entry is the user's decision and only the boolean `true`
/// enables it — the definition's default applies solely when the key is absent.
/// The settings schema admits `string[]` values alongside booleans
/// (`types.ts:593-598`), so an array-valued entry means "defined, not `true`"
/// and must disable the plugin rather than fall back to the default. The
/// previous `as_bool().unwrap_or(default)` treated every non-boolean (arrays,
/// `null`, strings) as absent and re-enabled a plugin the user had turned off.
///
/// One documented edge: a malformed value like `null` fails the legacy settings
/// schema and makes the whole settings source unreadable (so legacy falls back
/// to the default). This CLI reads `config.json` raw, so a malformed value
/// counts as present-and-disabled — one step stricter, never silently enabling.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn builtin_plugin_states(
    config_root: &Path,
    definitions: &[BuiltinPluginDefinition],
) -> Result<Vec<BuiltinPluginState>> {
    let value = read_config(config_root)?;
    let user_settings = value
        .get("enabledPlugins")
        .or_else(|| value.get("enabled_plugins"))
        .and_then(Value::as_object);
    let mut states = Vec::with_capacity(definitions.len());
    for definition in definitions {
        let id = format!("{}@{BUILTIN_MARKETPLACE_NAME}", definition.name);
        let enabled = match user_settings.and_then(|settings| settings.get(&id)) {
            Some(value) => value.as_bool() == Some(true),
            None => definition.default_enabled,
        };
        states.push(BuiltinPluginState {
            id,
            name: definition.name.clone(),
            description: definition.description.clone(),
            version: definition.version.clone(),
            enabled,
            skills: definition.skills.clone(),
            mcp_servers: definition.mcp_servers.clone(),
            hooks_events: definition.hooks_events.clone(),
        });
    }
    states.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(states)
}

/// Turn an enabled built-in plugin's skill names into skill documents by
/// resolving them against the bundled skill registry.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn builtin_plugin_skills(
    config_root: &Path,
    definitions: &[BuiltinPluginDefinition],
) -> Result<Vec<crate::skills::SkillDocument>> {
    let mut documents = Vec::new();
    for state in builtin_plugin_states(config_root, definitions)? {
        if !state.enabled {
            continue;
        }
        for name in &state.skills {
            if let Some(document) = crate::skills::bundled_skill_document(name) {
                documents.push(document);
            }
        }
    }
    documents.sort_by(|left, right| left.metadata.name.cmp(&right.metadata.name));
    Ok(documents)
}

// ---------------------------------------------------------------------------
// dependencies
// ---------------------------------------------------------------------------

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn dependency_conflicts(descriptors: &[PluginDescriptor]) -> Vec<String> {
    let versions: BTreeMap<&str, BTreeSet<Option<&str>>> = descriptors
        .iter()
        .filter_map(|p| p.version.as_deref().map(|v| (p.name.as_str(), v)))
        .fold(BTreeMap::new(), |mut map, (name, version)| {
            map.entry(name).or_default().insert(Some(version));
            map
        });
    versions
        .into_iter()
        .filter(|(_, versions)| versions.len() > 1)
        .map(|(name, versions)| format!("plugin {name} has conflicting versions: {versions:?}"))
        .collect()
}

/// Plugin dependencies that no enabled plugin satisfies.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn missing_dependencies(
    descriptors: &[PluginDescriptor],
    enabled: &BTreeSet<String>,
) -> Vec<String> {
    let available: BTreeSet<&str> = descriptors
        .iter()
        .map(|descriptor| descriptor.name.as_str())
        .collect();
    let mut missing = Vec::new();
    for descriptor in descriptors {
        for dependency in &descriptor.dependencies {
            let satisfied_by_available = available.contains(dependency.name.as_str());
            let satisfied_by_enabled = enabled.iter().any(|id| {
                id.split_once('@').map(|(name, _)| name) == Some(dependency.name.as_str())
            });
            if !satisfied_by_available && !satisfied_by_enabled {
                missing.push(format!(
                    "plugin {} depends on missing plugin {}",
                    descriptor.name, dependency.name
                ));
            }
        }
    }
    missing
}

/// `qualifyDependency` (`dependencyResolver.ts:39-55`): a bare dependency
/// inherits the declaring plugin's marketplace, except for `@inline` plugins
/// (loaded from `--plugin-dir`), whose dependencies stay bare so they can only
/// match by name.
pub fn qualify_dependency(dependency: &str, declaring_plugin_id: &str) -> String {
    if dependency.contains('@') {
        return dependency.to_owned();
    }
    match declaring_plugin_id.split_once('@') {
        Some((_, marketplace)) if marketplace != INLINE_MARKETPLACE => {
            format!("{dependency}@{marketplace}")
        }
        _ => dependency.to_owned(),
    }
}

/// `findReverseDependents` (`dependencyResolver.ts:244-263`): the manifest
/// names of *enabled* plugins that declare `plugin_id` as a dependency.
///
/// The caller supplies only enabled plugins, keyed by their plugin id
/// (`name@marketplace`), because "enabled" is a settings question this module
/// does not own. A qualified dependency must match the full id; a bare one
/// (only possible for an `@inline` declaring plugin) matches the target's bare
/// name, exactly legacy's `marketplace ? qualified === pluginId : qualified ===
/// targetName`. The target itself is never its own dependent.
pub fn find_reverse_dependents(
    plugins: &[(String, PluginDescriptor)],
    plugin_id: &str,
) -> Vec<String> {
    let target_name = plugin_id
        .split_once('@')
        .map_or(plugin_id, |(name, _)| name);
    plugins
        .iter()
        .filter(|(source, _)| source.as_str() != plugin_id)
        .filter(|(source, descriptor)| {
            descriptor.dependencies.iter().any(|dependency| {
                let qualified = qualify_dependency(&dependency.name, source.as_str());
                if qualified.contains('@') {
                    qualified == plugin_id
                } else {
                    qualified == target_name
                }
            })
        })
        .map(|(_, descriptor)| descriptor.name.clone())
        .collect()
}

/// `formatDependencyCountSuffix` (`dependencyResolver.ts:289-299`): the
/// install confirmation's ` (+ N dependencies)` tail, singular for one.
pub fn dependency_count_suffix(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => " (+ 1 dependency)".to_owned(),
        count => format!(" (+ {count} dependencies)"),
    }
}

/// `formatReverseDependentsSuffix` (`dependencyResolver.ts:300-305`): the
/// uninstall/disable confirmation's ` — warning: required by A, B` tail. The
/// em dash is legacy's CLI spelling, not the middot used in the UI banner.
pub fn reverse_dependents_suffix(dependents: &[String]) -> String {
    if dependents.is_empty() {
        return String::new();
    }
    format!(" \u{2014} warning: required by {}", dependents.join(", "))
}

// ===========================================================================
// plugin directory resolution — src/utils/plugins/pluginDirectories.ts
// ===========================================================================

/// `PLUGINS_DIR` (`pluginDirectories.ts:22`).
pub const PLUGINS_DIR_NAME: &str = "plugins";
/// `COWORK_PLUGINS_DIR` (`pluginDirectories.ts:23`).
pub const COWORK_PLUGINS_DIR_NAME: &str = "cowork_plugins";
/// `CLAUDE_CODE_PLUGIN_CACHE_DIR` — full override of the plugins base dir
/// (`pluginDirectories.ts:58`).
pub const PLUGIN_CACHE_DIR_ENV: &str = "CLAUDE_CODE_PLUGIN_CACHE_DIR";
/// `CLAUDE_CODE_USE_COWORK_PLUGINS` — env fallback for the `--cowork` flag
/// (`pluginDirectories.ts:40`).
pub const USE_COWORK_PLUGINS_ENV: &str = "CLAUDE_CODE_USE_COWORK_PLUGINS";
/// `CLAUDE_CODE_PLUGIN_SEED_DIR` — read-only seed layers
/// (`pluginDirectories.ts:87`).
pub const PLUGIN_SEED_DIR_ENV: &str = "CLAUDE_CODE_PLUGIN_SEED_DIR";
/// `CLAUDE_CODE_PLUGIN_USE_ZIP_CACHE` — cache stored as `.zip` files, which
/// disables directory-shaped orphan GC (`zipCache.ts` `isPluginZipCacheEnabled`).
pub const PLUGIN_ZIP_CACHE_ENV: &str = "CLAUDE_CODE_PLUGIN_USE_ZIP_CACHE";
/// Sub-directory under the plugins dir holding version-scoped caches
/// (`pluginLoader.ts:126-128`), needed by orphan cleanup.
pub const PLUGIN_CACHE_SUBDIR: &str = "cache";
/// Sub-directory holding the persistent per-plugin data dirs
/// (`pluginDirectories.ts:99`).
pub const PLUGIN_DATA_SUBDIR: &str = "data";

/// `isEnvTruthy` on a raw value (`envUtils.ts`): trim + lowercase, then one of
/// `1|true|yes|on`. An unset or empty value is false.
fn env_truthy(value: Option<&str>) -> bool {
    matches!(
        value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// The environment-and-session inputs the legacy directory helpers read
/// implicitly, gathered so every path decision is testable and explicit:
/// `--cowork` session state (`bootstrap/state.ts:1260`), the four
/// `CLAUDE_CODE_PLUGIN*` variables, and the OS home used by `expandTilde`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginDirEnv {
    /// `getUseCoworkPlugins()` — set by the `--cowork` CLI flag.
    pub use_cowork_plugins: bool,
    /// `process.env.CLAUDE_CODE_PLUGIN_CACHE_DIR`.
    pub cache_dir_override: Option<String>,
    /// `process.env.CLAUDE_CODE_USE_COWORK_PLUGINS`.
    pub use_cowork_env: Option<String>,
    /// `process.env.CLAUDE_CODE_PLUGIN_SEED_DIR`.
    pub seed_dir: Option<String>,
    /// `process.env.CLAUDE_CODE_PLUGIN_USE_ZIP_CACHE`.
    pub zip_cache: Option<String>,
    /// `os.homedir()` — `None` when the platform cannot name a home directory.
    pub home: Option<PathBuf>,
}

/// `path.delimiter` — `;` on Windows (`pluginDirectories.ts:88`); this port has
/// no non-Windows target.
pub const PATH_DELIMITER: char = ';';

impl PluginDirEnv {
    /// `expandTilde` (`pathValidation.ts:80-89`): only a bare `~`, a `~/`
    /// prefix, and (on Windows) a `~\` prefix expand; everything else is
    /// returned verbatim.
    ///
    /// Legacy is `homedir() + path.slice(1)` — string concatenation. The
    /// leading separator of the remainder has to be stripped before joining,
    /// because `PathBuf::push` treats a path that starts with a separator as
    /// rooted and would replace the home directory instead of extending it.
    pub fn expand_tilde(&self, path: &str) -> Option<PathBuf> {
        let windows_prefix = path.starts_with("~\\");
        if path == "~" || path.starts_with("~/") || windows_prefix {
            let home = self.home.as_ref()?;
            let remainder = path[1..].trim_start_matches(['/', '\\']);
            if remainder.is_empty() {
                return Some(home.clone());
            }
            let mut expanded = home.clone();
            expanded.push(remainder);
            return Some(expanded);
        }
        Some(PathBuf::from(path))
    }

    /// Read the live process environment. The `--cowork` session flag defaults
    /// to false because the Rust CLI has no such flag yet; use
    /// [`PluginDirEnv::from_env_with_cowork`] once one exists.
    pub fn from_env() -> Self {
        Self::from_env_with_cowork(false)
    }

    /// Read the live process environment with an explicit `--cowork` state.
    pub fn from_env_with_cowork(use_cowork_plugins: bool) -> Self {
        let read = |name: &str| {
            std::env::var_os(name)
                .map(|value| value.to_string_lossy().into_owned())
                .filter(|value| !value.is_empty())
        };
        Self {
            use_cowork_plugins,
            cache_dir_override: read(PLUGIN_CACHE_DIR_ENV),
            use_cowork_env: read(USE_COWORK_PLUGINS_ENV),
            seed_dir: read(PLUGIN_SEED_DIR_ENV),
            zip_cache: read(PLUGIN_ZIP_CACHE_ENV),
            home: crate::config::home_dir(),
        }
    }

    /// `getPluginsDirectoryName` (`pluginDirectories.ts:34-44`). Priority is
    /// session flag, then environment variable, then `plugins`.
    pub fn directory_name(&self) -> &'static str {
        if self.use_cowork_plugins {
            return COWORK_PLUGINS_DIR_NAME;
        }
        if env_truthy(self.use_cowork_env.as_deref()) {
            return COWORK_PLUGINS_DIR_NAME;
        }
        PLUGINS_DIR_NAME
    }

    /// `getPluginsDirectory` (`pluginDirectories.ts:53-63`), fallible form.
    ///
    /// `config_root` is the caller's config home (`~/.codeness` for the Rust
    /// CLI — the legacy `~/.doge` is never adopted automatically). A
    /// `CLAUDE_CODE_PLUGIN_CACHE_DIR` override replaces the whole path, so the
    /// cowork/`config_root` choice stops mattering while it is set, exactly as
    /// in legacy. Tilde expansion is applied because the override may arrive
    /// through a settings `env` block, where no shell expanded it (gh-30794).
    pub fn try_plugins_directory(&self, config_root: &Path) -> Result<PathBuf> {
        if let Some(raw) = self.cache_dir_override.as_deref() {
            return self.expand_tilde(raw).with_context(|| {
                format!(
                    "cannot expand ~ in {PLUGIN_CACHE_DIR_ENV}; no home directory is available: {raw}"
                )
            });
        }
        Ok(config_root.join(self.directory_name()))
    }

    /// `getPluginsDirectory`, infallible form used by the path helpers below.
    ///
    /// Only differs from [`PluginDirEnv::try_plugins_directory`] in the case
    /// legacy cannot reach (`~` in the override with no OS home): the value is
    /// passed through unexpanded and the caller's next filesystem operation
    /// reports the real error, instead of this function inventing a path.
    pub fn plugins_directory(&self, config_root: &Path) -> PathBuf {
        self.try_plugins_directory(config_root)
            .unwrap_or_else(|_| PathBuf::from(self.cache_dir_override.clone().unwrap_or_default()))
    }

    /// `getPluginSeedDirs` (`pluginDirectories.ts:85-90`): split on the
    /// platform delimiter, drop empty segments, expand `~` in each. Unset
    /// yields an empty list. A segment with `~` that cannot be expanded is
    /// dropped rather than passed through, because a seed layer that does not
    /// resolve would otherwise be treated as a cache miss forever.
    pub fn seed_dirs(&self) -> Vec<PathBuf> {
        let Some(raw) = self.seed_dir.as_deref() else {
            return Vec::new();
        };
        raw.split(PATH_DELIMITER)
            .filter(|segment| !segment.is_empty())
            .filter_map(|segment| self.expand_tilde(segment))
            .collect()
    }

    /// `isPluginZipCacheEnabled` (`zipCache.ts`).
    pub fn zip_cache_enabled(&self) -> bool {
        env_truthy(self.zip_cache.as_deref())
    }

    /// `getPluginCachePath` (`pluginLoader.ts:126-128`) for this environment.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn cache_path(&self, config_root: &Path) -> PathBuf {
        self.plugins_directory(config_root)
            .join(PLUGIN_CACHE_SUBDIR)
    }

    /// `pluginDataDirPath` (`pluginDirectories.ts:98-100`) for this
    /// environment. Pure — creates nothing.
    pub fn plugin_data_dir_path(&self, config_root: &Path, plugin_id: &str) -> PathBuf {
        plugin_data_dir_path(&self.plugins_directory(config_root), plugin_id)
    }
}

/// `getPluginsDirectory()` on the live environment, where `config_root` is the
/// caller's config home.
pub fn plugins_directory_from_env(config_root: &Path) -> PathBuf {
    PluginDirEnv::from_env().plugins_directory(config_root)
}

/// `getPluginSeedDirs()` on the live environment.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plugin_seed_dirs() -> Vec<PathBuf> {
    PluginDirEnv::from_env().seed_dirs()
}

/// `pluginDataDirPath` (`pluginDirectories.ts:98-100`) under an explicit
/// plugins directory. Pure path, no `mkdir` — for display, e.g. the uninstall
/// confirmation prompt.
pub fn plugin_data_dir_path(plugins_dir: &Path, plugin_id: &str) -> PathBuf {
    plugins_dir
        .join(PLUGIN_DATA_SUBDIR)
        .join(sanitize_plugin_id(plugin_id))
}

/// `sanitizePluginId` (`pluginDirectories.ts:92-95`): the same character class
/// as the install-cache sanitizer in `pluginLoader.ts` — every character that
/// is not ASCII alphanumeric, `-` or `_` becomes `-`.
///
/// Like [`sanitize_cache_component`] this follows the legacy regex's UTF-16
/// code-unit semantics, so an astral character yields two dashes. Probe:
/// `pluginDataDirPath('a😀b')` → `a--b`, `pluginDataDirPath('héllo@tools')` →
/// `h-llo-tools`, `pluginDataDirPath('a🇦🇧b')` → `a----b`.
pub fn sanitize_plugin_id(plugin_id: &str) -> String {
    plugin_id
        .encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(ascii) if ascii.is_ascii_alphanumeric() || matches!(ascii, b'-' | b'_') => {
                ascii as char
            }
            _ => '-',
        })
        .collect()
}

/// `getPluginDataDir` (`pluginDirectories.ts:119-123`): the persistent
/// per-plugin data directory exposed to plugins as `${CLAUDE_PLUGIN_DATA}`.
/// Unlike the version-scoped cache it survives plugin updates and is only
/// removed on a last-scope uninstall. Legacy creates the directory on call, so
/// a failure is a real error here rather than a silent skip.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_plugin_data_dir(plugins_dir: &Path, plugin_id: &str) -> Result<PathBuf> {
    let dir = plugin_data_dir_path(plugins_dir, plugin_id);
    fs::create_dir_all(&dir)
        .with_context(|| format!("could not create plugin data directory {}", dir.display()))?;
    Ok(dir)
}

/// Size of one plugin's data directory for the uninstall confirmation prompt
/// (`pluginDirectories.ts:130-160`). `None` means absent or empty so the caller
/// can skip the prompt entirely.
///
/// Recursive walk, not a hot path. Per-entry `stat` failures (a broken symlink,
/// a raced delete) are skipped without abandoning the walk — legacy added that
/// guard because otherwise one broken link made the whole size lookup fail and
/// the data got deleted without a prompt.
pub fn get_plugin_data_dir_size(
    plugins_dir: &Path,
    plugin_id: &str,
) -> Result<Option<(u64, String)>> {
    let dir = plugin_data_dir_path(plugins_dir, plugin_id);
    let mut bytes = 0u64;
    if let Err(error) = walk_dir_size(&dir, &mut bytes) {
        if is_fs_inaccessible(&error) {
            return Ok(None);
        }
        return Err(error)
            .with_context(|| format!("could not measure plugin data dir {}", dir.display()));
    }
    if bytes == 0 {
        return Ok(None);
    }
    Ok(Some((bytes, crate::mcp::format_file_size(bytes as usize))))
}

fn walk_dir_size(path: &Path, bytes: &mut u64) -> std::io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let full = entry.path();
        if entry.file_type()?.is_dir() {
            walk_dir_size(&full, bytes)?;
            continue;
        }
        // Per-entry catch: a broken symlink makes stat() throw ENOENT.
        // Without this, one broken link bubbles to the outer catch, the size
        // comes back null, the prompt is skipped, and the data is deleted.
        if let Ok(metadata) = fs::metadata(&full) {
            *bytes += metadata.len();
        }
    }
    Ok(())
}

/// `isFsInaccessible` (`errors.ts:186-195`): `ENOENT`, `EACCES`, `EPERM`,
/// `ENOTDIR`, `ELOOP`. The first three map onto `ErrorKind` on every platform;
/// `EPERM` and `ELOOP` arrive as `Uncategorized` on unix, so their raw codes are
/// the backstop. Anything else propagates, as legacy's `throw e` does.
fn is_fs_inaccessible(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::NotADirectory
    ) {
        return true;
    }
    // EPERM = 1 on unix and Windows; ELOOP = 40 (Linux) / 62 (macOS, FreeBSD).
    matches!(error.raw_os_error(), Some(1) | Some(40) | Some(62))
}

/// `deletePluginDataDir` (`pluginDirectories.ts:168-178`): best-effort cleanup
/// on last-scope uninstall. Legacy logs a warning and never throws, because the
/// uninstall itself already succeeded — so the failure text is *returned* to the
/// caller for display rather than swallowed here. `None` means deleted (or
/// nothing to delete); `Some(message)` is the legacy warn line.
pub fn delete_plugin_data_dir(plugins_dir: &Path, plugin_id: &str) -> Option<String> {
    let dir = plugin_data_dir_path(plugins_dir, plugin_id);
    match remove_tree(&dir) {
        Ok(()) => None,
        Err(error) => Some(format!(
            "Failed to delete plugin data dir {}: {}",
            dir.display(),
            error
        )),
    }
}

/// `rm(path, { recursive: true, force: true })` — a missing path is success.
///
/// Node's `rm` with `recursive` also unlinks a plain file, and two callers
/// depend on that: the `{name}.json` cache entry of a `url` marketplace is a
/// file, and `materialize_marketplace_source` clears that entry before the
/// atomic rename. Treating a file as a removal failure would have made a second
/// materialization of the same `url` marketplace impossible.
fn remove_tree(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(directory_error) => {
            // Not a directory (or a directory we could not recurse into): try
            // the file removal `rm` would have performed. If that also fails the
            // caller gets the original directory error, which names the path.
            match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(directory_error)
                    .with_context(|| format!("could not remove {}", path.display())),
            }
        }
    }
}

// ===========================================================================
// orphaned version lifecycle — src/utils/plugins/cacheUtils.ts
// ===========================================================================

/// `ORPHANED_AT_FILENAME` (`cacheUtils.ts:23`).
pub const ORPHANED_AT_FILENAME: &str = ".orphaned_at";
/// `CLEANUP_AGE_MS` (`cacheUtils.ts:24`) — 7 days, in milliseconds.
pub const CLEANUP_AGE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// `getOrphanedAtPath` (`cacheUtils.ts:118-120`).
pub fn orphaned_at_path(version_path: &Path) -> PathBuf {
    version_path.join(ORPHANED_AT_FILENAME)
}

/// Milliseconds since the Unix epoch, matching the resolution of
/// `Date.now()` (`cacheUtils.ts:60`, `cacheUtils.ts:87`).
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// `markPluginVersionOrphaned` (`cacheUtils.ts:56-64`). Called when a plugin is
/// uninstalled or updated to a new version. Writes the current millisecond
/// timestamp as the file body, but note that age is judged from the marker's
/// *mtime*, not its content (`cacheUtils.ts:157`). Legacy swallows a failed
/// write into a debug log line; that line is returned so the caller can surface
/// it instead of reporting a silent success.
pub fn mark_plugin_version_orphaned(version_path: &Path, now_ms: u64) -> Option<String> {
    match fs::write(orphaned_at_path(version_path), now_ms.to_string()) {
        Ok(()) => None,
        Err(error) => Some(format!(
            "Failed to write .orphaned_at: {}: {}",
            version_path.display(),
            error
        )),
    }
}

/// `markPluginVersionOrphaned` at the current time.
pub fn mark_plugin_version_orphaned_now(version_path: &Path) -> Option<String> {
    mark_plugin_version_orphaned(version_path, now_millis())
}

/// `processOrphanedPluginVersion` (`cacheUtils.ts:149-177`).
fn process_orphaned_plugin_version(
    version_path: &Path,
    now_ms: u64,
    notes: &mut Vec<String>,
    stamped: &mut Vec<PathBuf>,
    deleted: &mut Vec<PathBuf>,
) {
    let marker = orphaned_at_path(version_path);
    let orphaned_at = match fs::metadata(&marker) {
        Ok(metadata) => match metadata.modified() {
            Ok(time) => match time.duration_since(std::time::UNIX_EPOCH) {
                Ok(elapsed) => elapsed.as_millis() as u64,
                Err(_) => {
                    // Pre-epoch mtime. Legacy computes `now - mtimeMs` with a
                    // negative marker age, which always exceeds the 7-day
                    // window, so it deletes; 0 reproduces that outcome exactly
                    // instead of skipping silently.
                    0
                }
            },
            Err(error) => {
                notes.push(format!(
                    "Failed to stat orphaned marker: {}: {}",
                    version_path.display(),
                    error
                ));
                return;
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // No marker: stamp one (handles old versions and manual edits) and
            // leave the directory for a later sweep.
            if let Some(note) = mark_plugin_version_orphaned(version_path, now_ms) {
                notes.push(note);
            }
            stamped.push(version_path.to_path_buf());
            return;
        }
        Err(error) => {
            notes.push(format!(
                "Failed to stat orphaned marker: {}: {}",
                version_path.display(),
                error
            ));
            return;
        }
    };

    if now_ms.saturating_sub(orphaned_at) > CLEANUP_AGE_MS {
        match remove_tree(version_path) {
            Ok(()) => deleted.push(version_path.to_path_buf()),
            Err(error) => notes.push(format!(
                "Failed to delete orphaned version: {}: {}",
                version_path.display(),
                error
            )),
        }
    }
}

/// `readSubdirs` (`cacheUtils.ts:189-196`): directory names only, in
/// `readdir` order; every failure (missing, unreadable, not a directory)
/// yields an empty list, exactly as legacy's blanket `catch`.
fn read_subdirs(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect()
}

/// `removeIfEmpty` (`cacheUtils.ts:179-187`). "Empty" means *no
/// subdirectories*, so a directory holding only loose files (including a
/// leftover `.orphaned_at`) is still removed — that is legacy behavior, and it
/// is why zip-cache mode has to skip the whole sweep.
fn remove_if_empty(dir: &Path, notes: &mut Vec<String>) -> bool {
    if !read_subdirs(dir).is_empty() {
        return false;
    }
    match remove_tree(dir) {
        Ok(()) => true,
        Err(error) => {
            notes.push(format!(
                "Failed to remove empty dir: {}: {}",
                dir.display(),
                error
            ));
            false
        }
    }
}

/// What one orphan sweep did. Legacy returns nothing and logs; the report is
/// the Rust-side equivalent so a caller can print it and a test can assert it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrphanCleanupReport {
    /// True when the sweep returned early because the cache holds `.zip` files
    /// instead of directories (`cacheUtils.ts:78-80`).
    pub skipped_zip_cache: bool,
    /// True when `installed_plugins.json` could not be read, so both passes
    /// were abandoned (`cacheUtils.ts:83`).
    pub skipped_no_installed_state: bool,
    /// Markers deleted from installed versions (Pass 1).
    pub unmarked: Vec<PathBuf>,
    /// Orphans that had no marker and were stamped this run (Pass 2).
    pub stamped: Vec<PathBuf>,
    /// Orphans older than [`CLEANUP_AGE_MS`] and deleted (Pass 2).
    pub deleted: Vec<PathBuf>,
    /// Empty plugin/marketplace directories removed.
    pub removed_empty_dirs: Vec<PathBuf>,
    /// Debug/warning lines legacy would have logged.
    pub notes: Vec<String>,
}

/// `cleanupOrphanedPluginVersionsInBackground` (`cacheUtils.ts:74-116`),
/// parameterised so the clock and the on-disk state are testable.
///
/// Pass 1 removes `.orphaned_at` from every installed version path (a plugin
/// reinstalled after being orphaned must not keep its stale marker).
/// Pass 2 walks `cache/<marketplace>/<plugin>/<version>`; anything not in the
/// installed set gets a marker if it has none, and is deleted once that marker
/// is more than 7 days old. Afterwards, plugin and marketplace directories with
/// no remaining version subdirectories are removed.
///
/// The whole body is guarded, matching legacy's outer `try`/`catch`
/// (`cacheUtils.ts:113-115`): failures become [`OrphanCleanupReport::notes`]
/// rather than an error, because this runs detached from startup.
pub fn cleanup_orphaned_plugin_versions(
    env: &PluginDirEnv,
    config_root: &Path,
    installed: &InstalledPlugins,
    now_ms: u64,
) -> OrphanCleanupReport {
    let mut report = OrphanCleanupReport::default();
    if env.zip_cache_enabled() {
        report.skipped_zip_cache = true;
        return report;
    }
    let plugins_dir = match env.try_plugins_directory(config_root) {
        Ok(dir) => dir,
        Err(error) => {
            report
                .notes
                .push(format!("Plugin cache cleanup failed: {error}"));
            return report;
        }
    };
    let cache_path = plugins_dir.join(PLUGIN_CACHE_SUBDIR);
    let installed_versions: BTreeSet<PathBuf> = installed
        .plugins
        .values()
        .flatten()
        .map(|entry| entry.install_path.clone())
        .collect();

    // Pass 1: drop stale markers from installed versions.
    for path in &installed_versions {
        let marker = orphaned_at_path(path);
        match fs::remove_file(&marker) {
            Ok(()) => report.unmarked.push(path.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => report.notes.push(format!(
                "Failed to remove .orphaned_at: {}: {}",
                path.display(),
                error
            )),
        }
    }

    // Pass 2: every cached version that is not installed is an orphan.
    for marketplace in read_subdirs(&cache_path) {
        let marketplace_path = cache_path.join(&marketplace);
        for plugin in read_subdirs(&marketplace_path) {
            let plugin_path = marketplace_path.join(&plugin);
            for version in read_subdirs(&plugin_path) {
                let version_path = plugin_path.join(&version);
                if installed_versions.contains(&version_path) {
                    continue;
                }
                process_orphaned_plugin_version(
                    &version_path,
                    now_ms,
                    &mut report.notes,
                    &mut report.stamped,
                    &mut report.deleted,
                );
            }
            remove_if_empty(&plugin_path, &mut report.notes);
            if !plugin_path.exists() {
                report.removed_empty_dirs.push(plugin_path);
            }
        }
        remove_if_empty(&marketplace_path, &mut report.notes);
        if !marketplace_path.exists() {
            report.removed_empty_dirs.push(marketplace_path);
        }
    }
    report
}
/// `cleanupOrphanedPluginVersionsInBackground()` on the live environment:
/// reads `installed_plugins.json` the way `getInstalledVersionPaths`
/// (`cacheUtils.ts:133-147`) does and skips the sweep when that read fails.
pub fn cleanup_orphaned_plugin_versions_from_env(config_root: &Path) -> OrphanCleanupReport {
    cleanup_orphaned_plugin_versions_from_env_at(config_root, now_millis())
}

/// Same, with the clock supplied (tests need a deterministic `now`).
pub fn cleanup_orphaned_plugin_versions_from_env_at(
    config_root: &Path,
    now_ms: u64,
) -> OrphanCleanupReport {
    let env = PluginDirEnv::from_env();
    let installed = match load_installed_plugins(config_root) {
        Ok(installed) => installed,
        Err(error) => {
            let mut report = OrphanCleanupReport::default();
            report.skipped_no_installed_state = true;
            report
                .notes
                .push(format!("Failed to load installed plugins: {error}"));
            return report;
        }
    };
    cleanup_orphaned_plugin_versions(&env, config_root, &installed, now_ms)
}

// ===========================================================================
// cache invalidation orchestration — cacheUtils.ts:26-50
// ===========================================================================

/// `clearAllCaches` (`cacheUtils.ts:44-50`) in the Rust process.
///
/// Legacy fans this out to nine memoized caches across eight modules
/// (`clearPluginCache`, `clearPluginCommandCache`, `clearPluginAgentCache`,
/// `clearPluginHookCache`, `pruneRemovedPluginHooks`, `clearPluginOptionsCache`,
/// `clearPluginOutputStyleCache`, `clearAllOutputStylesCache`,
/// `clearCommandsCache`, `clearAgentDefinitionsCache`, `clearPromptCache`,
/// `resetSentSkillNames`). The Rust CLI has no memoized plugin/command/agent/
/// prompt loader to invalidate — `discover`, `load_plugin_mcp_servers`,
/// `load_plugin_hooks`, `plugin_skills` and `bundled_skill_document` all read
/// from disk on every call — so the only state a legacy cache sweep resets in
/// this binary is the plugin hook set a session is holding. Dropping that
/// here is what makes "uninstalled plugins stop firing immediately"
/// (`cacheUtils.ts:31-38`, gh-36995) observable instead of waiting for a
/// reload. Hooks from newly-enabled plugins are deliberately NOT added: like
/// commands, agents and MCP they wait for `/reload-plugins`.
pub fn clear_plugin_hook_state(hooks: &mut crate::hooks::ProcessHooks) {
    *hooks = crate::hooks::ProcessHooks::new();
}

// ===========================================================================
// plugin activation — cachePluginSettings + loadPluginHooks
// ===========================================================================

/// Process-wide plugin settings base — the twin of legacy's module-level
/// `pluginSettingsBase` written by `setPluginSettingsBase`
/// (`pluginLoader.ts:3281-3283`) and dropped by `clearPluginSettingsBase`
/// (`clearPluginCache`, `pluginLoader.ts:3233-3241`).
///
/// `None` is legacy's `undefined` ("no plugin contributed settings") and is
/// deliberately distinct from an empty record: only a non-empty base busts the
/// session settings cache (`pluginLoader.ts:3284-3294`), which is the startup
/// perf win the legacy comment measures.
fn plugin_settings_base_cell() -> &'static std::sync::Mutex<Option<Value>> {
    static BASE: std::sync::OnceLock<std::sync::Mutex<Option<Value>>> = std::sync::OnceLock::new();
    BASE.get_or_init(|| std::sync::Mutex::new(None))
}

/// `getPluginSettingsBase`: the base layer the settings cascade starts from.
///
/// This is the *only* way a plugin's `settings.agent` becomes effective: the
/// cascade takes the document as the `plugin_base` argument of
/// [`crate::config::load_settings_with_errors`], which merges it before every
/// enabled source — legacy's lowest-priority plugin layer. A caller that passes
/// `None` there while this returns `Some` is exactly the measured gap: the
/// setting is merged and then thrown away.
pub fn plugin_settings_base() -> Option<Value> {
    plugin_settings_base_cell()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// `setPluginSettingsBase` plus the cache bust legacy performs only for a
/// non-empty merged record (`pluginLoader.ts:3281-3294`).
fn set_plugin_settings_base(settings: Option<Value>) {
    let cache_bust = settings
        .as_ref()
        .and_then(Value::as_object)
        .is_some_and(|entries| !entries.is_empty());
    *plugin_settings_base_cell()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
    if cache_bust {
        // A session result that already folded in the old base must not survive
        // the swap. The common case — no plugins, or plugins without settings —
        // deliberately skips this (`pluginLoader.ts:3284-3288`).
        crate::config::reset_settings_cache();
    }
}

/// `clearPluginSettingsBase` (`clearPluginCache`, `pluginLoader.ts:3233-3241`):
/// drop the base so a plugin that was uninstalled stops contributing.
pub fn clear_plugin_settings_base() {
    set_plugin_settings_base(None);
}

/// `cachePluginSettings` (`pluginLoader.ts:3281-3295`, called from
/// `loadAllPlugins` step 3 at `:3203-3204`): merge every loaded plugin's
/// allowlisted settings into the base layer and publish it.
///
/// Legacy merges only `enabledPlugins`; the descriptor slice this takes is the
/// caller's enabled set, so the filter stays at the call site that knows it.
pub fn cache_plugin_settings(descriptors: &[PluginDescriptor]) -> Option<Value> {
    let settings = merge_plugin_settings(descriptors);
    set_plugin_settings_base(settings.clone());
    settings
}

/// What one plugin load pass contributes to a session: the discovery report
/// (diagnostics included), the merged settings base, and the hooks the pass
/// contributes.
pub struct PluginPass {
    pub report: DiscoveryReport,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub settings: Option<Value>,
    pub hooks: crate::hooks::ProcessHooks,
}

/// [`load_plugin_hooks`] over a whole plugin set, in discovery order — the loop
/// `loadPluginHooks` runs over `enabled` (`loadPluginHooks.ts:124-136`).
fn plugin_pass_hooks(descriptors: &[PluginDescriptor]) -> Result<crate::hooks::ProcessHooks> {
    let mut hooks = crate::hooks::ProcessHooks::new();
    for descriptor in descriptors {
        hooks.extend(&load_plugin_hooks(descriptor)?);
    }
    Ok(hooks)
}

/// The plugin **load** path: `loadAllPlugins` step 3 (`cachePluginSettings`,
/// `pluginLoader.ts:3203-3204`) followed by `loadPluginHooks`
/// (`loadPluginHooks.ts:91-148`).
///
/// The order is legacy's and it is observable. `cachePluginSettings` runs while
/// `loadAllPlugins` resolves — before any hook is read — so `settings.agent` is
/// already the effective base when the hook set is resolved, and the published
/// base is what the session settings cascade reads next. Publishing first is
/// also why a hook failure here leaves the base set: legacy has already cached
/// it by the time `loadPluginHooks` throws.
///
/// A caller adopting this replaces its per-plugin `load_plugin_hooks` loop with
/// one pass and passes [`plugin_settings_base`] as the settings cascade's plugin
/// layer.
pub fn load_plugin_pass(directories: &[PathBuf]) -> Result<PluginPass> {
    let report = discover(directories);
    let settings = cache_plugin_settings(&report.plugins);
    let hooks = plugin_pass_hooks(&report.plugins)?;
    Ok(PluginPass {
        report,
        settings,
        hooks,
    })
}

/// The plugin **reload** path: `clearPluginCache` (`pluginLoader.ts:3225-3243`)
/// then the load pair, with legacy's clear-then-register hook swap
/// (`loadPluginHooks.ts:138-148`).
///
/// `plugin_hooks` must be the plugin half of the session's hook registry — the
/// accumulator a caller feeds plugin hooks into, not the merged settings-hooks
/// registry. That is what makes [`clear_plugin_hook_state`] the right clear: it
/// is `clearRegisteredPluginHooks` (`state.ts:1446-1461`) at this granularity,
/// dropping only what plugins registered.
///
/// The clear happens **after** the fresh set is known good, so a plugin whose
/// hooks no longer parse leaves the previous registrations working instead of
/// wiping them — the atomic swap legacy documents at `loadPluginHooks.ts:138-148`
/// (gh-29767: a non-atomic pair silently lost plugin `Stop` hooks). Without this
/// clear, `/reload-plugins` keeps every previously registered plugin hook and
/// re-registers the new set on top, so an uninstalled or edited plugin's hooks
/// fire forever.
///
/// Both halves of the swap are atomic together: the previous base and the
/// previous hook set stay live until [`load_plugin_pass`] succeeds. Legacy only
/// publishes a base once `loadAllPlugins` resolves (`cachePluginSettings`,
/// `pluginLoader.ts:3281-3295`; the cell itself is `settingsCache.ts:66-80`),
/// and a failed reload only feeds `error_count` while the previously applied
/// plugin state stays live (`refresh.ts:147-161`: "a failure doesn't lose the
/// plugin/command/agent data above"; the hook half is
/// `loadPluginHooks.ts:138-148`). An `Err` here is therefore a no-op for the
/// session: it never drops `settings.agent` and never hands a broken pass to a
/// caller that rebuilds state from it.
pub fn reload_plugin_pass(
    directories: &[PathBuf],
    plugin_hooks: &mut crate::hooks::ProcessHooks,
) -> Result<PluginPass> {
    // `clearPluginCache` drops the base first, so a plugin that disappeared or
    // lost its `settings.json` cannot keep contributing `settings.agent`. The
    // base that was live before the sweep is kept aside because
    // `load_plugin_pass` publishes the fresh one *before* it reads a hook — a
    // hook failure would otherwise leave this pass's base live and drop
    // `settings.agent` for the rest of the session.
    let previous_base = plugin_settings_base();
    clear_plugin_settings_base();
    let mut pass = match load_plugin_pass(directories) {
        Ok(pass) => pass,
        Err(error) => {
            set_plugin_settings_base(previous_base);
            return Err(error);
        }
    };
    clear_plugin_hook_state(plugin_hooks);
    plugin_hooks.extend(&pass.hooks);
    pass.hooks = plugin_hooks.clone();
    Ok(pass)
}

// ===========================================================================
// marketplace input parsing — parseMarketplaceInput.ts
// ===========================================================================

/// One recognized marketplace source, mirroring `MarketplaceSourceSchema`'s
/// discriminated union (`schemas.ts:906-976`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum MarketplaceSourceInput {
    /// `{ source: 'git', url, ref? }`
    Git {
        url: String,
        git_ref: Option<String>,
    },
    /// `{ source: 'url', url }` — the `ref` fragment is dropped, as legacy
    /// returns only `urlWithoutFragment` on this arm (`parseMarketplaceInput.ts:103`).
    Url { url: String },
    /// `{ source: 'file', path }`
    File { path: PathBuf },
    /// `{ source: 'directory', path }`
    Directory { path: PathBuf },
    /// `{ source: 'github', repo, ref? }`
    Github {
        repo: String,
        git_ref: Option<String>,
    },
}

/// The three-way result legacy encodes as `MarketplaceSource | { error } |
/// null`: an unrecognized input is [`None`] from
/// [`parse_marketplace_input`], a recognized-but-invalid local path is
/// [`MarketplaceInput::Error`], and a usable source is
/// [`MarketplaceInput::Source`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum MarketplaceInput {
    Source(MarketplaceSourceInput),
    Error(String),
}

/// Port of `parseMarketplaceInput` (`parseMarketplaceInput.ts:36-172`).
///
/// Order matters and is preserved verbatim: git-SSH shape, HTTP(S) URLs,
/// Windows-aware local paths, then `owner/repo` shorthand. `None` means
/// "format unrecognized" (legacy's `null`), which is deliberately distinct
/// from [`MarketplaceInput::Error`] — only the local-path arm stats the
/// filesystem and can produce an error message.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_marketplace_input(input: &str) -> Option<MarketplaceInput> {
    let trimmed = input.trim();
    if let Some((url, git_ref)) = ssh_marketplace_source(trimmed) {
        return Some(MarketplaceInput::Source(MarketplaceSourceInput::Git {
            url,
            git_ref,
        }));
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Some(url_marketplace_source(trimmed));
    }
    let windows_path = trimmed.starts_with(".\\") || trimmed.starts_with("..\\") || {
        let bytes = trimmed.as_bytes();
        bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\')
    };
    if trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with('/')
        || trimmed.starts_with('~')
        || windows_path
    {
        return Some(local_marketplace_source(trimmed));
    }
    if trimmed.contains('/') && !trimmed.starts_with('@') {
        if trimmed.contains(':') {
            return None;
        }
        let split = trimmed.find(['#', '@']);
        let (repo, git_ref) = match split {
            Some(index) if index + 1 < trimmed.len() => (
                trimmed[..index].to_owned(),
                Some(trimmed[index + 1..].to_owned()),
            ),
            _ => (trimmed.to_owned(), None),
        };
        return Some(MarketplaceInput::Source(MarketplaceSourceInput::Github {
            repo,
            git_ref,
        }));
    }
    None
}

/// `user@host:path(#ref)?` — any username matching `[a-zA-Z0-9._-]+`
/// (`parseMarketplaceInput.ts:52-65`), which covers GitHub Enterprise
/// certificate identities and self-hosted hosts.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn ssh_marketplace_source(trimmed: &str) -> Option<(String, Option<String>)> {
    let (body, git_ref) = match trimmed.split_once('#') {
        Some((body, reference)) => (body, Some(reference.to_owned())),
        None => (trimmed, None),
    };
    let (user_host, path) = body.split_once(':')?;
    // The path may contain further colons: legacy's `.+` after the first
    // separator matches them (`parseMarketplaceInput.ts:57`).
    if path.is_empty() {
        return None;
    }
    let (user, host) = user_host.split_once('@')?;
    if user.is_empty()
        || host.is_empty()
        || !user
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some((body.to_owned(), git_ref))
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn url_marketplace_source(trimmed: &str) -> MarketplaceInput {
    let (url, git_ref) = match trimmed.split_once('#') {
        Some((url, reference)) => (url, Some(reference.to_owned())),
        None => (trimmed, None),
    };
    // `.git` suffix or Azure DevOps `/_git/` means "clone, do not fetch JSON"
    // (`parseMarketplaceInput.ts:77-89`, gh-31256 / CC-299).
    if url.ends_with(".git") || url.contains("/_git/") {
        return MarketplaceInput::Source(MarketplaceSourceInput::Git {
            url: url.to_owned(),
            git_ref,
        });
    }
    let host = url_hostname(url);
    if let Some(host) = host.as_deref()
        && (host == "github.com" || host == "www.github.com")
        && let Some(repo) = github_repo_from_url(url)
    {
        // `URL` lowercases the hostname, so the comparison is case-sensitive
        // after parsing; the path itself is not case-folded.
        debug_assert!(!repo.is_empty());
        let git_url = if url.ends_with(".git") {
            url.to_owned()
        } else {
            format!("{url}.git")
        };
        return MarketplaceInput::Source(MarketplaceSourceInput::Git {
            url: git_url,
            git_ref,
        });
    }
    MarketplaceInput::Source(MarketplaceSourceInput::Url {
        url: url.to_owned(),
    })
}

/// `new URL(url).hostname`: authority with userinfo and port removed,
/// lowercased (WHATWG URL property).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn url_hostname(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host_port.split(':').next()?;
    if host.is_empty() {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

/// `url.pathname.match(/^\/([^/]+\/[^/]+?)(\/|\.git|$)/)` — the first two path
/// segments, with a `.git` suffix stripped off the second.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn github_repo_from_url(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let slash = rest.find('/')?;
    let path = &rest[slash..];
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let mut segments = path.trim_start_matches('/').split('/');
    let owner = segments.next().filter(|segment| !segment.is_empty())?;
    let repo = segments.next().filter(|segment| !segment.is_empty())?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if repo.is_empty() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn local_marketplace_source(trimmed: &str) -> MarketplaceInput {
    let expanded = if let Some(rest) = trimmed.strip_prefix('~') {
        match crate::config::home_dir() {
            Some(home) => format!("{}{rest}", home.to_string_lossy()),
            None => trimmed.to_owned(),
        }
    } else {
        trimmed.to_owned()
    };
    let path = resolve_lexical(Path::new(&expanded));
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) => {
            // `isENOENT` is the only code with a dedicated message; every other
            // failure keeps the path and the OS error (legacy appends the
            // errno code, which Rust does not expose portably).
            let message = if error.kind() == std::io::ErrorKind::NotFound {
                format!("Path does not exist: {}", path.display())
            } else {
                format!("Cannot access path: {} ({error})", path.display())
            };
            return MarketplaceInput::Error(message);
        }
    };
    if metadata.is_file() {
        if path.to_string_lossy().ends_with(".json") {
            MarketplaceInput::Source(MarketplaceSourceInput::File { path })
        } else {
            MarketplaceInput::Error(format!(
                "File path must point to a .json file (marketplace.json), but got: {}",
                path.display()
            ))
        }
    } else if metadata.is_dir() {
        MarketplaceInput::Source(MarketplaceSourceInput::Directory { path })
    } else {
        MarketplaceInput::Error(format!(
            "Path is neither a file nor a directory: {}",
            path.display()
        ))
    }
}

/// `path.resolve` without filesystem access: make absolute against the cwd,
/// then fold `.` and `..` lexically (symlinks are not resolved, matching
/// Node's `resolve`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn resolve_lexical(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

// ===========================================================================
// plugin versioning paths — pluginVersioning.ts
// ===========================================================================

/// `getVersionFromPath` (`pluginVersioning.ts:116-143`): `.../plugins/cache/
/// {marketplace}/{plugin}/{version}` → `{version}`.
///
/// The split is on `/` verbatim, exactly like legacy's
/// `installPath.split('/')`. That is observable on Windows: a path stored with
/// backslashes has no `plugins/cache` pair to find and returns `None`, which is
/// what the TypeScript returns for the same input. Legacy exports this helper
/// with no in-tree consumer; the twin exists so a future Windows caller cannot
/// silently disagree with the reference implementation.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_version_from_path(install_path: &Path) -> Option<String> {
    let text = install_path.to_string_lossy();
    let parts = text
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let cache_index = parts
        .windows(2)
        .position(|pair| pair[0] == "plugins" && pair[1] == "cache")?
        + 1;
    let after_cache = &parts[cache_index + 1..];
    if after_cache.len() < 3 {
        return None;
    }
    let version = after_cache[2];
    (!version.is_empty()).then(|| version.to_owned())
}

/// `isVersionedPath` (`pluginVersioning.ts:150-152`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_versioned_path(path: &Path) -> bool {
    get_version_from_path(path).is_some()
}

// ===========================================================================
// plugin lifecycle policy — pluginPolicy.ts / managedPlugins.ts /
// pluginBlocklist.ts
// ===========================================================================

/// `isPluginBlockedByPolicy` (`pluginPolicy.ts:17-20`): a managed-settings
/// `enabledPlugins[pluginId] === false` blocks install and enable at every
/// scope. `policy_settings` is the document
/// `getSettingsForSource('policySettings')` returns.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_plugin_blocked_by_policy(policy_settings: Option<&Value>, plugin_id: &str) -> bool {
    policy_settings
        .and_then(|settings| settings.get("enabledPlugins"))
        .and_then(Value::as_object)
        .and_then(|enabled| enabled.get(plugin_id))
        .is_some_and(|value| value.as_bool() == Some(false))
}

/// [`is_plugin_blocked_by_policy`] against the live policy chain
/// (`config.rs::settings_for_source` for `policySettings`, first source wins).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_plugin_blocked_by_policy_in(
    paths: &crate::config::SettingsPaths,
    plugin_id: &str,
) -> bool {
    let policy = crate::config::settings_for_source(
        paths,
        crate::config::SettingSource::Policy,
        &crate::config::local_policy_sources(paths),
    );
    is_plugin_blocked_by_policy(policy.as_ref(), plugin_id)
}

/// `getManagedPluginNames` (`managedPlugins.ts:8-30`): the plugin *names*
/// (not ids) with a boolean `enabledPlugins` entry in managed settings.
/// `None` when the policy declares no plugin entries at all.
///
/// Only `name@marketplace` boolean keys are protected; array-valued
/// `owner/repo` forms are not (`:19-27`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn managed_plugin_names(policy_settings: Option<&Value>) -> Option<BTreeSet<String>> {
    let enabled = policy_settings?.get("enabledPlugins")?.as_object()?;
    let mut names = BTreeSet::new();
    for (plugin_id, value) in enabled {
        if !value.is_boolean() || !plugin_id.contains('@') {
            continue;
        }
        if let Some(name) = plugin_id.split('@').next().filter(|name| !name.is_empty()) {
            names.insert(name.to_owned());
        }
    }
    (!names.is_empty()).then_some(names)
}

/// `detectDelistedPlugins` (`pluginBlocklist.ts:34-51`): installed ids from
/// `marketplace_name` that the marketplace manifest no longer lists.
///
/// Legacy iterates the `installedPlugins.plugins` object in insertion order;
/// [`InstalledPlugins`] keeps a `BTreeMap`, so the result is ordered by id.
/// Callers consume the set, not the order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn detect_delisted_plugins(
    installed: &InstalledPlugins,
    manifest: &MarketplaceManifest,
    marketplace_name: &str,
) -> Vec<String> {
    let listed = manifest
        .plugins
        .iter()
        .map(|plugin| plugin.name.as_str())
        .collect::<BTreeSet<_>>();
    let suffix = format!("@{marketplace_name}");
    let mut delisted = Vec::new();
    for plugin_id in installed.plugins.keys() {
        let Some(plugin_name) = plugin_id.strip_suffix(&suffix) else {
            continue;
        };
        if !listed.contains(plugin_name) {
            delisted.push(plugin_id.clone());
        }
    }
    delisted
}

// ===========================================================================
// git availability — gitAvailability.ts
// ===========================================================================

/// Process-wide memo for [`check_git_available`], the twin of legacy's
/// `memoize`d `checkGitAvailable` (`gitAvailability.ts:43-45`). `None` means
/// "not probed yet"; `Some(false)` is also what [`mark_git_unavailable`]
/// installs for the rest of the session.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn git_availability_cache() -> &'static std::sync::Mutex<Option<bool>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<bool>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// `checkGitAvailable` (`gitAvailability.ts:43-45`): PATH lookup only, never
/// executes `git`, memoized for the process.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn check_git_available() -> bool {
    let mut cache = git_availability_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(available) = *cache {
        return available;
    }
    let available = command_on_path("git");
    *cache = Some(available);
    available
}

/// `markGitUnavailable` (`gitAvailability.ts:56-58`): force the memoized
/// answer to `false` after an exec-time failure the PATH probe cannot see.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn mark_git_unavailable() {
    *git_availability_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(false);
}

/// `clearGitAvailabilityCache` (`gitAvailability.ts:63-65`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn clear_git_availability_cache() {
    *git_availability_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

// ===========================================================================
// LSP plugin recommendations — lspRecommendation.ts
// ===========================================================================

/// `LspInfo` (`lspRecommendation.ts:46-49`): the extensions and command an
/// inline `lspServers` declaration advertises.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LspPluginLspInfo {
    pub extensions: BTreeSet<String>,
    pub command: String,
}

/// `extractLspInfoFromManifest` (`lspRecommendation.ts:63-109`).
///
/// Only *inline* server records are readable before installation: a string
/// path refers to a file inside the plugin and is skipped, and array entries
/// that are strings are skipped individually (`:79-88`). Extensions are
/// collected from every server record's `extensionToLanguage` keys, lowercased;
/// the command is the first string `command` found. A declaration without both
/// a command and at least one extension yields `None`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn extract_lsp_info_from_manifest(lsp_servers: Option<&Value>) -> Option<LspPluginLspInfo> {
    let lsp_servers = lsp_servers?;
    match lsp_servers {
        Value::String(_) => None,
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_object())
            .find_map(extract_lsp_info_from_server_records),
        Value::Object(records) => extract_lsp_info_from_server_records(records),
        _ => None,
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn extract_lsp_info_from_server_records(
    records: &serde_json::Map<String, Value>,
) -> Option<LspPluginLspInfo> {
    let mut extensions = BTreeSet::new();
    let mut command: Option<String> = None;
    for config in records.values() {
        let Some(config) = config.as_object() else {
            continue;
        };
        if command.is_none()
            && let Some(found) = config.get("command").and_then(Value::as_str)
        {
            command = Some(found.to_owned());
        }
        if let Some(mapping) = config.get("extensionToLanguage").and_then(Value::as_object) {
            for extension in mapping.keys() {
                extensions.insert(extension.to_lowercase());
            }
        }
    }
    let command = command?;
    if extensions.is_empty() {
        return None;
    }
    Some(LspPluginLspInfo {
        extensions,
        command,
    })
}

// ===========================================================================
// plugin fetch telemetry — fetchTelemetry.ts
// ===========================================================================

/// `OFFICIAL_MARKETPLACE_NAME` (`officialMarketplace.ts:17`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_NAME: &str = "claude-plugins-official";

/// The event `logPluginFetch` reports (`fetchTelemetry.ts:92`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PLUGIN_FETCH_EVENT_NAME: &str = "tengu_plugin_remote_fetch";

/// `PluginFetchSource` (`fetchTelemetry.ts:20-26`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum PluginFetchSource {
    InstallCounts,
    MarketplaceClone,
    MarketplacePull,
    MarketplaceUrl,
    PluginClone,
    Mcpb,
}

impl PluginFetchSource {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InstallCounts => "install_counts",
            Self::MarketplaceClone => "marketplace_clone",
            Self::MarketplacePull => "marketplace_pull",
            Self::MarketplaceUrl => "marketplace_url",
            Self::PluginClone => "plugin_clone",
            Self::Mcpb => "mcpb",
        }
    }
}

/// `PluginFetchOutcome` (`fetchTelemetry.ts:28`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum PluginFetchOutcome {
    Success,
    Failure,
    CacheHit,
}

impl PluginFetchOutcome {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::CacheHit => "cache_hit",
        }
    }
}

/// `KNOWN_PUBLIC_HOSTS` (`fetchTelemetry.ts:36-47`): the only hosts reported
/// by name. Everything else is bucketed so internal hostnames never reach
/// telemetry.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const KNOWN_PUBLIC_HOSTS: [&str; 10] = [
    "github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "gist.githubusercontent.com",
    "gitlab.com",
    "bitbucket.org",
    "codeberg.org",
    "dev.azure.com",
    "ssh.dev.azure.com",
    "storage.googleapis.com",
];

/// The scp-style spec arm of `extractHost` (`fetchTelemetry.ts:56-58`):
/// `/^[^@/]+@([^:/]+):/`. The host may itself contain `@` (the regex's
/// character class only excludes `:` and `/`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn scp_host(url_or_spec: &str) -> Option<&str> {
    let (user, rest) = url_or_spec.split_once('@')?;
    if user.is_empty() || user.contains('/') {
        return None;
    }
    let colon = rest.find(':')?;
    let host = &rest[..colon];
    (!host.is_empty() && !host.contains('/')).then_some(host)
}

/// The subset of `new URL(input).hostname` this telemetry needs, spelled
/// without a URL crate: scheme check, authority up to `/`, `?` or `#`, drop
/// userinfo and port, and keep an IPv6 literal's brackets off the host.
/// Inputs Node rejects (local paths, relative specs) yield `None`; that is the
/// legacy `catch { return 'unknown' }` arm.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn fetch_url_hostname(url_or_spec: &str) -> Option<&str> {
    let (scheme, rest) = url_or_spec.split_once("://")?;
    let mut scheme_chars = scheme.chars();
    if !scheme_chars.next()?.is_ascii_alphabetic()
        || !scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() {
        return scheme.eq_ignore_ascii_case("file").then_some("");
    }
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let end = bracketed.find(']')?;
        return Some(&bracketed[..end]);
    }
    Some(host_port.split(':').next().unwrap_or(host_port))
}

/// `extractHost` (`fetchTelemetry.ts:52-69`): a known public host, `other`
/// for a parseable but unlisted host (do not leak private hostnames), or
/// `unknown` for a local path / unparseable spec.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plugin_fetch_host(url_or_spec: &str) -> String {
    let Some(host) = scp_host(url_or_spec).or_else(|| fetch_url_hostname(url_or_spec)) else {
        return "unknown".to_owned();
    };
    let normalized = host.to_lowercase();
    if KNOWN_PUBLIC_HOSTS.contains(&normalized.as_str()) {
        normalized
    } else {
        "other".to_owned()
    }
}

/// `isOfficialRepo` (`fetchTelemetry.ts:76-78`): a substring test, so it is
/// true for both the GitHub repo and any URL path containing it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plugin_fetch_is_official_repo(url_or_spec: &str) -> bool {
    url_or_spec.contains(&format!("anthropics/{OFFICIAL_MARKETPLACE_NAME}"))
}

/// `classifyFetchError` (`fetchTelemetry.ts:107-137`), in the legacy order:
/// DNS before timeout because `gitClone` rewrites DNS failures to include the
/// word "timeout". Matching is case-insensitive substring, like the `/i`
/// regexes it stands in for.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn classify_plugin_fetch_error(error: &str) -> &'static str {
    let message = error.to_lowercase();
    let has_any = |needles: &[&str]| needles.iter().any(|needle| message.contains(needle));
    if has_any(&[
        "enotfound",
        "econnrefused",
        "eai_again",
        "could not resolve host",
        "connection refused",
    ]) {
        return "dns_or_refused";
    }
    if has_any(&["etimedout", "timed out", "timeout"]) {
        return "timeout";
    }
    if has_any(&[
        "econnreset",
        "socket hang up",
        "connection reset by peer",
        "remote end hung up",
    ]) {
        return "conn_reset";
    }
    if has_any(&["403", "401", "authentication", "permission denied"]) {
        return "auth";
    }
    if has_any(&["404", "not found", "repository not found"]) {
        return "not_found";
    }
    if has_any(&["certificate", "ssl", "tls", "unable to get local issuer"]) {
        return "tls";
    }
    if has_any(&["invalid response format", "invalid marketplace schema"]) {
        return "invalid_schema";
    }
    "other"
}

/// `logPluginFetch` (`fetchTelemetry.ts:86-104`): the metadata envelope for
/// [`PLUGIN_FETCH_EVENT_NAME`]. String values are bounded enums or a
/// hostname-only bucket, and `error_kind` is omitted when absent, matching the
/// conditional spread.
///
/// The caller owns the analytics sink: this returns the record to hand to
/// `analytics.rs`, whose `logEvent` twin takes an event name plus metadata.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plugin_fetch_event(
    source: PluginFetchSource,
    url_or_spec: Option<&str>,
    outcome: PluginFetchOutcome,
    duration_ms: f64,
    error_kind: Option<&str>,
) -> Value {
    let mut event = serde_json::Map::new();
    event.insert("source".into(), source.as_str().into());
    event.insert(
        "host".into(),
        url_or_spec
            .map(plugin_fetch_host)
            .unwrap_or_else(|| "unknown".to_owned())
            .into(),
    );
    event.insert(
        "is_official".into(),
        url_or_spec
            .is_some_and(plugin_fetch_is_official_repo)
            .into(),
    );
    event.insert("outcome".into(), outcome.as_str().into());
    event.insert("duration_ms".into(), (duration_ms.round() as i64).into());
    if let Some(error_kind) = error_kind {
        event.insert("error_kind".into(), error_kind.into());
    }
    Value::Object(event)
}

// ===========================================================================
// plugin startup checks and headless install — performStartupChecks.tsx /
// headlessPluginInstall.ts
// ===========================================================================

/// The pure decision `performStartupChecks` (`performStartupChecks.tsx:27-66`)
/// makes before it hands control to the background installer.
///
/// Legacy logs and returns when the directory is not trusted, so nothing is
/// installed; a changed seed registration clears both caches and flips
/// `plugins.needsRefresh` (the updater is a no-op when it is already set);
/// the background install always starts for a trusted directory. The `catch`
/// around the install only logs, so no failure changes this plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct StartupPluginPlan {
    pub install_in_background: bool,
    pub clear_caches: bool,
    pub mark_needs_refresh: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plan_startup_plugin_checks(
    trusted: bool,
    seed_changed: bool,
    needs_refresh: bool,
) -> StartupPluginPlan {
    if !trusted {
        return StartupPluginPlan::default();
    }
    StartupPluginPlan {
        install_in_background: true,
        clear_caches: seed_changed,
        mark_needs_refresh: seed_changed && !needs_refresh,
    }
}

/// `installPluginsForHeadless`'s metrics (`headlessPluginInstall.ts:103-106`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HeadlessInstallMetrics {
    pub marketplaces_installed: usize,
    pub delisted_count: usize,
}

/// The observable result of `installPluginsForHeadless`
/// (`headlessPluginInstall.ts:41-197`): whether callers must refresh plugin
/// state, which caches the function cleared, and the analytics metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HeadlessInstallOutcome {
    pub plugins_changed: bool,
    pub clear_marketplaces_cache: bool,
    pub clear_plugin_cache: bool,
    pub metrics: HeadlessInstallMetrics,
}

/// The headless install decision, with the reconciler and delisting work
/// reduced to their counts.
///
/// At the top, a changed seed registration clears both caches and starts
/// `plugins_changed` at `seed_changed` (`headlessPluginInstall.ts:59-66`).
/// A reconcile with no declared marketplaces is skipped; otherwise
/// `installed + updated` is `marketplaces_installed`, clears both caches and
/// sets `plugins_changed` (`:115-152`). Any newly delisted plugin sets
/// `plugins_changed` and clears the plugin cache (`:172-180`). The trailing
/// `catch` returns `false` with the metrics collected so far; callers reach
/// that arm through [`headless_install_error_outcome`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn headless_install_outcome(
    seed_changed: bool,
    declared_marketplaces: usize,
    installed_marketplaces: usize,
    updated_marketplaces: usize,
    delisted_count: usize,
) -> HeadlessInstallOutcome {
    let mut outcome = HeadlessInstallOutcome {
        plugins_changed: seed_changed,
        clear_marketplaces_cache: seed_changed,
        clear_plugin_cache: seed_changed,
        metrics: HeadlessInstallMetrics::default(),
    };
    if declared_marketplaces > 0 {
        let marketplaces_changed = installed_marketplaces + updated_marketplaces;
        outcome.metrics.marketplaces_installed = marketplaces_changed;
        if marketplaces_changed > 0 {
            outcome.plugins_changed = true;
            outcome.clear_marketplaces_cache = true;
            outcome.clear_plugin_cache = true;
        }
    }
    outcome.metrics.delisted_count = delisted_count;
    if delisted_count > 0 {
        outcome.plugins_changed = true;
        outcome.clear_plugin_cache = true;
    }
    outcome
}

/// `installPluginsForHeadless`'s `catch` arm (`headlessPluginInstall.ts:
/// 191-195`): the function reports `false` and the `finally` still logs the
/// metrics collected before the failure.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn headless_install_error_outcome(metrics: HeadlessInstallMetrics) -> HeadlessInstallOutcome {
    HeadlessInstallOutcome {
        metrics,
        ..HeadlessInstallOutcome::default()
    }
}

// ===========================================================================
// delisting enforcement — pluginBlocklist.ts
// ===========================================================================

/// One plugin `detectAndUninstallDelistedPlugins` would uninstall
/// (`pluginBlocklist.ts:75-139`): the id, and the scopes to remove.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct DelistedPluginAction {
    pub plugin_id: String,
    pub scopes: Vec<PluginScope>,
}

/// `detectAndUninstallDelistedPlugins` (`pluginBlocklist.ts:63-139`) with the
/// marketplace loads, uninstall calls and flag write left to the caller: it
/// returns the uninstalls the loop would perform, in marketplace order and
/// then installed-id order.
///
/// Per marketplace: only `forceRemoveDeletedPlugins` manifests are enforced
/// (`:87`), an id already flagged is skipped (`:95`), and an id with no
/// user-controllable installation is skipped so enterprise-managed installs
/// stay put (`:98-103`). Only `user`/`project`/`local` scopes are removed
/// (`:106-110`). The caller flags each returned id afterwards, which is what
/// makes the next pass skip it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plan_delisted_plugin_uninstalls(
    installed: &InstalledPlugins,
    marketplaces: &[(String, MarketplaceManifest)],
    flagged: &BTreeSet<String>,
) -> Vec<DelistedPluginAction> {
    let mut actions = Vec::new();
    for (marketplace_name, manifest) in marketplaces {
        if !manifest.force_remove_deleted_plugins {
            continue;
        }
        for plugin_id in detect_delisted_plugins(installed, manifest, marketplace_name) {
            if flagged.contains(&plugin_id) {
                continue;
            }
            let Some(installations) = installed.plugins.get(&plugin_id) else {
                continue;
            };
            let user_controllable = |scope: PluginScope| {
                matches!(
                    scope,
                    PluginScope::User | PluginScope::Project | PluginScope::Local
                )
            };
            if !installations
                .iter()
                .any(|installation| user_controllable(installation.scope))
            {
                continue;
            }
            actions.push(DelistedPluginAction {
                plugin_id,
                scopes: installations
                    .iter()
                    .map(|installation| installation.scope)
                    .filter(|scope| user_controllable(*scope))
                    .collect(),
            });
        }
    }
    actions
}

// ===========================================================================
// session-start lifecycle wiring — performStartupChecks.tsx / pluginBlocklist.ts
// / managedPlugins.ts / pluginPolicy.ts
// ===========================================================================

/// The three inputs `performStartupChecks` reads before it starts the
/// background install: the trust dialog (`performStartupChecks.tsx:28`), the
/// seed-registration diff (`:42`) and the `plugins.needsRefresh` flag it only
/// *raises*, never lowers (`:50-59`). They live in AppState and in the trust
/// store, so the caller supplies them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PluginLifecycleInputs {
    pub trusted: bool,
    pub seed_changed: bool,
    pub needs_refresh: bool,
}

/// One run of the startup check: the plan it produced and whether *this* call
/// is the one that ran it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct StartupCheckRun {
    /// [`plan_startup_plugin_checks`]'s outcome — the legacy shape: install in
    /// the background, clear the caches, raise `needsRefresh`.
    pub plan: StartupPluginPlan,
    /// `false` on a repeat call inside one load. The side effects behind the
    /// plan (cache clears, `needsRefresh`) belong to the first run only.
    pub ran: bool,
}

/// `performStartupChecks`'s once-per-load guard. Legacy mounts it from one
/// effect (`REPL.tsx:833`) that has no other trigger, so the check runs once
/// per session start; a second run would re-clear the caches and re-raise
/// `needsRefresh` for no reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PluginStartupGate {
    plan: Option<StartupPluginPlan>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl PluginStartupGate {
    #[must_use]
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    /// Run [`plan_startup_plugin_checks`] at most once per gate (one gate per
    /// load). A repeat call reports the memoized decision with `ran: false`
    /// rather than re-deciding from inputs that may have moved on.
    pub fn run(&mut self, inputs: PluginLifecycleInputs) -> StartupCheckRun {
        if let Some(plan) = self.plan {
            return StartupCheckRun { plan, ran: false };
        }
        let plan =
            plan_startup_plugin_checks(inputs.trusted, inputs.seed_changed, inputs.needs_refresh);
        self.plan = Some(plan);
        StartupCheckRun { plan, ran: true }
    }

    #[must_use]
    pub fn plan(&self) -> Option<StartupPluginPlan> {
        self.plan
    }
}

/// The policy view the load path publishes: the managed plugin *names*
/// (`getManagedPluginNames`, `managedPlugins.ts:8-30` — the argument
/// `main.tsx:286-288` passes to `logPluginsEnabledForSession` /
/// `logPluginLoadErrors`) and the installed ids managed settings force-disable
/// (`isPluginBlockedByPolicy`, `pluginPolicy.ts:17-20`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PluginPolicyReport {
    pub managed_names: Option<BTreeSet<String>>,
    pub blocked: Vec<String>,
}

/// `getSettingsForSource('policySettings')` from the live chain — one reader so
/// the install gate, the enable path and this report cannot drift apart.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn policy_settings_in(paths: &crate::config::SettingsPaths) -> Option<Value> {
    crate::config::settings_for_source(
        paths,
        crate::config::SettingSource::Policy,
        &crate::config::local_policy_sources(paths),
    )
}

/// The managed/policy view of an installed set, from an already-resolved policy
/// document.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plugin_policy_report(
    policy_settings: Option<&Value>,
    installed: &InstalledPlugins,
) -> PluginPolicyReport {
    PluginPolicyReport {
        managed_names: managed_plugin_names(policy_settings),
        blocked: installed
            .plugins
            .keys()
            .filter(|plugin_id| is_plugin_blocked_by_policy(policy_settings, plugin_id))
            .cloned()
            .collect(),
    }
}

/// [`plugin_policy_report`] against the live policy chain.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plugin_policy_report_in(
    paths: &crate::config::SettingsPaths,
    installed: &InstalledPlugins,
) -> PluginPolicyReport {
    plugin_policy_report(policy_settings_in(paths).as_ref(), installed)
}

/// `getMarketplace(name)` for every known marketplace, in name order.
///
/// `detectAndUninstallDelistedPlugins` iterates
/// `loadKnownMarketplacesConfigSafe()` and wraps each marketplace in try/catch,
/// logging and continuing when one cannot be loaded
/// (`pluginBlocklist.ts:72-123`). A marketplace whose manifest will not parse is
/// therefore skipped here too, not surfaced as an error — a corrupt marketplace
/// must not void the whole delisting pass.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn known_marketplace_manifests(config_root: &Path) -> Vec<(String, MarketplaceManifest)> {
    let Ok(known) = read_known_marketplaces(config_root) else {
        return Vec::new();
    };
    let mut manifests = Vec::with_capacity(known.len());
    for (name, marketplace) in known {
        if let Ok(manifest) = load_marketplace_manifest(&marketplace.install_location) {
            manifests.push((name, manifest));
        }
    }
    manifests
}

// ===========================================================================
// official marketplace startup auto-install —
// officialMarketplaceStartupCheck.ts
// ===========================================================================
//
// Legacy runs this fire-and-forget on every REPL start
// (`useOfficialMarketplaceNotification` -> `REPL.tsx:800`): it installs
// Anthropic's official marketplace for new users, records the attempt and its
// failure reason in the global config, and retries temporary failures with
// exponential backoff. Every side effect — env kill-switch, known-marketplace
// store, policy, GCS mirror, git, config write, telemetry — is behind
// [`OfficialMarketplaceStartupHost`], so the state machine is provable offline
// and this module never touches the network by itself.

/// `CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL`
/// (`officialMarketplaceStartupCheck.ts:49`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_AUTOINSTALL_DISABLE_ENV: &str =
    "CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL";

/// `OFFICIAL_MARKETPLACE_SOURCE.repo` (`officialMarketplace.ts:17`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_REPO: &str = "anthropics/claude-plugins-official";

/// The GrowthBook kill switch around the git fallback (`:256`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_GIT_FALLBACK_FEATURE: &str =
    "tengu_plugin_official_mkt_git_fallback";

/// `logEvent` name for every branch (`:174`, `:208`, `:245`, `:278`, `:321`,
/// `:353`, `:375`, `:425`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_INSTALL_EVENT: &str = "tengu_official_marketplace_auto_install";

/// `RETRY_CONFIG.MAX_ATTEMPTS` (`:57`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_RETRY_MAX_ATTEMPTS: u64 = 10;
/// `RETRY_CONFIG.INITIAL_DELAY_MS` (`:58`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_RETRY_INITIAL_DELAY_MS: u64 = 60 * 60 * 1000;
/// `RETRY_CONFIG.BACKOFF_MULTIPLIER` (`:59`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_RETRY_BACKOFF_MULTIPLIER: u64 = 2;
/// `RETRY_CONFIG.MAX_DELAY_MS` (`:60`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_RETRY_MAX_DELAY_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Global-config keys the state machine reads and writes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_ATTEMPTED_KEY: &str = "officialMarketplaceAutoInstallAttempted";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_INSTALLED_KEY: &str = "officialMarketplaceAutoInstalled";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_FAIL_REASON_KEY: &str = "officialMarketplaceAutoInstallFailReason";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_RETRY_COUNT_KEY: &str = "officialMarketplaceAutoInstallRetryCount";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_LAST_ATTEMPT_KEY: &str =
    "officialMarketplaceAutoInstallLastAttemptTime";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const OFFICIAL_MARKETPLACE_NEXT_RETRY_KEY: &str = "officialMarketplaceAutoInstallNextRetryTime";

/// `OFFICIAL_MARKETPLACE_SOURCE` (`officialMarketplace.ts:15-18`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn official_marketplace_source() -> Value {
    serde_json::json!({ "source": "github", "repo": OFFICIAL_MARKETPLACE_REPO })
}

/// `OfficialMarketplaceSkipReason` (`:36-42`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum OfficialMarketplaceSkipReason {
    AlreadyAttempted,
    AlreadyInstalled,
    PolicyBlocked,
    GitUnavailable,
    GcsUnavailable,
    Unknown,
}

impl OfficialMarketplaceSkipReason {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AlreadyAttempted => "already_attempted",
            Self::AlreadyInstalled => "already_installed",
            Self::PolicyBlocked => "policy_blocked",
            Self::GitUnavailable => "git_unavailable",
            Self::GcsUnavailable => "gcs_unavailable",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "already_attempted" => Self::AlreadyAttempted,
            "already_installed" => Self::AlreadyInstalled,
            "policy_blocked" => Self::PolicyBlocked,
            "git_unavailable" => Self::GitUnavailable,
            "gcs_unavailable" => Self::GcsUnavailable,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }
}

/// `OfficialMarketplaceCheckResult` (`:122-131`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct OfficialMarketplaceCheckResult {
    pub installed: bool,
    pub skipped: bool,
    pub reason: Option<OfficialMarketplaceSkipReason>,
    pub config_save_failed: bool,
}

impl OfficialMarketplaceCheckResult {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn skipped(reason: OfficialMarketplaceSkipReason) -> Self {
        Self {
            installed: false,
            skipped: true,
            reason: Some(reason),
            config_save_failed: false,
        }
    }

    fn installed() -> Self {
        Self {
            installed: true,
            skipped: false,
            reason: None,
            config_save_failed: false,
        }
    }
}

/// The debug levels the legacy calls use: plain `logForDebugging`, the
/// `{ level: 'warn' }` variant on the GCS failure and git-fallback messages, and
/// the `{ level: 'error' }` variant on the two save-failure messages and on
/// `Failed to refresh marketplace`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum OfficialMarketplaceLogLevel {
    Debug,
    Warn,
    Error,
}

impl OfficialMarketplaceLogLevel {
    /// The `diagnostics::DebugLogLevel` this maps onto (`debug.ts:18-26`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_diagnostics(self) -> crate::diagnostics::DebugLogLevel {
        match self {
            Self::Debug => crate::diagnostics::DebugLogLevel::Debug,
            Self::Warn => crate::diagnostics::DebugLogLevel::Warn,
            Self::Error => crate::diagnostics::DebugLogLevel::Error,
        }
    }
}

/// One `tengu_official_marketplace_auto_install` payload. Booleans mirror the
/// conditional spread: a key is reported only when legacy sets it to `true`,
/// and `retry_count` only when the branch carries one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct OfficialMarketplaceInstallEvent {
    pub installed: bool,
    pub skipped: bool,
    pub policy_blocked: bool,
    pub via_gcs: bool,
    pub gcs_unavailable: bool,
    pub git_unavailable: bool,
    pub macos_xcrun_shim: bool,
    pub failed: bool,
    pub retry_count: Option<u64>,
}

impl OfficialMarketplaceInstallEvent {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn metadata(self) -> Value {
        let mut event = serde_json::Map::new();
        event.insert("installed".into(), self.installed.into());
        event.insert("skipped".into(), self.skipped.into());
        for (key, value) in [
            ("policy_blocked", self.policy_blocked),
            ("via_gcs", self.via_gcs),
            ("gcs_unavailable", self.gcs_unavailable),
            ("git_unavailable", self.git_unavailable),
            ("macos_xcrun_shim", self.macos_xcrun_shim),
            ("failed", self.failed),
        ] {
            if value {
                event.insert(key.into(), true.into());
            }
        }
        if let Some(retry_count) = self.retry_count {
            event.insert("retry_count".into(), retry_count.into());
        }
        Value::Object(event)
    }
}

/// `calculateNextRetryDelay` (`:66-71`): `min(1h * 2^retryCount, 1 week)`.
///
/// The first retry uses `retryCount = 1` because both callers increment the
/// stored count *before* computing the delay (`:265`, `:293`, `:394`), so the
/// first backoff step is two hours, not one.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn calculate_next_retry_delay(retry_count: u64) -> u64 {
    let exponent = u32::try_from(retry_count).unwrap_or(u32::MAX);
    let multiplier = 1u64.checked_shl(exponent).unwrap_or(u64::MAX);
    OFFICIAL_MARKETPLACE_RETRY_INITIAL_DELAY_MS
        .saturating_mul(multiplier)
        .min(OFFICIAL_MARKETPLACE_RETRY_MAX_DELAY_MS)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn config_bool(config: &Value, key: &str) -> bool {
    config.get(key).and_then(Value::as_bool).unwrap_or(false)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn config_u64(config: &Value, key: &str) -> u64 {
    config.get(key).and_then(Value::as_u64).unwrap_or(0)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn config_set(config: &mut Value, key: &str, value: Value) {
    if let Some(object) = config.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn config_clear(config: &mut Value, key: &str) {
    if let Some(object) = config.as_object_mut() {
        object.remove(key);
    }
}

/// `shouldRetryInstallation` (`:76-117`), in legacy's order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_retry_official_marketplace_install(config: &Value, now_ms: u64) -> bool {
    if !config_bool(config, OFFICIAL_MARKETPLACE_ATTEMPTED_KEY) {
        return true;
    }
    if config_bool(config, OFFICIAL_MARKETPLACE_INSTALLED_KEY) {
        return false;
    }
    let fail_reason = config
        .get(OFFICIAL_MARKETPLACE_FAIL_REASON_KEY)
        .and_then(Value::as_str);
    let retry_count = config_u64(config, OFFICIAL_MARKETPLACE_RETRY_COUNT_KEY);
    let next_retry_time = config
        .get(OFFICIAL_MARKETPLACE_NEXT_RETRY_KEY)
        .and_then(Value::as_u64);
    if retry_count >= OFFICIAL_MARKETPLACE_RETRY_MAX_ATTEMPTS {
        return false;
    }
    if fail_reason == Some("policy_blocked") {
        return false;
    }
    if next_retry_time.is_some_and(|next| now_ms < next) {
        return false;
    }
    matches!(
        fail_reason,
        Some("unknown" | "git_unavailable" | "gcs_unavailable") | None
    )
}

/// The config writes the four recording branches perform. Each mirrors one
/// `saveGlobalConfig(current => ({ ...current, ... }))` object exactly —
/// including the branches that leave the retry metadata untouched.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn record_auto_install_policy_blocked(config: &mut Value) {
    config_set(config, OFFICIAL_MARKETPLACE_ATTEMPTED_KEY, true.into());
    config_set(config, OFFICIAL_MARKETPLACE_INSTALLED_KEY, false.into());
    config_set(
        config,
        OFFICIAL_MARKETPLACE_FAIL_REASON_KEY,
        "policy_blocked".into(),
    );
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn record_auto_install_already_installed(config: &mut Value) {
    config_set(config, OFFICIAL_MARKETPLACE_ATTEMPTED_KEY, true.into());
    config_set(config, OFFICIAL_MARKETPLACE_INSTALLED_KEY, true.into());
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn record_auto_install_success(config: &mut Value) {
    config_set(config, OFFICIAL_MARKETPLACE_ATTEMPTED_KEY, true.into());
    config_set(config, OFFICIAL_MARKETPLACE_INSTALLED_KEY, true.into());
    for key in [
        OFFICIAL_MARKETPLACE_FAIL_REASON_KEY,
        OFFICIAL_MARKETPLACE_RETRY_COUNT_KEY,
        OFFICIAL_MARKETPLACE_LAST_ATTEMPT_KEY,
        OFFICIAL_MARKETPLACE_NEXT_RETRY_KEY,
    ] {
        config_clear(config, key);
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn record_auto_install_retry(
    config: &mut Value,
    fail_reason: &str,
    retry_count: u64,
    now_ms: u64,
    next_retry_ms: u64,
) {
    config_set(config, OFFICIAL_MARKETPLACE_ATTEMPTED_KEY, true.into());
    config_set(config, OFFICIAL_MARKETPLACE_INSTALLED_KEY, false.into());
    config_set(
        config,
        OFFICIAL_MARKETPLACE_FAIL_REASON_KEY,
        fail_reason.into(),
    );
    config_set(
        config,
        OFFICIAL_MARKETPLACE_RETRY_COUNT_KEY,
        retry_count.into(),
    );
    config_set(config, OFFICIAL_MARKETPLACE_LAST_ATTEMPT_KEY, now_ms.into());
    config_set(
        config,
        OFFICIAL_MARKETPLACE_NEXT_RETRY_KEY,
        next_retry_ms.into(),
    );
}

/// Every side effect of the startup check, injected.
///
/// The names follow the legacy call sites so a reader can line each method up
/// with the branch that calls it. `load_known_marketplaces` is called twice on
/// the GCS-success path (`:183`, `:228`), which is why it is a method rather
/// than a value handed to the runner.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait OfficialMarketplaceStartupHost {
    /// `isOfficialMarketplaceAutoInstallDisabled()` — `isEnvTruthy` on
    /// [`OFFICIAL_MARKETPLACE_AUTOINSTALL_DISABLE_ENV`].
    fn auto_install_disabled(&mut self) -> bool;
    /// `loadKnownMarketplacesConfig()`.
    fn load_known_marketplaces(&mut self) -> Result<BTreeMap<String, KnownMarketplace>>;
    /// `saveKnownMarketplacesConfig(known)`.
    fn save_known_marketplaces(
        &mut self,
        marketplaces: &BTreeMap<String, KnownMarketplace>,
    ) -> Result<()>;
    /// `getMarketplacesCacheDir()`.
    fn marketplaces_cache_dir(&mut self) -> PathBuf;
    /// `isSourceAllowedByPolicy(OFFICIAL_MARKETPLACE_SOURCE)`.
    fn is_source_allowed_by_policy(&mut self) -> bool;
    /// `fetchOfficialMarketplaceFromGcs(installLocation, cacheDir)`: `Some(sha)`
    /// on success (including the no-op sentinel hit), `None` on any failure.
    fn fetch_from_gcs(&mut self, install_location: &Path, cache_dir: &Path) -> Option<String>;
    /// `getFeatureValue_CACHED_MAY_BE_STALE(..._GIT_FALLBACK, true)`.
    fn git_fallback_enabled(&mut self) -> bool;
    /// `checkGitAvailable()`.
    fn git_available(&mut self) -> bool;
    /// `addMarketplaceSource(OFFICIAL_MARKETPLACE_SOURCE)`.
    fn add_marketplace_source(&mut self) -> Result<()>;
    /// `markGitUnavailable()`.
    fn mark_git_unavailable(&mut self);
    /// `saveGlobalConfig(...)`: persist the whole (already updated) document.
    fn save_config(&mut self, config: &Value) -> Result<()>;
    /// `logForDebugging`.
    fn log_debug(&mut self, message: &str, level: OfficialMarketplaceLogLevel);
    /// `logError`.
    fn log_error(&mut self, message: &str);
    /// `logEvent('tengu_official_marketplace_auto_install', ...)`.
    fn log_install_event(&mut self, event: OfficialMarketplaceInstallEvent);
    /// `Date.now()`.
    fn now_ms(&mut self) -> u64;
    /// `new Date().toISOString()`.
    fn now_iso8601(&mut self) -> String {
        now_iso8601()
    }
}

/// `checkAndInstallOfficialMarketplace` (`:147-439`), with every effect
/// injected.
///
/// `config` is the global-config document (`~/.doge/.claude.json`); it is
/// updated in place with the same keys legacy writes and handed to
/// [`OfficialMarketplaceStartupHost::save_config`]. `config_save_failed` is
/// only ever `true` on the two branches whose legacy `saveGlobalConfig` call is
/// wrapped in its own `try` (`:299-320`, `:400-424`); a save failure on any
/// other branch propagates to the outer `catch` and becomes an `unknown`
/// retry, exactly like legacy.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn check_and_install_official_marketplace(
    host: &mut dyn OfficialMarketplaceStartupHost,
    config: &mut Value,
) -> OfficialMarketplaceCheckResult {
    let now_ms = host.now_ms();
    if !should_retry_official_marketplace_install(config, now_ms) {
        let raw_reason = config
            .get(OFFICIAL_MARKETPLACE_FAIL_REASON_KEY)
            .and_then(Value::as_str)
            .unwrap_or("already_attempted");
        host.log_debug(
            &format!("Official marketplace auto-install skipped: {raw_reason}"),
            OfficialMarketplaceLogLevel::Debug,
        );
        // `failReason ?? 'already_attempted'` is typed as the union; a
        // hand-edited value outside it is out of contract and reads as
        // `already_attempted` here.
        return OfficialMarketplaceCheckResult::skipped(
            OfficialMarketplaceSkipReason::parse(raw_reason)
                .unwrap_or(OfficialMarketplaceSkipReason::AlreadyAttempted),
        );
    }

    // Legacy closed over the config object it read at entry. The retry count
    // in the `catch` arm and the success event must come from that snapshot:
    // the `git_unavailable` branch has already written `retryCount + 1` into
    // the live document by then.
    let snapshot = config.clone();
    match run_official_marketplace_install(host, config, &snapshot) {
        Ok(result) => result,
        Err(error) => {
            let message = format!("{error:#}");
            if message.contains("xcrun: error:") {
                host.mark_git_unavailable();
                host.log_debug(
                    "Official marketplace auto-install: git is a non-functional macOS xcrun shim, treating as git_unavailable",
                    OfficialMarketplaceLogLevel::Debug,
                );
                host.log_install_event(OfficialMarketplaceInstallEvent {
                    skipped: true,
                    git_unavailable: true,
                    macos_xcrun_shim: true,
                    ..OfficialMarketplaceInstallEvent::default()
                });
                return OfficialMarketplaceCheckResult::skipped(
                    OfficialMarketplaceSkipReason::GitUnavailable,
                );
            }

            host.log_debug(
                &format!("Failed to auto-install official marketplace: {message}"),
                OfficialMarketplaceLogLevel::Error,
            );
            host.log_error(&message);

            let retry_count = config_u64(&snapshot, OFFICIAL_MARKETPLACE_RETRY_COUNT_KEY) + 1;
            let now_ms = host.now_ms();
            record_auto_install_retry(
                config,
                OfficialMarketplaceSkipReason::Unknown.as_str(),
                retry_count,
                now_ms,
                now_ms.saturating_add(calculate_next_retry_delay(retry_count)),
            );
            let mut config_save_failed = false;
            if let Err(save_error) = host.save_config(config) {
                config_save_failed = true;
                let save_message = format!("{save_error:#}");
                host.log_error(&save_message);
                // `${saveError}` on a Node `Error` renders "Error: <message>".
                host.log_debug(
                    &format!(
                        "Failed to save marketplace auto-install failure state: Error: {save_message}"
                    ),
                    OfficialMarketplaceLogLevel::Error,
                );
            }
            host.log_install_event(OfficialMarketplaceInstallEvent {
                skipped: true,
                failed: true,
                retry_count: Some(retry_count),
                ..OfficialMarketplaceInstallEvent::default()
            });
            OfficialMarketplaceCheckResult {
                installed: false,
                skipped: true,
                reason: Some(OfficialMarketplaceSkipReason::Unknown),
                config_save_failed,
            }
        }
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn run_official_marketplace_install(
    host: &mut dyn OfficialMarketplaceStartupHost,
    config: &mut Value,
    snapshot: &Value,
) -> Result<OfficialMarketplaceCheckResult> {
    // `:164-180` — env kill-switch. It records `policy_blocked` so the
    // retry predicate never tries again.
    if host.auto_install_disabled() {
        host.log_debug(
            "Official marketplace auto-install disabled via env var, skipping",
            OfficialMarketplaceLogLevel::Debug,
        );
        record_auto_install_policy_blocked(config);
        host.save_config(config)?;
        host.log_install_event(OfficialMarketplaceInstallEvent {
            skipped: true,
            policy_blocked: true,
            ..OfficialMarketplaceInstallEvent::default()
        });
        return Ok(OfficialMarketplaceCheckResult::skipped(
            OfficialMarketplaceSkipReason::PolicyBlocked,
        ));
    }

    // `:183-195` — already installed. Only the two flags are written; unlike
    // the success branches this one does not clear retry metadata.
    let known = host.load_known_marketplaces()?;
    if known.contains_key(OFFICIAL_MARKETPLACE_NAME) {
        host.log_debug(
            &format!(
                "Official marketplace '{OFFICIAL_MARKETPLACE_NAME}' already installed, skipping"
            ),
            OfficialMarketplaceLogLevel::Debug,
        );
        record_auto_install_already_installed(config);
        host.save_config(config)?;
        return Ok(OfficialMarketplaceCheckResult::skipped(
            OfficialMarketplaceSkipReason::AlreadyInstalled,
        ));
    }

    // `:198-214` — enterprise policy.
    if !host.is_source_allowed_by_policy() {
        host.log_debug(
            "Official marketplace blocked by enterprise policy, skipping",
            OfficialMarketplaceLogLevel::Debug,
        );
        record_auto_install_policy_blocked(config);
        host.save_config(config)?;
        host.log_install_event(OfficialMarketplaceInstallEvent {
            skipped: true,
            policy_blocked: true,
            ..OfficialMarketplaceInstallEvent::default()
        });
        return Ok(OfficialMarketplaceCheckResult::skipped(
            OfficialMarketplaceSkipReason::PolicyBlocked,
        ));
    }

    // `:216-251` — GCS mirror first: no git, no GitHub.
    let cache_dir = host.marketplaces_cache_dir();
    let install_location = cache_dir.join(OFFICIAL_MARKETPLACE_NAME);
    if host.fetch_from_gcs(&install_location, &cache_dir).is_some() {
        let mut known = host.load_known_marketplaces()?;
        known.insert(
            OFFICIAL_MARKETPLACE_NAME.to_owned(),
            KnownMarketplace {
                name: OFFICIAL_MARKETPLACE_NAME.to_owned(),
                source: official_marketplace_source(),
                install_location,
                last_updated: Some(host.now_iso8601()),
                auto_update: None,
            },
        );
        host.save_known_marketplaces(&known)?;
        record_auto_install_success(config);
        host.save_config(config)?;
        host.log_install_event(OfficialMarketplaceInstallEvent {
            installed: true,
            via_gcs: true,
            ..OfficialMarketplaceInstallEvent::default()
        });
        return Ok(OfficialMarketplaceCheckResult::installed());
    }

    // `:252-285` — GCS failed. The git fallback is a kill switch, and a
    // failure here is transient, so it records `gcs_unavailable` with backoff.
    if !host.git_fallback_enabled() {
        host.log_debug(
            "Official marketplace GCS failed; git fallback disabled by flag — skipping install",
            OfficialMarketplaceLogLevel::Debug,
        );
        let retry_count = config_u64(snapshot, OFFICIAL_MARKETPLACE_RETRY_COUNT_KEY) + 1;
        let now_ms = host.now_ms();
        record_auto_install_retry(
            config,
            OfficialMarketplaceSkipReason::GcsUnavailable.as_str(),
            retry_count,
            now_ms,
            now_ms.saturating_add(calculate_next_retry_delay(retry_count)),
        );
        host.save_config(config)?;
        host.log_install_event(OfficialMarketplaceInstallEvent {
            skipped: true,
            gcs_unavailable: true,
            retry_count: Some(retry_count),
            ..OfficialMarketplaceInstallEvent::default()
        });
        return Ok(OfficialMarketplaceCheckResult::skipped(
            OfficialMarketplaceSkipReason::GcsUnavailable,
        ));
    }

    // `:287-333` — git availability, with the save failure reported instead of
    // thrown.
    if !host.git_available() {
        host.log_debug(
            "Git not available, skipping official marketplace auto-install",
            OfficialMarketplaceLogLevel::Debug,
        );
        let retry_count = config_u64(snapshot, OFFICIAL_MARKETPLACE_RETRY_COUNT_KEY) + 1;
        let now_ms = host.now_ms();
        record_auto_install_retry(
            config,
            OfficialMarketplaceSkipReason::GitUnavailable.as_str(),
            retry_count,
            now_ms,
            now_ms.saturating_add(calculate_next_retry_delay(retry_count)),
        );
        let mut config_save_failed = false;
        if let Err(save_error) = host.save_config(config) {
            config_save_failed = true;
            let save_message = format!("{save_error:#}");
            host.log_error(&save_message);
            host.log_debug(
                &format!(
                    "Failed to save marketplace auto-install git_unavailable state: Error: {save_message}"
                ),
                OfficialMarketplaceLogLevel::Error,
            );
        }
        host.log_install_event(OfficialMarketplaceInstallEvent {
            skipped: true,
            git_unavailable: true,
            retry_count: Some(retry_count),
            ..OfficialMarketplaceInstallEvent::default()
        });
        return Ok(OfficialMarketplaceCheckResult {
            installed: false,
            skipped: true,
            reason: Some(OfficialMarketplaceSkipReason::GitUnavailable),
            config_save_failed,
        });
    }

    // `:335-358` — git install. The success event reports the count read at
    // entry (`previousRetryCount`), not the cleared value.
    host.log_debug(
        "Attempting to auto-install official marketplace",
        OfficialMarketplaceLogLevel::Debug,
    );
    host.add_marketplace_source()?;
    host.log_debug(
        "Successfully auto-installed official marketplace",
        OfficialMarketplaceLogLevel::Debug,
    );
    let previous_retry_count = config_u64(snapshot, OFFICIAL_MARKETPLACE_RETRY_COUNT_KEY);
    record_auto_install_success(config);
    host.save_config(config)?;
    host.log_install_event(OfficialMarketplaceInstallEvent {
        installed: true,
        retry_count: Some(previous_retry_count),
        ..OfficialMarketplaceInstallEvent::default()
    });
    Ok(OfficialMarketplaceCheckResult::installed())
}

// ---------------------------------------------------------------------------
// startup notifications — useOfficialMarketplaceNotification.tsx
// ---------------------------------------------------------------------------

/// `marketplace-config-save-failed` text (`useOfficialMarketplaceNotification.tsx:22`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MARKETPLACE_CONFIG_SAVE_FAILED_TEXT: &str =
    "Failed to save marketplace retry info · Check ~/.claude.json permissions";
/// `marketplace-installed` text (`:31`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MARKETPLACE_INSTALLED_TEXT: &str =
    "✓ Anthropic marketplace installed · /plugin to see available plugins";
/// `marketplace-install-failed` text (`:40`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MARKETPLACE_INSTALL_FAILED_TEXT: &str =
    "Failed to install Anthropic marketplace · Will retry on next startup";

/// One rendered startup notification, with the hook's key, priority and
/// timeout. The React `jsx` becomes plain [`Self::text`]; colours are the
/// component layer's concern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct MarketplaceStartupNotification {
    pub key: &'static str,
    pub text: &'static str,
    pub priority: &'static str,
    pub timeout_ms: u64,
}

/// The notification list `_temp` returns (`:15-47`): config-save failure
/// first, then install success, else the `unknown` failure line. Nothing is
/// shown for `already_installed`, `policy_blocked`, `already_attempted` or
/// `git_unavailable` — the hook's trailing comment says so explicitly.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn official_marketplace_startup_notifications(
    result: &OfficialMarketplaceCheckResult,
) -> Vec<MarketplaceStartupNotification> {
    let mut notifications = Vec::new();
    if result.config_save_failed {
        notifications.push(MarketplaceStartupNotification {
            key: "marketplace-config-save-failed",
            text: MARKETPLACE_CONFIG_SAVE_FAILED_TEXT,
            priority: "immediate",
            timeout_ms: 10_000,
        });
    }
    if result.installed {
        notifications.push(MarketplaceStartupNotification {
            key: "marketplace-installed",
            text: MARKETPLACE_INSTALLED_TEXT,
            priority: "immediate",
            timeout_ms: 7_000,
        });
    } else if result.skipped && result.reason == Some(OfficialMarketplaceSkipReason::Unknown) {
        notifications.push(MarketplaceStartupNotification {
            key: "marketplace-install-failed",
            text: MARKETPLACE_INSTALL_FAILED_TEXT,
            priority: "immediate",
            timeout_ms: 8_000,
        });
    }
    notifications
}

// ---------------------------------------------------------------------------
// policy — marketplaceHelpers.ts
// ---------------------------------------------------------------------------

/// `blockedConstraintMatches` (`marketplaceHelpers.ts:371-381`): a missing or
/// empty constraint is a wildcard.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn marketplace_constraint_matches(blocked: Option<&str>, source: Option<&str>) -> bool {
    match blocked.filter(|value| !value.is_empty()) {
        None => true,
        Some(blocked) => Some(blocked) == source.filter(|value| !value.is_empty()),
    }
}

/// `extractGitHubRepoFromGitUrl` (`marketplaceHelpers.ts:348-364`): the two
/// GitHub URL spellings policy entries may use, with exactly two path
/// segments.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn github_repo_from_git_url(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("git@github.com:")
        .or_else(|| url.strip_prefix("https://github.com/"))
        .or_else(|| url.strip_prefix("http://github.com/"))?;
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, repo) = rest.split_once('/')?;
    (!owner.is_empty() && !repo.is_empty() && !repo.contains('/'))
        .then(|| format!("{owner}/{repo}"))
}

/// One policy entry against the official source (a `github` source with no
/// `ref` or `path`). `allow_host_pattern` is set for the allowlist only:
/// `hostPattern` has no blocklist equivalent (`areSourcesEquivalentForBlocklist`
/// has no arm for it).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn policy_entry_matches_official_github(entry: &Value, allow_host_pattern: bool) -> bool {
    let Some(object) = entry.as_object() else {
        return false;
    };
    let source = object.get("source").and_then(Value::as_str);
    let git_ref = object.get("ref").and_then(Value::as_str);
    let path = object.get("path").and_then(Value::as_str);
    let wildcard_ref_path =
        marketplace_constraint_matches(git_ref, None) && marketplace_constraint_matches(path, None);
    match source {
        Some("github") => {
            object.get("repo").and_then(Value::as_str) == Some(OFFICIAL_MARKETPLACE_REPO)
                && wildcard_ref_path
        }
        Some("git") => {
            object
                .get("url")
                .and_then(Value::as_str)
                .and_then(github_repo_from_git_url)
                .is_some_and(|repo| repo == OFFICIAL_MARKETPLACE_REPO)
                && wildcard_ref_path
        }
        Some("hostPattern") if allow_host_pattern => object
            .get("hostPattern")
            .and_then(Value::as_str)
            .and_then(|pattern| regex::Regex::new(pattern).ok())
            .is_some_and(|pattern| pattern.is_match("github.com")),
        _ => false,
    }
}

/// `isSourceAllowedByPolicy(OFFICIAL_MARKETPLACE_SOURCE)`
/// (`marketplaceHelpers.ts:480-505`) from an already-resolved policy document:
/// blocklist first, then the strict allowlist. A present empty allowlist
/// denies everything, as legacy's `.some` does on `[]`.
///
/// A `strictKnownMarketplaces` that is not an array cannot appear in a
/// schema-validated settings file; this returns `false` for it (fail closed)
/// where legacy's `.some` would throw into the outer `catch`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn official_marketplace_allowed_by_policy(policy_settings: Option<&Value>) -> bool {
    let Some(settings) = policy_settings else {
        return true;
    };
    if let Some(blocked) = settings
        .get("blockedMarketplaces")
        .and_then(Value::as_array)
        && blocked
            .iter()
            .any(|entry| policy_entry_matches_official_github(entry, false))
    {
        return false;
    }
    let Some(allowlist) = settings.get("strictKnownMarketplaces") else {
        return true;
    };
    let Some(allowlist) = allowlist.as_array() else {
        return false;
    };
    allowlist
        .iter()
        .any(|entry| policy_entry_matches_official_github(entry, true))
}

/// `getFeatureValue_CACHED_MAY_BE_STALE('tengu_plugin_official_mkt_git_fallback', true)`
/// over the one channel this build has, merged settings'
/// `cachedGrowthBookFeatures` (the same channel `auto_dream` and the other
/// Rust gates read). There is no GrowthBook client here, and the env/config
/// overrides are ant-only (`growthbook.ts:157-207`), so an absent flag keeps
/// legacy's `true` default.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn official_marketplace_git_fallback_enabled(
    cached_growth_book_features: Option<&Value>,
) -> bool {
    cached_growth_book_features
        .and_then(|features| features.get(OFFICIAL_MARKETPLACE_GIT_FALLBACK_FEATURE))
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

// ===========================================================================
// background plugin autoupdate — pluginAutoupdate.ts
// ===========================================================================

/// `NO_AUTO_UPDATE_OFFICIAL_MARKETPLACES` (`schemas.ts:35`): reserved official
/// names that opt out of the auto-update default.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const NO_AUTO_UPDATE_OFFICIAL_MARKETPLACES: [&str; 1] = ["knowledge-work-plugins"];

/// `isMarketplaceAutoUpdate` (`schemas.ts:48-58`): the stored value wins,
/// otherwise only official marketplaces default on, minus the opt-outs.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_marketplace_auto_update(marketplace_name: &str, auto_update: Option<bool>) -> bool {
    auto_update.unwrap_or_else(|| {
        let normalized = marketplace_name.to_lowercase();
        is_official_marketplace(&normalized)
            && !NO_AUTO_UPDATE_OFFICIAL_MARKETPLACES.contains(&normalized.as_str())
    })
}

/// `getAutoUpdateEnabledMarketplaces` (`pluginAutoupdate.ts:84-102`): declared
/// settings intent (`extraKnownMarketplaces[name].autoUpdate`) overrides the
/// stored entry, which overrides the official default. The result is
/// lowercased, as legacy stores it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn auto_update_enabled_marketplaces(
    known: &BTreeMap<String, KnownMarketplace>,
    declared_auto_update: &BTreeMap<String, Option<bool>>,
) -> BTreeSet<String> {
    let mut enabled = BTreeSet::new();
    for (name, entry) in known {
        let auto_update = declared_auto_update
            .get(name)
            .copied()
            .flatten()
            .unwrap_or_else(|| is_marketplace_auto_update(name, entry.auto_update));
        if auto_update {
            enabled.insert(name.to_lowercase());
        }
    }
    enabled
}

/// The `autoUpdate` half of `getDeclaredMarketplaces()`
/// (`marketplaceManager.ts:161-192`) from a merged settings document:
/// `extraKnownMarketplaces[name].autoUpdate`.
///
/// The implicit official entry declares no `autoUpdate` and is not needed here
/// — [`auto_update_enabled_marketplaces`] iterates the *known* marketplaces, so
/// the implicit entry could only add an entry the selector never visits. A
/// caller that also has `--add-dir` extras can merge them into the returned map
/// before the selection call.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn declared_marketplace_auto_update(
    settings: Option<&Value>,
) -> BTreeMap<String, Option<bool>> {
    settings
        .and_then(|settings| settings.get("extraKnownMarketplaces"))
        .and_then(Value::as_object)
        .map(|entries| {
            entries
                .iter()
                .map(|(name, entry)| {
                    (
                        name.clone(),
                        entry.get("autoUpdate").and_then(Value::as_bool),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `isInstallationRelevantToCurrentProject`
/// (`installedPluginsManager.ts:800-808`): user/managed scopes are global;
/// project/local entries count only in the project they were installed from.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_installation_relevant_to_current_project(
    installation: &PluginInstallationEntry,
    current_project: &Path,
) -> bool {
    matches!(installation.scope, PluginScope::User | PluginScope::Managed)
        || installation.project_path.as_deref() == Some(current_project)
}

/// One plugin `updatePluginsForMarketplaces` (`pluginAutoupdate.ts:161-200`)
/// would attempt, with the installations relevant to this project.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PluginAutoUpdateTarget {
    pub plugin_id: String,
    pub installations: Vec<PluginInstallationEntry>,
}

/// The plugin/installation selection `updatePluginsForMarketplaces` performs
/// before it calls `updatePluginOp`: only ids whose marketplace is in the
/// auto-update set, and only installations relevant to the current project.
/// The updates themselves, and the "already up to date" filtering, stay with
/// the caller (`plugin_update_text_at`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn auto_update_plugin_targets(
    installed: &InstalledPlugins,
    auto_update_marketplaces: &BTreeSet<String>,
    current_project: &Path,
) -> Vec<PluginAutoUpdateTarget> {
    let mut targets = Vec::new();
    for (plugin_id, installations) in &installed.plugins {
        let Some((_, marketplace)) = plugin_id.split_once('@') else {
            continue;
        };
        if marketplace.is_empty() || !auto_update_marketplaces.contains(&marketplace.to_lowercase())
        {
            continue;
        }
        if installations.is_empty() {
            continue;
        }
        let relevant = installations
            .iter()
            .filter(|installation| {
                is_installation_relevant_to_current_project(installation, current_project)
            })
            .cloned()
            .collect::<Vec<_>>();
        if relevant.is_empty() {
            continue;
        }
        targets.push(PluginAutoUpdateTarget {
            plugin_id: plugin_id.clone(),
            installations: relevant,
        });
    }
    targets
}

// ===========================================================================
// official marketplace transport legs — officialMarketplaceGcs.ts,
// marketplaceManager.ts `refreshMarketplace`, and the production hosts
// ===========================================================================
//
// The startup decision machine above and the refresh flow below are pure: every
// side effect is a trait method. This section supplies the production half — the
// GCS mirror fetch, `ProcessOfficialMarketplaceStartupHost` and
// `ProcessMarketplaceRefreshHost` — while keeping both transports injectable, so
// no test reaches the network, git, or the operator's real config home.

/// `GCS_BASE` (`officialMarketplaceGcs.ts:28-29`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GCS_MARKETPLACE_BASE_URL: &str =
    "https://downloads.claude.ai/claude-code-releases/plugins/claude-plugins-official";
/// The one host `tengu_plugin_remote_fetch` reports for this source (`:162`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GCS_MARKETPLACE_HOST: &str = "downloads.claude.ai";
/// `ARC_PREFIX` (`:34`): the zip is seeded from the same artifact as the
/// titanium image, so its entries are seed-dir-relative.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GCS_MARKETPLACE_ARC_PREFIX: &str = "marketplaces/claude-plugins-official/";
/// The `.gcs-sha` sentinel (`:94`) holding the last extracted SHA.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GCS_MARKETPLACE_SENTINEL: &str = ".gcs-sha";
/// `axios.get(latest, { timeout: 10_000 })` (`:81-84`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GCS_MARKETPLACE_LATEST_TIMEOUT_MS: u64 = 10_000;
/// `axios.get({sha}.zip, { timeout: 60_000 })` (`:107-110`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GCS_MARKETPLACE_ZIP_TIMEOUT_MS: u64 = 60_000;
/// `tempfile` prefix for the unique extraction tree beside the install
/// location. A crash before the atomic swap leaves the tree behind, so every
/// fetch sweeps trees with this prefix that are past
/// [`GCS_MARKETPLACE_STAGING_MAX_AGE`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const GCS_MARKETPLACE_STAGING_PREFIX: &str = ".gcs-marketplace-staging-";
/// A live extraction is bounded by the 60 s download plus local extraction;
/// an hour is far longer than any legitimate install, so an older tree is a
/// crash leftover rather than a concurrent peer's work.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const GCS_MARKETPLACE_STAGING_MAX_AGE: Duration = Duration::from_secs(60 * 60);

/// One `tengu_plugin_remote_fetch` error bucket (`classifyGcsError`,
/// `officialMarketplaceGcs.ts:196-216`). The fs variants carry the errno name
/// because the dashboard keys on it; everything unlisted collapses to
/// [`Self::FsOther`] so cardinality stays bounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum MarketplaceGcsFailureKind {
    Timeout,
    Http(u16),
    Network,
    Fs(&'static str),
    FsOther,
    ZipParse,
    EmptyLatest,
    Other,
}

impl MarketplaceGcsFailureKind {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> String {
        match self {
            Self::Timeout => "timeout".to_owned(),
            Self::Http(status) => format!("http_{status}"),
            Self::Network => "network".to_owned(),
            Self::Fs(code) => format!("fs_{code}"),
            Self::FsOther => "fs_other".to_owned(),
            Self::ZipParse => "zip_parse".to_owned(),
            Self::EmptyLatest => "empty_latest".to_owned(),
            Self::Other => "other".to_owned(),
        }
    }
}

/// A failed GCS request with the telemetry bucket already decided by the
/// transport, the way `axios.isAxiosError` decides it in legacy.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct MarketplaceGcsTransportError {
    pub kind: MarketplaceGcsFailureKind,
    pub message: String,
}

impl MarketplaceGcsTransportError {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(kind: MarketplaceGcsFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MarketplaceGcsTransportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MarketplaceGcsTransportError {}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub type MarketplaceGcsTransportResult<T> = std::result::Result<T, MarketplaceGcsTransportError>;

/// The two requests `fetchOfficialMarketplaceFromGcs` makes. Production is
/// [`ReqwestMarketplaceGcsTransport`]; tests inject a recorder so no test
/// downloads the mirror.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait MarketplaceGcsTransport {
    /// `GCS_BASE` (`officialMarketplaceGcs.ts:28-29`). [`fetch_official_marketplace_gcs_inner`]
    /// builds both request URLs from this rather than from the constant, so the
    /// loopback test can drive the **production** [`ReqwestMarketplaceGcsTransport`]
    /// against a local server and still assert the real request shape.
    /// Production inherits the CDN default, which is the only value legacy has.
    fn base_url(&self) -> &str {
        GCS_MARKETPLACE_BASE_URL
    }
    /// `axios.get(url, { responseType: 'text' })`.
    fn get_text(&mut self, url: &str, timeout: Duration) -> MarketplaceGcsTransportResult<String>;
    /// `axios.get(url, { responseType: 'arraybuffer' })`.
    fn get_bytes(&mut self, url: &str, timeout: Duration)
    -> MarketplaceGcsTransportResult<Vec<u8>>;
}

/// The production GCS transport. Redirects are left at reqwest's default
/// (10), which bounds the CDN hop chain legacy's axios default also follows.
///
/// `base_url` is a field rather than the constant so the loopback test can
/// point this *same* implementation at `http://127.0.0.1:<port>`; production
/// always goes through [`ReqwestMarketplaceGcsTransport::new`], so the only
/// value it ever holds there is [`GCS_MARKETPLACE_BASE_URL`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ReqwestMarketplaceGcsTransport {
    client: reqwest::blocking::Client,
    base_url: String,
}

impl ReqwestMarketplaceGcsTransport {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Result<Self> {
        Self::with_base_url(GCS_MARKETPLACE_BASE_URL)
    }

    /// [`Self::new`] against an explicit mirror root. Not a legacy surface:
    /// the loopback test uses it so the production request path is exercised
    /// (headers, status mapping, body read) instead of a hand-written fake.
    ///
    /// Takes `&str` rather than `impl Into<String>` so a caller holding the
    /// base URL in a `String` passes `&base_url` through ordinary deref
    /// coercion instead of relying on a blanket `From<&String>`.
    pub fn with_base_url(base_url: &str) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .build()
            .context("could not create the marketplace GCS HTTP client")?;
        Ok(Self {
            client,
            base_url: base_url.to_owned(),
        })
    }

    fn get(&self, url: &str, timeout: Duration) -> MarketplaceGcsTransportResult<Vec<u8>> {
        let response = self
            .client
            .get(url)
            .timeout(timeout)
            .send()
            .map_err(map_reqwest_gcs_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(MarketplaceGcsTransportError::new(
                MarketplaceGcsFailureKind::Http(status.as_u16()),
                format!("HTTP {status}"),
            ));
        }
        response.bytes().map(|body| body.to_vec()).map_err(|error| {
            let kind = if error.is_timeout() {
                MarketplaceGcsFailureKind::Timeout
            } else if error.is_connect() {
                MarketplaceGcsFailureKind::Network
            } else {
                MarketplaceGcsFailureKind::Other
            };
            MarketplaceGcsTransportError::new(kind, error.to_string())
        })
    }
}

impl MarketplaceGcsTransport for ReqwestMarketplaceGcsTransport {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn get_text(&mut self, url: &str, timeout: Duration) -> MarketplaceGcsTransportResult<String> {
        let body = self.get(url, timeout)?;
        String::from_utf8(body).map_err(|error| {
            MarketplaceGcsTransportError::new(MarketplaceGcsFailureKind::Other, error.to_string())
        })
    }

    fn get_bytes(
        &mut self,
        url: &str,
        timeout: Duration,
    ) -> MarketplaceGcsTransportResult<Vec<u8>> {
        self.get(url, timeout)
    }
}

/// `axios.isAxiosError`'s three buckets before a response exists (`:197-201`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn map_reqwest_gcs_error(error: reqwest::Error) -> MarketplaceGcsTransportError {
    let kind = if error.is_timeout() {
        MarketplaceGcsFailureKind::Timeout
    } else if error.is_status() {
        MarketplaceGcsFailureKind::Other
    } else {
        MarketplaceGcsFailureKind::Network
    };
    MarketplaceGcsTransportError::new(kind, error.to_string())
}

/// `classifyGcsError`'s fs arm (`:202-207`) over a `std::io::Error`. Windows
/// reports Win32 codes rather than POSIX errno values, so the two codes with a
/// distinct legacy bucket are matched by number on both platforms
/// (`ENOSPC`/`ERROR_DISK_FULL`) and the rest fall through `ErrorKind`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn gcs_io_failure_kind(error: &std::io::Error) -> MarketplaceGcsFailureKind {
    match error.raw_os_error() {
        Some(28 | 112) => return MarketplaceGcsFailureKind::Fs("ENOSPC"),
        _ => {}
    }
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => MarketplaceGcsFailureKind::Fs("EACCES"),
        std::io::ErrorKind::NotFound => MarketplaceGcsFailureKind::Fs("ENOENT"),
        std::io::ErrorKind::NotADirectory => MarketplaceGcsFailureKind::Fs("ENOTDIR"),
        _ => MarketplaceGcsFailureKind::FsOther,
    }
}

/// The fs/zip half of `classifyGcsError` (`:202-215`). A message that is not an
/// `io::Error` but names the zip reader is a `zip_parse`; anything else is
/// `other`, the bucket legacy measured before splitting it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn gcs_failure_from_error(error: &anyhow::Error) -> (MarketplaceGcsFailureKind, String) {
    let kind = match error.downcast_ref::<std::io::Error>() {
        Some(io) => gcs_io_failure_kind(io),
        None => {
            let message = format!("{error:#}");
            if message.contains("invalid ZIP") || message.to_lowercase().contains("unzip") {
                MarketplaceGcsFailureKind::ZipParse
            } else {
                MarketplaceGcsFailureKind::Other
            }
        }
    };
    (kind, format!("{error:#}"))
}

/// [`gcs_failure_from_error`] for a direct `fs::*` result. The call sites below
/// hold a bare `std::io::Error`, not the `anyhow::Error` the classifier takes;
/// wrapping it keeps the `downcast_ref::<std::io::Error>()` arm as the one that
/// decides the kind, so the io buckets (`EACCES`/`ENOENT`/`ENOTDIR`/other) are
/// reached exactly as they are for an error that already travelled through
/// `?`/`with_context`. Wrapping is lossless: `anyhow::Error::new(io)`
/// downcasts back to `std::io::Error`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn gcs_failure_from_io(error: std::io::Error) -> (MarketplaceGcsFailureKind, String) {
    gcs_failure_from_error(&anyhow::Error::new(error))
}

/// `outcome` of one fetch (`:73`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum MarketplaceGcsOutcome {
    Noop,
    Updated,
    Failed,
}

impl MarketplaceGcsOutcome {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Noop => "noop",
            Self::Updated => "updated",
            Self::Failed => "failed",
        }
    }
}

/// What [`fetch_official_marketplace_from_gcs`] did, including the fields the
/// `tengu_plugin_remote_fetch` record carries.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct MarketplaceGcsFetch {
    /// The SHA the mirror reported — `Some` for `noop` and `updated`, `None`
    /// for every failure.
    pub sha: Option<String>,
    pub outcome: MarketplaceGcsOutcome,
    /// Zip size, set once the download succeeded.
    pub bytes: Option<u64>,
    pub error_kind: Option<MarketplaceGcsFailureKind>,
    pub duration_ms: u64,
}

impl Default for MarketplaceGcsFetch {
    fn default() -> Self {
        Self {
            sha: None,
            outcome: MarketplaceGcsOutcome::Failed,
            bytes: None,
            error_kind: None,
            duration_ms: 0,
        }
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl MarketplaceGcsFetch {
    /// The trait's contract: `Some(sha)` on success (including the no-op
    /// sentinel hit), `None` on any failure.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn succeeded(&self) -> bool {
        self.sha.is_some()
    }

    /// `logEvent('tengu_plugin_remote_fetch', {...})` (`:159-168`), the
    /// marketplace-specific variant that also reports `source`, `host` and
    /// `is_official` (the shared [`plugin_fetch_event`] cannot).
    pub fn event(&self) -> Value {
        let mut event = serde_json::Map::new();
        event.insert("source".into(), "marketplace_gcs".into());
        event.insert("host".into(), GCS_MARKETPLACE_HOST.into());
        event.insert("is_official".into(), true.into());
        event.insert("outcome".into(), self.outcome.as_str().into());
        event.insert("duration_ms".into(), self.duration_ms.into());
        if let Some(bytes) = self.bytes {
            event.insert("bytes".into(), bytes.into());
        }
        if let Some(sha) = &self.sha {
            event.insert("sha".into(), sha.clone().into());
        }
        if let Some(kind) = self.error_kind {
            event.insert("error_kind".into(), kind.as_str().into());
        }
        Value::Object(event)
    }
}

/// Remove extraction staging trees left beside the install location by a
/// process that crashed between `tempdir` creation and the atomic swap.
///
/// Only directories carrying [`GCS_MARKETPLACE_STAGING_PREFIX`] and older than
/// `older_than` are candidates, so a concurrent fetch (whose tree is fresh) is
/// never reaped. Returns how many trees were removed; failures are left for the
/// next call rather than turning a cleanup problem into a fetch failure.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn cleanup_stale_gcs_staging_dirs(parent: &Path, older_than: Duration) -> usize {
    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(GCS_MARKETPLACE_STAGING_PREFIX)
        {
            continue;
        }
        // `file_type` does not follow symlinks, so a link named like a staging
        // tree is never recursed into or removed as a directory.
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {}
            _ => continue,
        }
        let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) else {
            continue;
        };
        if now.duration_since(modified).unwrap_or_default() < older_than {
            continue;
        }
        if remove_tree(&entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The worker of [`fetch_official_marketplace_from_gcs`], with the containment
/// guard already applied.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
struct MarketplaceGcsDownload {
    sha: String,
    bytes: Option<u64>,
    updated: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn fetch_official_marketplace_gcs_inner(
    install_location: &Path,
    transport: &mut dyn MarketplaceGcsTransport,
) -> std::result::Result<MarketplaceGcsDownload, (MarketplaceGcsFailureKind, String)> {
    // `GCS_BASE` comes from the transport so the production implementation is
    // the one the loopback test drives; a fake inherits the same default.
    let base_url = transport.base_url().trim_end_matches('/').to_owned();
    let latest = transport
        .get_text(
            &format!("{base_url}/latest"),
            Duration::from_millis(GCS_MARKETPLACE_LATEST_TIMEOUT_MS),
        )
        .map_err(|error| (error.kind, error.message))?;
    let sha = latest.trim().to_owned();
    if sha.is_empty() {
        return Err((
            MarketplaceGcsFailureKind::EmptyLatest,
            "latest pointer returned empty body".to_owned(),
        ));
    }

    let sentinel = install_location.join(GCS_MARKETPLACE_SENTINEL);
    let current = fs::read_to_string(&sentinel)
        .ok()
        .map(|text| text.trim().to_owned());
    if current.as_deref() == Some(sha.as_str()) {
        return Ok(MarketplaceGcsDownload {
            sha,
            bytes: None,
            updated: false,
        });
    }

    let archive = transport
        .get_bytes(
            &format!("{base_url}/{sha}.zip"),
            Duration::from_millis(GCS_MARKETPLACE_ZIP_TIMEOUT_MS),
        )
        .map_err(|error| (error.kind, error.message))?;
    let bytes = archive.len() as u64;
    // The same `unzipFile` limits legacy's `unzipFile(zipBuf)` applies
    // (`src/utils/dxt/zip.ts:63-102`): zip-slip, encryption, method, sizes and
    // compression ratio, all checked before the first byte is written.
    let entries = parse_zip_entries(&archive).map_err(|error| gcs_failure_from_error(&error))?;
    validate_bundle_entries(&entries, archive.len())
        .map_err(|error| gcs_failure_from_error(&error))?;

    // Stage under a unique sibling directory, not a fixed `<install>.staging`.
    // The fixed name let two concurrent refreshes extract into the same tree,
    // so one process could publish a half-written file from the other. The
    // install location itself is only replaced at the end.
    let staging_parent = install_location.parent().ok_or((
        MarketplaceGcsFailureKind::FsOther,
        format!(
            "install location has no parent directory: {}",
            install_location.display()
        ),
    ))?;
    fs::create_dir_all(staging_parent).map_err(gcs_failure_from_io)?;
    let staging = tempfile::Builder::new()
        .prefix(GCS_MARKETPLACE_STAGING_PREFIX)
        .tempdir_in(staging_parent)
        .map_err(gcs_failure_from_io)?;
    let staging_path = staging.path().to_path_buf();
    for entry in &entries {
        let Some(relative) = entry.name.strip_prefix(GCS_MARKETPLACE_ARC_PREFIX) else {
            continue;
        };
        if relative.is_empty() || relative.ends_with('/') || relative.ends_with('\\') {
            // The prefix directory entry and any subdirectory entry.
            continue;
        }
        let mut target = staging_path.clone();
        for part in relative.split(['/', '\\']) {
            if part.is_empty() || part == "." {
                continue;
            }
            target.push(part);
        }
        if !target.starts_with(&staging_path) {
            return Err((
                MarketplaceGcsFailureKind::ZipParse,
                format!(
                    "Unsafe file path detected: \"{}\". Path traversal or absolute paths are not allowed.",
                    entry.name
                ),
            ));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(gcs_failure_from_io)?;
        }
        let data =
            bundle_entry_data(&archive, entry).map_err(|error| gcs_failure_from_error(&error))?;
        fs::write(&target, data).map_err(gcs_failure_from_io)?;
    }
    fs::write(staging_path.join(GCS_MARKETPLACE_SENTINEL), &sha).map_err(gcs_failure_from_io)?;

    // The atomic swap: remove the old tree, then rename the staging tree in.
    // Brief window without an install location, acceptable for a background
    // refresh — a crash here is repaired by the next startup.
    remove_tree(install_location).map_err(|error| gcs_failure_from_error(&error))?;
    let staging_path = staging.keep();
    if let Err(error) = fs::rename(&staging_path, install_location) {
        let _ = remove_tree(&staging_path);
        return Err(gcs_failure_from_io(error));
    }

    Ok(MarketplaceGcsDownload {
        sha,
        bytes: Some(bytes),
        updated: true,
    })
}

/// Node's `path.resolve` (used by the guards below) through the in-tree
/// host-semantics resolver. It makes a path absolute and folds `.`/`..` without
/// dereferencing symlinks, which is what legacy compares against the cache dir.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn node_resolve_path(path: &Path) -> PathBuf {
    let cwd = std::env::current_dir()
        .map(|cwd| cwd.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".to_owned());
    PathBuf::from(crate::sandbox::host_resolve(
        &[&path.to_string_lossy()],
        &cwd,
        cfg!(windows),
    ))
}

/// `installLocation` must live inside the marketplaces cache dir (`:57-65`).
/// Returns the resolved location, or `None` when legacy would refuse.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn install_location_inside_cache(install_location: &Path, cache_dir: &Path) -> Option<PathBuf> {
    let cache = node_resolve_path(cache_dir);
    let location = node_resolve_path(install_location);
    (location == cache || location.starts_with(&cache)).then_some(location)
}

/// `fetchOfficialMarketplaceFromGcs` (`officialMarketplaceGcs.ts:47-170`).
///
/// Fetches the `latest` pointer, compares it with the `.gcs-sha` sentinel,
/// downloads and extracts `{sha}.zip` into a unique staging directory beside
/// the install location and swaps it into place. The returned record is the telemetry payload; callers
/// decide the fallback from [`MarketplaceGcsFetch::succeeded`].
///
/// `waitForScrollIdle` (`:70`) has no counterpart here: the mount runs this on
/// a background thread, so there is no scroll loop to yield to.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn fetch_official_marketplace_from_gcs(
    install_location: &Path,
    marketplaces_cache_dir: &Path,
    transport: &mut dyn MarketplaceGcsTransport,
    log_debug: &mut dyn FnMut(&str, OfficialMarketplaceLogLevel),
) -> MarketplaceGcsFetch {
    let started = std::time::Instant::now();
    let mut fetch = MarketplaceGcsFetch::default();
    let Some(install_location) =
        install_location_inside_cache(install_location, marketplaces_cache_dir)
    else {
        log_debug(
            &format!(
                "fetchOfficialMarketplaceFromGcs: refusing path outside cache dir: {}",
                install_location.display()
            ),
            OfficialMarketplaceLogLevel::Error,
        );
        fetch.duration_ms = started.elapsed().as_millis() as u64;
        return fetch;
    };

    // Sweep crash leftovers before this fetch can create a new staging tree.
    // The age gate keeps a concurrent process's live extraction untouched.
    if let Some(parent) = install_location.parent() {
        let removed = cleanup_stale_gcs_staging_dirs(parent, GCS_MARKETPLACE_STAGING_MAX_AGE);
        if removed > 0 {
            log_debug(
                &format!(
                    "fetchOfficialMarketplaceFromGcs: removed {removed} stale staging \
                     director{}",
                    if removed == 1 { "y" } else { "ies" }
                ),
                OfficialMarketplaceLogLevel::Debug,
            );
        }
    }

    match fetch_official_marketplace_gcs_inner(&install_location, transport) {
        Ok(download) => {
            fetch.sha = Some(download.sha);
            fetch.bytes = download.bytes;
            fetch.outcome = if download.updated {
                MarketplaceGcsOutcome::Updated
            } else {
                MarketplaceGcsOutcome::Noop
            };
        }
        Err((kind, message)) => {
            log_debug(
                &format!("Official marketplace GCS fetch failed: {message}"),
                OfficialMarketplaceLogLevel::Warn,
            );
            fetch.error_kind = Some(kind);
        }
    }
    fetch.duration_ms = started.elapsed().as_millis() as u64;
    fetch
}

/// The process sinks a production host writes to. Injected so a test can run
/// the state machine without touching the debug log, the error log or the clock
/// — the same seam discipline as `PluginDirEnv`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ProcessHostIo<'a> {
    pub log_debug: Box<dyn FnMut(&str, OfficialMarketplaceLogLevel) + 'a>,
    pub log_error: Box<dyn FnMut(&str) + 'a>,
    pub log_install_event: Box<dyn FnMut(OfficialMarketplaceInstallEvent) + 'a>,
    pub now_ms: Box<dyn FnMut() -> u64 + 'a>,
    pub now_iso8601: Box<dyn FnMut() -> String + 'a>,
    /// `process.env[name]` — `None` when unset or empty.
    pub env_var: Box<dyn Fn(&str) -> Option<String> + 'a>,
    /// `checkGitAvailable()`.
    pub git_available: Box<dyn FnMut() -> bool + 'a>,
    /// `markGitUnavailable()`.
    pub mark_git_unavailable: Box<dyn FnMut() + 'a>,
}

impl ProcessHostIo<'static> {
    /// `logForDebugging` / `logError` / `logEvent` / `Date.now()` /
    /// `process.env` / the git availability probe.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn production() -> Self {
        Self {
            log_debug: Box::new(|message, level| {
                // Marketplace source URLs and git errors can echo embedded
                // credentials; the debug log is a durable, shareable file, so
                // scrub the same shapes the error sink scrubs.
                let message = crate::error_log::redact_credentials(message);
                crate::diagnostics::log_for_debugging(&message, level.to_diagnostics());
            }),
            log_error: Box::new(|message| crate::error_log::log_error(message)),
            // No analytics exporter exists in this build. The record is dropped
            // here for the same reason `plugin_fetch_event` returns its metadata
            // to the caller instead of exporting it.
            log_install_event: Box::new(|_| {}),
            now_ms: Box::new(now_millis),
            now_iso8601: Box::new(now_iso8601),
            env_var: Box::new(|name| std::env::var(name).ok().filter(|value| !value.is_empty())),
            git_available: Box::new(check_git_available),
            mark_git_unavailable: Box::new(mark_git_unavailable),
        }
    }
}

/// The production [`OfficialMarketplaceStartupHost`].
///
/// Every non-network leg maps one-to-one onto an existing function; the two
/// legs with no implementation in this tree are injected:
///
/// * `fetch_from_gcs` — [`fetch_official_marketplace_from_gcs`] plus
///   [`ReqwestMarketplaceGcsTransport`].
/// * `add_marketplace_source` — legacy's `addMarketplaceSource({source:
///   'github', repo: 'anthropics/claude-plugins-official'})`, i.e. a git clone
///   into the cache. `commands.rs::add_marketplace_text_in` prints CLI text, so
///   it cannot be reused; the caller supplies the non-printing equivalent.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ProcessOfficialMarketplaceStartupHost<'a> {
    config_root: PathBuf,
    paths: crate::config::SettingsPaths,
    policy: Option<Value>,
    cached_growth_book_features: Option<Value>,
    fetch_from_gcs: Box<dyn FnMut(&Path, &Path) -> Option<String> + 'a>,
    add_marketplace_source: Box<dyn FnMut(&Path) -> Result<()> + 'a>,
    io: ProcessHostIo<'a>,
}

impl<'a> ProcessOfficialMarketplaceStartupHost<'a> {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(
        config_root: impl Into<PathBuf>,
        paths: crate::config::SettingsPaths,
        policy: Option<Value>,
        cached_growth_book_features: Option<Value>,
        fetch_from_gcs: impl FnMut(&Path, &Path) -> Option<String> + 'a,
        add_marketplace_source: impl FnMut(&Path) -> Result<()> + 'a,
    ) -> Self {
        Self::with_io(
            config_root,
            paths,
            policy,
            cached_growth_book_features,
            fetch_from_gcs,
            add_marketplace_source,
            ProcessHostIo::production(),
        )
    }

    /// [`Self::new`] with the process sinks and clock supplied instead of the
    /// real ones.
    pub fn with_io(
        config_root: impl Into<PathBuf>,
        paths: crate::config::SettingsPaths,
        policy: Option<Value>,
        cached_growth_book_features: Option<Value>,
        fetch_from_gcs: impl FnMut(&Path, &Path) -> Option<String> + 'a,
        add_marketplace_source: impl FnMut(&Path) -> Result<()> + 'a,
        io: ProcessHostIo<'a>,
    ) -> Self {
        Self {
            config_root: config_root.into(),
            paths,
            policy,
            cached_growth_book_features,
            fetch_from_gcs: Box::new(fetch_from_gcs),
            add_marketplace_source: Box::new(add_marketplace_source),
            io,
        }
    }

    /// `getMarketplacesCacheDir()/claude-plugins-official` — the location both
    /// the GCS branch and `addMarketplaceSource` install into.
    pub fn official_install_location(&self) -> PathBuf {
        marketplace_cache_dir(&self.config_root).join(OFFICIAL_MARKETPLACE_NAME)
    }
}

impl OfficialMarketplaceStartupHost for ProcessOfficialMarketplaceStartupHost<'_> {
    fn auto_install_disabled(&mut self) -> bool {
        crate::config::is_env_truthy(
            &(self.io.env_var)(OFFICIAL_MARKETPLACE_AUTOINSTALL_DISABLE_ENV).unwrap_or_default(),
        )
    }

    fn load_known_marketplaces(&mut self) -> Result<BTreeMap<String, KnownMarketplace>> {
        read_known_marketplaces(&self.config_root)
    }

    fn save_known_marketplaces(
        &mut self,
        marketplaces: &BTreeMap<String, KnownMarketplace>,
    ) -> Result<()> {
        write_known_marketplaces(&self.config_root, marketplaces)
    }

    fn marketplaces_cache_dir(&mut self) -> PathBuf {
        marketplace_cache_dir(&self.config_root)
    }

    fn is_source_allowed_by_policy(&mut self) -> bool {
        official_marketplace_allowed_by_policy(self.policy.as_ref())
    }

    fn fetch_from_gcs(&mut self, install_location: &Path, cache_dir: &Path) -> Option<String> {
        (self.fetch_from_gcs)(install_location, cache_dir)
    }

    fn git_fallback_enabled(&mut self) -> bool {
        official_marketplace_git_fallback_enabled(self.cached_growth_book_features.as_ref())
    }

    fn git_available(&mut self) -> bool {
        (self.io.git_available)()
    }

    fn add_marketplace_source(&mut self) -> Result<()> {
        let install_location = self.official_install_location();
        (self.add_marketplace_source)(&install_location)
    }

    fn mark_git_unavailable(&mut self) {
        (self.io.mark_git_unavailable)()
    }

    fn save_config(&mut self, config: &Value) -> Result<()> {
        crate::config::save_global_config_with_backup_dir(
            &self.paths.legacy_global_config_file(),
            config,
            &crate::config::default_global_config(),
            Some(&self.paths.backup_dir()),
        )
    }

    fn log_debug(&mut self, message: &str, level: OfficialMarketplaceLogLevel) {
        (self.io.log_debug)(message, level);
    }

    fn log_error(&mut self, message: &str) {
        (self.io.log_error)(message);
    }

    fn log_install_event(&mut self, event: OfficialMarketplaceInstallEvent) {
        (self.io.log_install_event)(event);
    }

    fn now_ms(&mut self) -> u64 {
        (self.io.now_ms)()
    }

    fn now_iso8601(&mut self) -> String {
        (self.io.now_iso8601)()
    }
}

/// The fire-and-forget startup step `useOfficialMarketplaceNotification`
/// performs: run the decision machine, then derive the notifications
/// (`officialMarketplaceStartupNotifications`, `:15-47`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct OfficialMarketplaceStartupOutcome {
    pub result: OfficialMarketplaceCheckResult,
    pub notifications: Vec<MarketplaceStartupNotification>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn run_official_marketplace_startup_check(
    host: &mut dyn OfficialMarketplaceStartupHost,
    config: &mut Value,
) -> OfficialMarketplaceStartupOutcome {
    let result = check_and_install_official_marketplace(host, config);
    let notifications = official_marketplace_startup_notifications(&result);
    OfficialMarketplaceStartupOutcome {
        result,
        notifications,
    }
}

/// `isLocalMarketplaceSource` (`schemas.ts:1236-1240`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_local_marketplace_source(source: &Value) -> bool {
    matches!(
        source.get("source").and_then(Value::as_str),
        Some("file" | "directory")
    )
}

/// Every side effect of [`refresh_marketplace`], injected.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait MarketplaceRefreshHost {
    fn load_known_marketplaces(&mut self) -> Result<BTreeMap<String, KnownMarketplace>>;
    fn save_known_marketplaces(
        &mut self,
        marketplaces: &BTreeMap<String, KnownMarketplace>,
    ) -> Result<()>;
    /// `getMarketplacesCacheDir()`.
    fn marketplaces_cache_dir(&mut self) -> PathBuf;
    /// `seedDirFor(installLocation)` (`marketplaceManager.ts:496-503`).
    fn seed_dir(&mut self, install_location: &Path) -> Option<PathBuf>;
    /// `fetchOfficialMarketplaceFromGcs(installLocation, cacheDir)`.
    fn fetch_from_gcs(&mut self, install_location: &Path, cache_dir: &Path) -> Option<String>;
    /// `getFeatureValue_CACHED_MAY_BE_STALE(..._GIT_FALLBACK, true)`.
    fn git_fallback_enabled(&mut self) -> bool;
    /// `cacheMarketplaceFromGit` / `cacheMarketplaceFromUrl`, i.e. the in-place
    /// update for this source (`:2467-2553`), including the GitHub SSH/HTTPS
    /// fallback and the `disableCredentialHelper` option.
    fn refresh_from_source(
        &mut self,
        name: &str,
        source: &Value,
        install_location: &Path,
        disable_credential_helper: bool,
    ) -> Result<()>;
    /// `readCachedMarketplace(installLocation)` — succeeds only when a readable
    /// `marketplace.json` is still there.
    fn validate_marketplace(&mut self, install_location: &Path) -> Result<()>;
    fn log_debug(&mut self, message: &str, level: OfficialMarketplaceLogLevel);
    fn now_iso8601(&mut self) -> String;
}

/// `refreshMarketplace(name, onProgress, {disableCredentialHelper})`
/// (`marketplaceManager.ts:2365-2575`).
///
/// The progress callback is not modelled: the CLI's caller prints the messages
/// itself, and the autoupdate pass passes `undefined`. `getMarketplace.cache
/// ?.delete(name)` has no counterpart because this port has no memoized
/// `getMarketplace`.
///
/// Every failure except the not-found guard is reported twice, exactly like
/// legacy: `Failed to refresh marketplace <name>: <message>` to the debug log at
/// error level, then the same text wrapped as the returned error.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn refresh_marketplace(
    host: &mut dyn MarketplaceRefreshHost,
    name: &str,
    disable_credential_helper: bool,
) -> Result<()> {
    let mut config = host.load_known_marketplaces()?;
    let available = config.keys().cloned().collect::<Vec<_>>().join(", ");
    let Some(entry) = config.get(name).cloned() else {
        bail!("Marketplace '{name}' not found. Available marketplaces: {available}");
    };

    if entry.source.get("source").and_then(Value::as_str) == Some("settings") {
        host.log_debug(
            &format!("Skipping refresh for settings-sourced marketplace '{name}' — no upstream"),
            OfficialMarketplaceLogLevel::Debug,
        );
        return Ok(());
    }

    let result = refresh_marketplace_in(host, name, &mut config, &entry, disable_credential_helper);
    if let Err(error) = result {
        let message = format!("{error:#}");
        host.log_debug(
            &format!("Failed to refresh marketplace {name}: {message}"),
            OfficialMarketplaceLogLevel::Error,
        );
        return Err(anyhow::anyhow!(
            "Failed to refresh marketplace '{name}': {message}"
        ));
    }
    Ok(())
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn refresh_marketplace_in(
    host: &mut dyn MarketplaceRefreshHost,
    name: &str,
    config: &mut BTreeMap<String, KnownMarketplace>,
    entry: &KnownMarketplace,
    disable_credential_helper: bool,
) -> Result<()> {
    let install_location = entry.install_location.clone();
    let source = entry.source.clone();

    // `:2400-2406` — seed-managed content is owned by the image.
    if let Some(seed_dir) = host.seed_dir(&install_location) {
        bail!(
            "Marketplace '{name}' is seed-managed ({}) and its content is controlled by the seed \
             image. To update: ask your admin to update the seed.",
            seed_dir.display()
        );
    }

    // `:2414-2426` — a remote source must live inside the cache dir; a
    // corrupted value must not make the git leg run in the user's project.
    if !is_local_marketplace_source(&source) {
        let cache_dir = host.marketplaces_cache_dir();
        let resolved_cache = node_resolve_path(&cache_dir);
        let resolved_location = node_resolve_path(&install_location);
        if resolved_location != resolved_cache && !resolved_location.starts_with(&resolved_cache) {
            bail!(
                "Marketplace '{name}' has a corrupted installLocation ({}) — expected a path \
                 inside {}. This can happen after cross-platform path writes or manual edits to \
                 known_marketplaces.json. Run: claude plugin marketplace remove \"{name}\" and \
                 re-add it.",
                install_location.display(),
                cache_dir.display()
            );
        }
    }

    // `:2432-2464` — the official marketplace comes from the GCS mirror. A GCS
    // failure with the kill switch off throws (callers count a non-throwing
    // return as "updated"), otherwise git is the fallback.
    if name == OFFICIAL_MARKETPLACE_NAME {
        let cache_dir = host.marketplaces_cache_dir();
        if host.fetch_from_gcs(&install_location, &cache_dir).is_some() {
            config.insert(
                name.to_owned(),
                KnownMarketplace {
                    last_updated: Some(host.now_iso8601()),
                    ..entry.clone()
                },
            );
            host.save_known_marketplaces(config)?;
            return Ok(());
        }
        if !host.git_fallback_enabled() {
            bail!("Official marketplace GCS fetch failed and git fallback is disabled");
        }
        host.log_debug(
            "Official marketplace GCS failed; falling back to git",
            OfficialMarketplaceLogLevel::Warn,
        );
    }

    match source.get("source").and_then(Value::as_str) {
        Some("github" | "git") => {
            host.refresh_from_source(name, &source, &install_location, disable_credential_helper)?;
            // `:2526-2545` — the repository may have been restructured or
            // deprecated; the marketplace file must still be there.
            if host.validate_marketplace(&install_location).is_err() {
                let source_display =
                    if source.get("source").and_then(Value::as_str) == Some("github") {
                        source
                            .get("repo")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned()
                    } else {
                        redact_url_credentials(
                            source
                                .get("url")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        )
                    };
                let reason = if name == "claude-code-plugins" {
                    "We've deprecated \"claude-code-plugins\" in favor of \"claude-plugins-official\"."
                } else {
                    "This marketplace may have been deprecated or moved to a new location."
                };
                bail!(
                    "The marketplace.json file is no longer present in this repository.\n\n\
                     {reason}\nSource: {source_display}\n\n\
                     You can remove this marketplace with: claude plugin marketplace remove \"{name}\""
                );
            }
        }
        Some("url") => {
            // `:2546-2553` — re-download to the existing file. Legacy does not
            // re-validate the document on this arm.
            host.refresh_from_source(name, &source, &install_location, disable_credential_helper)?;
        }
        Some("file" | "directory") => {
            // `:2554-2558` — nothing to pull; only check the file is still a
            // valid marketplace.
            host.validate_marketplace(&install_location)?;
        }
        _ => bail!("Unsupported marketplace source type for refresh"),
    }

    config.insert(
        name.to_owned(),
        KnownMarketplace {
            last_updated: Some(host.now_iso8601()),
            ..entry.clone()
        },
    );
    host.save_known_marketplaces(config)?;
    host.log_debug(
        &format!("Successfully refreshed marketplace: {name}"),
        OfficialMarketplaceLogLevel::Debug,
    );
    Ok(())
}

/// The refresh pass of `autoUpdateMarketplacesAndPluginsInBackground`
/// (`pluginAutoupdate.ts:244-266`). Legacy runs `Promise.allSettled`; this runs
/// the same refreshes sequentially (one background thread, no shared state) and
/// logs the same per-marketplace warning and summary line.
///
/// Returns the number of failed refreshes, which is what the summary counts.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn refresh_auto_update_marketplaces(
    host: &mut dyn MarketplaceRefreshHost,
    marketplaces: &BTreeSet<String>,
) -> usize {
    let mut failures = 0;
    for name in marketplaces {
        if let Err(error) = refresh_marketplace(host, name, true) {
            let message = format!("{error:#}");
            host.log_debug(
                &format!("Plugin autoupdate: failed to refresh marketplace {name}: {message}"),
                OfficialMarketplaceLogLevel::Warn,
            );
            failures += 1;
        }
    }
    if failures > 0 {
        host.log_debug(
            &format!("Plugin autoupdate: {failures} marketplace refresh(es) failed"),
            OfficialMarketplaceLogLevel::Warn,
        );
    }
    failures
}

/// The production [`MarketplaceRefreshHost`].
///
/// `refresh_from_source` is the one leg with no implementation in this tree
/// (`cacheMarketplaceFromGit` / `cacheMarketplaceFromUrl`), so the caller
/// supplies it; everything else maps onto an existing function.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ProcessMarketplaceRefreshHost<'a> {
    config_root: PathBuf,
    env: PluginDirEnv,
    cached_growth_book_features: Option<Value>,
    fetch_from_gcs: Box<dyn FnMut(&Path, &Path) -> Option<String> + 'a>,
    refresh_from_source: Box<dyn FnMut(&str, &Value, &Path, bool) -> Result<()> + 'a>,
    io: ProcessHostIo<'a>,
}

impl<'a> ProcessMarketplaceRefreshHost<'a> {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(
        config_root: impl Into<PathBuf>,
        env: PluginDirEnv,
        cached_growth_book_features: Option<Value>,
        fetch_from_gcs: impl FnMut(&Path, &Path) -> Option<String> + 'a,
        refresh_from_source: impl FnMut(&str, &Value, &Path, bool) -> Result<()> + 'a,
    ) -> Self {
        Self::with_io(
            config_root,
            env,
            cached_growth_book_features,
            fetch_from_gcs,
            refresh_from_source,
            ProcessHostIo::production(),
        )
    }

    pub fn with_io(
        config_root: impl Into<PathBuf>,
        env: PluginDirEnv,
        cached_growth_book_features: Option<Value>,
        fetch_from_gcs: impl FnMut(&Path, &Path) -> Option<String> + 'a,
        refresh_from_source: impl FnMut(&str, &Value, &Path, bool) -> Result<()> + 'a,
        io: ProcessHostIo<'a>,
    ) -> Self {
        Self {
            config_root: config_root.into(),
            env,
            cached_growth_book_features,
            fetch_from_gcs: Box::new(fetch_from_gcs),
            refresh_from_source: Box::new(refresh_from_source),
            io,
        }
    }
}

impl MarketplaceRefreshHost for ProcessMarketplaceRefreshHost<'_> {
    fn load_known_marketplaces(&mut self) -> Result<BTreeMap<String, KnownMarketplace>> {
        read_known_marketplaces(&self.config_root)
    }

    fn save_known_marketplaces(
        &mut self,
        marketplaces: &BTreeMap<String, KnownMarketplace>,
    ) -> Result<()> {
        write_known_marketplaces(&self.config_root, marketplaces)
    }

    fn marketplaces_cache_dir(&mut self) -> PathBuf {
        marketplace_cache_dir(&self.config_root)
    }

    fn seed_dir(&mut self, install_location: &Path) -> Option<PathBuf> {
        seed_dir_for(&self.env, install_location)
    }

    fn fetch_from_gcs(&mut self, install_location: &Path, cache_dir: &Path) -> Option<String> {
        (self.fetch_from_gcs)(install_location, cache_dir)
    }

    fn git_fallback_enabled(&mut self) -> bool {
        official_marketplace_git_fallback_enabled(self.cached_growth_book_features.as_ref())
    }

    fn refresh_from_source(
        &mut self,
        name: &str,
        source: &Value,
        install_location: &Path,
        disable_credential_helper: bool,
    ) -> Result<()> {
        (self.refresh_from_source)(name, source, install_location, disable_credential_helper)
    }

    fn validate_marketplace(&mut self, install_location: &Path) -> Result<()> {
        load_marketplace_manifest(install_location).map(|_| ())
    }

    fn log_debug(&mut self, message: &str, level: OfficialMarketplaceLogLevel) {
        (self.io.log_debug)(message, level);
    }

    fn now_iso8601(&mut self) -> String {
        (self.io.now_iso8601)()
    }
}

// ===========================================================================
// marketplace source materialization — `cacheMarketplaceFromGit` /
// `cacheMarketplaceFromUrl` (marketplaceManager.ts:1084-1350) and the
// production hosts that wrap them
// ===========================================================================
//
// Until now the two hosts took `fetch_from_gcs`, `add_marketplace_source` and
// `refresh_from_source` as closures, so nothing in the tree actually cloned a
// marketplace: the decision machines were green and the production mount was
// missing (`.loop/24h-100/RESIDUALS.md` §D). The legs below are the production
// half, so `main.rs` only has to pass a config root and a cwd in.

/// `getCachePathForSource` (`marketplaceManager.ts:1355-1367`): the temporary
/// cache-directory name a source materializes under before it is renamed to
/// the manifest's own name. `url` and `git` have no derivable name in legacy
/// either, so they get the `temp_<ms>` spelling — which is why the rename step
/// below always runs for them.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn marketplace_cache_entry_name(source: &Value, now_ms: u64) -> String {
    match source.get("source").and_then(Value::as_str) {
        Some("github") => source
            .get("repo")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace('/', "-"),
        Some("npm") => source
            .get("package")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace('@', "")
            .replace('/', "-"),
        Some("file") => source
            .get("path")
            .and_then(Value::as_str)
            .map(|path| {
                Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().replace(".json", ""))
                    .unwrap_or_default()
            })
            .unwrap_or_default(),
        Some("directory") => source
            .get("path")
            .and_then(Value::as_str)
            .map(|path| {
                Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .unwrap_or_default(),
        _ => format!("temp_{now_ms}"),
    }
}

/// `gitSubmoduleUpdate` (`marketplaceManager.ts:609-644`): after a successful
/// pull, sync submodule working dirs so a marketplace that puts plugins in
/// submodules stays resolvable. Non-fatal by contract — legacy logs a warning
/// and continues — and skipped for sparse clones, which deliberately drop
/// `--recurse-submodules`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn git_submodule_update(
    git: &str,
    cwd: &Path,
    credential_args: &[String],
    report: &mut dyn FnMut(&str, OfficialMarketplaceLogLevel),
) {
    if !cwd.join(".gitmodules").is_file() {
        return;
    }
    let mut args = vec![
        "-c".to_owned(),
        "core.sshCommand=ssh -o BatchMode=yes -o StrictHostKeyChecking=yes".to_owned(),
    ];
    args.extend_from_slice(credential_args);
    for part in [
        "submodule",
        "update",
        "--init",
        "--recursive",
        "--depth",
        "1",
    ] {
        args.push(part.to_owned());
    }
    match run_git(git, &args, Some(cwd)) {
        Ok(result) if result.status_success => {}
        Ok(result) => report(
            &format!("git submodule update failed (non-fatal): {}", result.stderr),
            OfficialMarketplaceLogLevel::Warn,
        ),
        Err(error) => report(
            &format!("git submodule update failed (non-fatal): {error:#}"),
            OfficialMarketplaceLogLevel::Warn,
        ),
    }
}

/// `cacheMarketplaceFromGit` (`marketplaceManager.ts:1084-1178`).
///
/// Pull first — `gitPull` answers non-zero when `cache_path` is missing or has
/// no `.git`, which is the stat-before-operate TOCTOU check legacy avoids by
/// ordering the operations this way. On any pull failure the directory is
/// removed and re-cloned once; there is no internal retry loop beyond that.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn cache_marketplace_from_git(
    git_url: &str,
    cache_path: &Path,
    git_ref: Option<&str>,
    disable_credential_helper: bool,
    git_override: Option<&Path>,
    report: &mut dyn FnMut(&str, OfficialMarketplaceLogLevel),
) -> Result<()> {
    let git = resolve_git_executable(git_override)?;
    let credential_args: Vec<String> = if disable_credential_helper {
        vec!["-c".to_owned(), "credential.helper=".to_owned()]
    } else {
        Vec::new()
    };

    if cache_path.join(".git").is_dir() {
        let mut pull_args = credential_args.clone();
        pull_args.push("pull".to_owned());
        pull_args.push("origin".to_owned());
        match git_ref {
            Some(git_ref) => {
                // Explicit ref: `gitPull` fetches and checks out the ref before
                // pulling it, so a branch that appeared since the last clone is
                // visible. Any step failing falls through to the re-clone below,
                // which is what legacy does on a non-zero `gitPull`.
                let mut fetch = credential_args.clone();
                fetch.extend(["fetch".to_owned(), "origin".to_owned(), git_ref.to_owned()]);
                let mut checkout = credential_args.clone();
                checkout.extend(["checkout".to_owned(), git_ref.to_owned()]);
                pull_args.push(git_ref.to_owned());
                let fetched = run_git(&git, &fetch, Some(cache_path))?.status_success;
                let updated = fetched
                    && run_git(&git, &checkout, Some(cache_path))?.status_success
                    && run_git(&git, &pull_args, Some(cache_path))?.status_success;
                if updated {
                    git_submodule_update(&git, cache_path, &credential_args, report);
                    return Ok(());
                }
                report(
                    "git pull failed, will re-clone",
                    OfficialMarketplaceLogLevel::Warn,
                );
            }
            None => {
                pull_args.push("HEAD".to_owned());
                if run_git(&git, &pull_args, Some(cache_path))?.status_success {
                    git_submodule_update(&git, cache_path, &credential_args, report);
                    return Ok(());
                }
                report(
                    "git pull failed, will re-clone",
                    OfficialMarketplaceLogLevel::Warn,
                );
            }
        }
    }

    // `:1130-1149` — a stale or half-cloned directory blocks the clone, and the
    // failure message tells the user to delete it by hand (legacy's wording).
    if cache_path.exists() {
        remove_tree(cache_path).with_context(|| {
            format!(
                "Failed to clean up existing marketplace directory. Please manually delete the \
                 directory at {} and try again.",
                cache_path.display()
            )
        })?;
        report(
            &format!(
                "Found stale marketplace directory at {}, cleaning up to allow re-clone",
                cache_path.display()
            ),
            OfficialMarketplaceLogLevel::Warn,
        );
    }
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }

    // `gitClone` (`:803-843`): `--depth 1`, submodules on the non-sparse path,
    // fail-closed SSH, and no credential prompt.
    let mut args = vec![
        "-c".to_owned(),
        "core.sshCommand=ssh -o BatchMode=yes -o StrictHostKeyChecking=yes".to_owned(),
        "clone".to_owned(),
        "--depth".to_owned(),
        "1".to_owned(),
        "--recurse-submodules".to_owned(),
        "--shallow-submodules".to_owned(),
    ];
    if let Some(git_ref) = git_ref {
        args.push("--branch".to_owned());
        args.push(git_ref.to_owned());
    }
    args.push(git_url.to_owned());
    args.push(cache_path.to_string_lossy().into_owned());
    let clone = run_git(&git, &args, None)?;
    if !clone.status_success {
        // Best-effort: a partial tree is re-detected and removed next time.
        let _ = remove_tree(cache_path);
        bail!(
            "Failed to clone marketplace repository: {}",
            git_failure_text(&clone, git_url)
        );
    }
    Ok(())
}

/// `cacheMarketplaceFromUrl` (`marketplaceManager.ts:1256-1350`).
///
/// One conditional `User-Agent` last (`:1273-1277`), a 10 s timeout, legacy's
/// three named failures, then the document must pass the same
/// `PluginMarketplaceSchema` gate every reader uses —
/// [`parse_marketplace_manifest`] runs **before** the cache file is written, so
/// a rejected marketplace leaves nothing behind for the next reader to choke on.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn cache_marketplace_from_url(
    url: &str,
    cache_path: &Path,
    custom_headers: Option<&serde_json::Map<String, Value>>,
) -> Result<()> {
    let redacted = redact_url_credentials(url);
    let parsed =
        reqwest::Url::parse(url).with_context(|| format!("invalid marketplace URL: {url}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("marketplace URL must be an http(s) URL");
    }
    if !parsed.username().is_empty() {
        bail!("marketplace URL cannot contain embedded credentials");
    }
    let mut request = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(10_000))
        .build()
        .context("could not create the marketplace HTTP client")?
        .get(parsed)
        // Legacy attaches this last so a custom header cannot override it.
        .header(reqwest::header::USER_AGENT, "Claude-Code-Plugin-Manager");
    if let Some(headers) = custom_headers {
        for (name, value) in headers {
            let header_name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .with_context(|| format!("invalid marketplace header name: {name}"))?;
            let header_value = value
                .as_str()
                .context("marketplace header values must be strings")?
                .parse::<reqwest::header::HeaderValue>()
                .with_context(|| format!("invalid marketplace header value: {name}"))?;
            request = request.header(header_name, header_value);
        }
    }
    let response = request.send().map_err(|error| {
        if error.is_timeout() {
            anyhow::anyhow!(
                "Request timed out while downloading marketplace from {redacted}. The server may \
                 be slow or unreachable.\n\nTechnical details: {error}"
            )
        } else if error.is_connect() {
            anyhow::anyhow!(
                "Could not connect to {redacted}. Please check your internet connection and \
                 verify the URL is correct.\n\nTechnical details: {error}"
            )
        } else {
            anyhow::anyhow!("Failed to download marketplace from {redacted}: {error}")
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        bail!(
            "HTTP {status} error while downloading marketplace from {redacted}. The marketplace \
             file may not exist at this URL."
        );
    }
    let bytes = response.bytes().map_err(|error| {
        anyhow::anyhow!("Failed to download marketplace from {redacted}: {error}")
    })?;
    // `:1316-1332` — the document is validated **before** the cache is touched,
    // so a rejected marketplace leaves no file behind for the next reader to
    // choke on. Legacy validates `response.data`; this validates the same bytes
    // through the shared reader, which is the gate every consumer uses.
    let text = String::from_utf8(bytes.to_vec())
        .with_context(|| format!("marketplace URL returned non-UTF-8 bytes: {redacted}"))?;
    let value: Value = serde_json::from_str(&text)
        .with_context(|| format!("Invalid JSON from marketplace URL: {redacted}"))?;
    let root = cache_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    parse_marketplace_manifest(&value, root, cache_path.to_path_buf())
        .with_context(|| format!("Invalid marketplace schema from URL: {redacted}"))?;
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    write_atomic(cache_path, &serde_json::to_string_pretty(&value)?)?;
    Ok(())
}

/// `loadAndCacheMarketplace` (`marketplaceManager.ts:1433-1749`) for the
/// remote kinds, returning the `installLocation` it records.
///
/// The temporary name comes from [`marketplace_cache_entry_name`], the document
/// is re-read after materialization to learn the marketplace's **own** name,
/// and the temp path is renamed to `{cache}/{name}` — with the same strict
/// subdirectory guard legacy applies before the `rm` (`:1710-1720`). A rename
/// failure removes the temp tree rather than leaving two copies behind
/// (`:1750-1766`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn materialize_marketplace_source(
    cache_dir: &Path,
    source: &Value,
    git_override: Option<PathBuf>,
) -> Result<PathBuf> {
    let kind = source
        .get("source")
        .and_then(Value::as_str)
        .context("marketplace source is missing source kind")?;
    let git_ref = source.get("ref").and_then(Value::as_str);
    let mut quiet = |_: &str, _: OfficialMarketplaceLogLevel| {};
    fs::create_dir_all(cache_dir)
        .with_context(|| format!("could not create {}", cache_dir.display()))?;
    let temp_name = marketplace_cache_entry_name(source, now_millis());

    let temporary = match kind {
        "url" => {
            let url = source
                .get("url")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("URL marketplace source is missing url")?;
            let path = cache_dir.join(format!("{temp_name}.json"));
            let headers = source.get("headers").and_then(Value::as_object);
            cache_marketplace_from_url(url, &path, headers)?;
            path
        }
        "github" => {
            let repo = source
                .get("repo")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("GitHub marketplace source is missing repo")?;
            if !is_github_repo(repo) {
                bail!("Invalid GitHub repository format: {repo}. Expected format: owner/repo");
            }
            let ssh_url = format!("git@github.com:{repo}.git");
            let https_url = format!("https://github.com/{repo}.git");
            let path = cache_dir.join(&temp_name);
            // `:1466-1592` — remote mode has no SSH keys (CCR), so it goes
            // straight to HTTPS; otherwise the SSH probe picks the primary and
            // the other protocol is the single fallback.
            let primary_is_ssh = !crate::analytics::is_env_truthy(
                std::env::var("CLAUDE_CODE_REMOTE").ok().as_deref(),
            ) && github_ssh_likely_configured();
            let primary = if primary_is_ssh { &ssh_url } else { &https_url };
            let fallback = if primary_is_ssh { &https_url } else { &ssh_url };
            match cache_marketplace_from_git(
                primary,
                &path,
                git_ref,
                false,
                git_override.as_deref(),
                &mut quiet,
            ) {
                Ok(()) => {}
                Err(primary_error) => {
                    let _ = remove_tree(&path);
                    cache_marketplace_from_git(
                        fallback,
                        &path,
                        git_ref,
                        false,
                        git_override.as_deref(),
                        &mut quiet,
                    )
                    .with_context(|| format!("{primary_error:#}"))?;
                }
            }
            path
        }
        "git" => {
            let url = source
                .get("url")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("git marketplace source is missing url")?;
            validate_git_url(url)?;
            let path = cache_dir.join(&temp_name);
            cache_marketplace_from_git(
                url,
                &path,
                git_ref,
                false,
                git_override.as_deref(),
                &mut quiet,
            )?;
            path
        }
        other => bail!("marketplace source '{other}' has no production materialization"),
    };

    // `:1594-1615` — the manifest lives at the source's `path` when one is
    // given, else `.claude-plugin/marketplace.json` inside the materialized
    // tree. A `url` source is the document itself (legacy downloads exactly one
    // JSON file and reads it in place), so it has no nested manifest at all.
    let manifest_path = if kind == "url" {
        temporary.clone()
    } else {
        source
            .get("path")
            .and_then(Value::as_str)
            .map(|relative| {
                relative
                    .split('/')
                    .fold(temporary.clone(), |path, part| path.join(part))
            })
            .unwrap_or_else(|| temporary.join(".claude-plugin").join("marketplace.json"))
    };
    let manifest = load_marketplace_manifest(&manifest_path).with_context(|| {
        format!(
            "Failed to parse marketplace file at {}",
            manifest_path.display()
        )
    })?;
    let name = manifest.name.clone();
    let final_location = cache_dir.join(&name);
    if final_location != temporary {
        let resolved_final = node_resolve_path(&final_location);
        let resolved_cache = node_resolve_path(cache_dir);
        if resolved_final == resolved_cache || !resolved_final.starts_with(&resolved_cache) {
            let _ = remove_tree(&temporary);
            bail!("Marketplace name '{name}' resolves to a path outside the cache directory");
        }
        remove_tree(&final_location)?;
        if let Err(error) = fs::rename(&temporary, &final_location) {
            let _ = remove_tree(&temporary);
            return Err(error).with_context(|| {
                format!(
                    "Failed to finalize marketplace cache. Please manually delete the directory \
                     at {} if it exists and try again.",
                    final_location.display()
                )
            });
        }
    }
    Ok(final_location)
}

/// `isGitHubSshLikelyConfigured` (`marketplaceManager.ts:723-761`).
///
/// Fail-closed: `StrictHostKeyChecking=yes` means an unknown `github.com` host
/// key routes the user to HTTPS instead of silently populating `known_hosts`,
/// which is what blocks a network-level MITM on first contact. GitHub answers a
/// successful `-T` with exit 1 and "successfully authenticated"; any other
/// outcome (including the 3 s timeout or no `ssh` at all) means "use HTTPS".
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn github_ssh_likely_configured() -> bool {
    if !command_on_path("ssh") {
        return false;
    }
    let Ok(output) = std::process::Command::new("ssh")
        .args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=2",
            "-o",
            "StrictHostKeyChecking=yes",
            "git@github.com",
        ])
        .env("GIT_TERMINAL_PROMPT", GIT_TERMINAL_PROMPT)
        .env("GIT_ASKPASS", "")
        .stdin(std::process::Stdio::null())
        .output()
    else {
        return false;
    };
    if output.status.code() != Some(1) {
        return false;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    stdout.contains("successfully authenticated") || stderr.contains("successfully authenticated")
}

/// Register a marketplace that was materialized on disk, i.e. the config write
/// `addMarketplaceSource` performs after `loadAndCacheMarketplace`
/// (`marketplaceManager.ts:1913-1919`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn register_materialized_marketplace(
    config_root: &Path,
    source: &Value,
    install_location: &Path,
) -> Result<()> {
    let manifest = load_marketplace_manifest(install_location)?;
    let mut known = read_known_marketplaces(config_root)?;
    known.insert(
        manifest.name.clone(),
        KnownMarketplace {
            name: manifest.name,
            source: source.clone(),
            install_location: install_location.to_path_buf(),
            last_updated: Some(now_iso8601()),
            auto_update: None,
        },
    );
    write_known_marketplaces(config_root, &known)
}

/// The in-place update `refreshMarketplace` asks `cacheMarketplaceFromGit` /
/// `cacheMarketplaceFromUrl` for (`marketplaceManager.ts:2466-2561`).
///
/// The GitHub arm keeps legacy's SSH/HTTPS selection and its single fallback;
/// a `git` source uses its URL verbatim (no fallback is available there).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn refresh_marketplace_source(
    source: &Value,
    install_location: &Path,
    disable_credential_helper: bool,
    git_override: Option<&Path>,
    report: &mut dyn FnMut(&str, OfficialMarketplaceLogLevel),
) -> Result<()> {
    let kind = source
        .get("source")
        .and_then(Value::as_str)
        .context("marketplace source is missing source kind")?;
    let git_ref = source.get("ref").and_then(Value::as_str);
    match kind {
        "github" => {
            let repo = source
                .get("repo")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("GitHub marketplace source is missing repo")?;
            if !is_github_repo(repo) {
                bail!("Invalid GitHub repository format: {repo}. Expected format: owner/repo");
            }
            let ssh_url = format!("git@github.com:{repo}.git");
            let https_url = format!("https://github.com/{repo}.git");
            if crate::analytics::is_env_truthy(std::env::var("CLAUDE_CODE_REMOTE").ok().as_deref())
            {
                return cache_marketplace_from_git(
                    &https_url,
                    install_location,
                    git_ref,
                    disable_credential_helper,
                    git_override,
                    report,
                );
            }
            let ssh_configured = github_ssh_likely_configured();
            let primary = if ssh_configured { &ssh_url } else { &https_url };
            let fallback = if ssh_configured { &https_url } else { &ssh_url };
            if let Err(primary_error) = cache_marketplace_from_git(
                primary,
                install_location,
                git_ref,
                disable_credential_helper,
                git_override,
                report,
            ) {
                report(
                    &format!(
                        "Marketplace refresh failed with {} for {repo}, falling back to {}",
                        if ssh_configured { "SSH" } else { "HTTPS" },
                        if ssh_configured { "HTTPS" } else { "SSH" }
                    ),
                    OfficialMarketplaceLogLevel::Debug,
                );
                cache_marketplace_from_git(
                    fallback,
                    install_location,
                    git_ref,
                    disable_credential_helper,
                    git_override,
                    report,
                )
                .with_context(|| format!("{primary_error:#}"))?;
            }
            Ok(())
        }
        "git" => {
            let url = source
                .get("url")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("git marketplace source is missing url")?;
            validate_git_url(url)?;
            cache_marketplace_from_git(
                url,
                install_location,
                git_ref,
                disable_credential_helper,
                git_override,
                report,
            )
        }
        "url" => {
            let url = source
                .get("url")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .context("URL marketplace source is missing url")?;
            let headers = source.get("headers").and_then(Value::as_object);
            cache_marketplace_from_url(url, install_location, headers)
        }
        other => bail!("Unsupported marketplace source type for refresh: {other}"),
    }
}

/// The `addMarketplaceSource(OFFICIAL_MARKETPLACE_SOURCE)` leg the startup
/// check calls when the GCS mirror fails and git is the fallback: clone
/// `anthropics/claude-plugins-official` into `install_location` and register it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn add_official_marketplace_source(
    config_root: &Path,
    install_location: &Path,
    git_override: Option<PathBuf>,
) -> Result<()> {
    let source = official_marketplace_source();
    let repo = OFFICIAL_MARKETPLACE_REPO;
    let cache_dir = install_location
        .parent()
        .context("official marketplace install location has no parent")?;
    fs::create_dir_all(cache_dir)
        .with_context(|| format!("could not create {}", cache_dir.display()))?;
    let mut quiet = |_: &str, _: OfficialMarketplaceLogLevel| {};
    let ssh_url = format!("git@github.com:{repo}.git");
    let https_url = format!("https://github.com/{repo}.git");
    let primary_is_ssh =
        !crate::analytics::is_env_truthy(std::env::var("CLAUDE_CODE_REMOTE").ok().as_deref())
            && github_ssh_likely_configured();
    let primary = if primary_is_ssh { &ssh_url } else { &https_url };
    let fallback = if primary_is_ssh { &https_url } else { &ssh_url };
    if let Err(primary_error) = cache_marketplace_from_git(
        primary,
        install_location,
        None,
        false,
        git_override.as_deref(),
        &mut quiet,
    ) {
        let _ = remove_tree(install_location);
        cache_marketplace_from_git(
            fallback,
            install_location,
            None,
            false,
            git_override.as_deref(),
            &mut quiet,
        )
        .with_context(|| format!("{primary_error:#}"))?;
    }
    register_materialized_marketplace(config_root, &source, install_location)
}

/// `fetchOfficialMarketplaceFromGcs` wired to the production transport, which
/// is exactly what the startup host's `fetch_from_gcs` leg needs.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn fetch_official_marketplace_from_gcs_production(
    install_location: &Path,
    cache_dir: &Path,
    log_debug: &mut dyn FnMut(&str, OfficialMarketplaceLogLevel),
) -> Option<String> {
    match ReqwestMarketplaceGcsTransport::new() {
        Ok(mut transport) => {
            let fetch = fetch_official_marketplace_from_gcs(
                install_location,
                cache_dir,
                &mut transport,
                log_debug,
            );
            fetch.sha
        }
        Err(error) => {
            log_debug(
                &format!("Official marketplace GCS fetch failed: {error:#}"),
                OfficialMarketplaceLogLevel::Warn,
            );
            None
        }
    }
}

impl ProcessOfficialMarketplaceStartupHost<'static> {
    /// The startup host `REPL.tsx:800` mounts, with every leg on the real
    /// process: the GCS mirror, the git fallback, the config document, the
    /// clock and the log sinks. `main.rs` builds this and calls
    /// [`run_official_marketplace_startup_check`].
    ///
    /// Both remote legs log through [`ProcessHostIo`] rather than reaching for
    /// `diagnostics` directly, so a caller that swaps the sinks keeps the
    /// GCS-failure and git-fallback warnings on the same channel as the rest of
    /// the state machine's output.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn production(
        config_root: PathBuf,
        paths: crate::config::SettingsPaths,
        policy: Option<Value>,
        cached_growth_book_features: Option<Value>,
    ) -> Self {
        let git_root = config_root.clone();
        Self::with_io(
            config_root,
            paths,
            policy,
            cached_growth_book_features,
            |install_location, cache_dir| {
                fetch_official_marketplace_from_gcs_production(
                    install_location,
                    cache_dir,
                    &mut |message, level| {
                        let message = crate::error_log::redact_credentials(message);
                        crate::diagnostics::log_for_debugging(&message, level.to_diagnostics());
                    },
                )
            },
            move |install_location| {
                add_official_marketplace_source(&git_root, install_location, None)
            },
            ProcessHostIo::production(),
        )
    }
}

impl ProcessMarketplaceRefreshHost<'static> {
    /// The refresh host the background autoupdate pass mounts, with the
    /// production GCS mirror, git/url materialization and process sinks.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn production(
        config_root: PathBuf,
        env: PluginDirEnv,
        cached_growth_book_features: Option<Value>,
    ) -> Self {
        Self::with_io(
            config_root,
            env,
            cached_growth_book_features,
            |install_location, cache_dir| {
                fetch_official_marketplace_from_gcs_production(
                    install_location,
                    cache_dir,
                    &mut |message, level| {
                        let message = crate::error_log::redact_credentials(message);
                        crate::diagnostics::log_for_debugging(&message, level.to_diagnostics());
                    },
                )
            },
            |_name, source, install_location, disable_credential_helper| {
                refresh_marketplace_source(
                    source,
                    install_location,
                    disable_credential_helper,
                    None,
                    &mut |message, level| {
                        let message = crate::error_log::redact_credentials(message);
                        crate::diagnostics::log_for_debugging(&message, level.to_diagnostics());
                    },
                )
            },
            ProcessHostIo::production(),
        )
    }
}

// ===========================================================================
// LSP plugin recommendation pipeline — lspRecommendation.ts
// ===========================================================================

/// `MAX_IGNORED_COUNT` (`lspRecommendation.ts:43`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_IGNORED_LSP_RECOMMENDATIONS: u32 = 5;

/// `isOfficialMarketplace` (`lspRecommendation.ts:48-50`): the lowercased name
/// is in `ALLOWED_OFFICIAL_MARKETPLACE_NAMES` (`schemas.ts:19-28`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_official_marketplace(name: &str) -> bool {
    ALLOWED_OFFICIAL_MARKETPLACE_NAMES.contains(&name.to_lowercase().as_str())
}

/// `LspPluginInfo` (`lspRecommendation.ts:160-166`) as the marketplace scan
/// produces it: an entry name/description plus the inline LSP info.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LspRecommendationCandidate {
    pub plugin_id: String,
    pub plugin_name: String,
    pub marketplace_name: String,
    pub description: Option<String>,
    pub extensions: BTreeSet<String>,
    pub command: String,
}

/// `LspPluginRecommendation` (`lspRecommendation.ts:29-38`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LspPluginRecommendation {
    pub plugin_id: String,
    pub plugin_name: String,
    pub marketplace_name: String,
    pub description: Option<String>,
    pub is_official: bool,
    pub extensions: Vec<String>,
    pub command: String,
}

/// `extname(filePath).toLowerCase()` (`lspRecommendation.ts:233`): the last
/// dot of the basename with its leading dot, or `None` when there is no dot
/// or the basename starts with it (Node's `extname` ignores a leading dot).
/// Both separators are accepted because this CLI is Windows-targeted.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn recommendation_extension(file_path: &str) -> Option<String> {
    let name = file_path.rsplit(['/', '\\']).next().unwrap_or(file_path);
    let dot = name.rfind('.')?;
    (dot > 0).then(|| name[dot..].to_lowercase())
}

/// `isLspRecommendationsDisabled` (`lspRecommendation.ts:351-360`): explicit
/// disable wins, otherwise the ignored count hitting the threshold does.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_lsp_recommendations_disabled(disabled: bool, ignored_count: u32) -> bool {
    disabled || ignored_count >= MAX_IGNORED_LSP_RECOMMENDATIONS
}

/// `addToNeverSuggest`'s list update (`lspRecommendation.ts:307-322`): append
/// unless already present, preserving order. `false` means the config did not
/// change.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn add_lsp_never_plugin(never: &mut Vec<String>, plugin_id: &str) -> bool {
    if never.iter().any(|existing| existing == plugin_id) {
        return false;
    }
    never.push(plugin_id.to_owned());
    true
}

/// `incrementIgnoredCount` (`lspRecommendation.ts:328-340`): the stored count
/// plus one, saturating at `u32::MAX` (legacy is unbounded; the threshold is
/// five, so the clamp is unreachable in practice).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn increment_lsp_ignored_count(count: u32) -> u32 {
    count.saturating_add(1)
}

/// `getMatchingLspPlugins` (`lspRecommendation.ts:218-303`) minus the
/// marketplace scan and config reads, which the caller owns.
///
/// Filters, in legacy order: global disable, the file's extension, the
/// never-suggest list, an installed id at any scope, and the injected binary
/// probe. Official-marketplace recommendations are sorted first; the sort is
/// stable, so marketplace order survives within each group.
///
/// Deviations: `extensions` is a `BTreeSet` here, so the returned list is
/// sorted rather than legacy's Set insertion order; candidate order is the
/// caller's marketplace order, which legacy likewise preserves.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn lsp_recommendations_for_file(
    file_path: &str,
    candidates: &[LspRecommendationCandidate],
    installed: &InstalledPlugins,
    never: &[String],
    disabled: bool,
    ignored_count: u32,
    binary_installed: impl Fn(&str) -> bool,
) -> Vec<LspPluginRecommendation> {
    if is_lsp_recommendations_disabled(disabled, ignored_count) {
        return Vec::new();
    }
    let Some(extension) = recommendation_extension(file_path) else {
        return Vec::new();
    };
    let mut recommendations = candidates
        .iter()
        .filter(|candidate| candidate.extensions.contains(&extension))
        .filter(|candidate| !never.iter().any(|id| id == &candidate.plugin_id))
        .filter(|candidate| !installed.is_installed(&candidate.plugin_id))
        .filter(|candidate| binary_installed(&candidate.command))
        .map(|candidate| LspPluginRecommendation {
            plugin_id: candidate.plugin_id.clone(),
            plugin_name: candidate.plugin_name.clone(),
            marketplace_name: candidate.marketplace_name.clone(),
            description: candidate.description.clone(),
            is_official: is_official_marketplace(&candidate.marketplace_name),
            extensions: candidate.extensions.iter().cloned().collect(),
            command: candidate.command.clone(),
        })
        .collect::<Vec<_>>();
    recommendations.sort_by_key(|recommendation| !recommendation.is_official);
    recommendations
}

// ===========================================================================
// appended implementations end here; `mod tests` follows at end of file
// ===========================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::time::Duration;

    fn write_marketplace(root: &Path, name: &str, plugins: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        fs::write(
            dir.join(".claude-plugin/marketplace.json"),
            format!(r#"{{"name":"{name}","owner":{{"name":"tester"}},"plugins":[{plugins}]}}"#),
        )
        .unwrap();
        dir
    }

    /// Writes `manifest_body` (the JSON object *contents*, no braces) as the
    /// plugin manifest under a fresh temp dir and loads it.
    fn load_manifest_with(body: &str) -> (tempfile::TempDir, PluginDescriptor) {
        load_manifest_with_paths(body, &[])
    }

    /// [`load_manifest_with`] plus the plugin-root entries the manifest
    /// declares. An entry ending in `/` (or `.`) becomes a directory, anything
    /// else a small Markdown file.
    ///
    /// Needed since array-form paths are resolved instead of being assumed to
    /// exist: a declared path that is absent is now (correctly) skipped, so a
    /// fixture that wants its component to survive has to create it.
    fn load_manifest_with_paths(
        body: &str,
        entries: &[&str],
    ) -> (tempfile::TempDir, PluginDescriptor) {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join(".claude-plugin");
        fs::create_dir_all(&plugin).unwrap();
        fs::write(plugin.join("plugin.json"), format!("{{{body}}}")).unwrap();
        for entry in entries {
            let path = root.path().join(entry);
            if entry.ends_with('/') || entry.ends_with('.') {
                fs::create_dir_all(&path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, "---\ndescription: Fixture\n---\nFixture body\n").unwrap();
            }
        }
        let descriptor =
            load(root.path()).unwrap_or_else(|error| panic!("load failed for {body}: {error}"));
        (root, descriptor)
    }

    #[test]
    fn declared_plugin_permissions_are_display_only_and_restrict_nothing() {
        // The security question this lane was opened for, answered by test
        // rather than by argument: a plugin that declares a restrictive
        // `permissions` set must parse *identically* to one that declares
        // nothing, because the key is not a legacy manifest field at all
        // (`PluginManifestSchema` has no `permissions` sub-schema; unknown
        // top-level keys are stripped, `schemas.ts:875-882`). Nothing
        // downstream can restrict on a value legacy throws away.
        // `hooks` is declared inline (an object) rather than as a path string:
        // `relative_component` marks a path form Unavailable when the file is
        // absent, which is orthogonal to what this test pins.
        let components = r#""commands":["./commands/a.md"],"agents":["./agents/b.md"],"skills":["./skills/c/"],"hooks":{"PreToolUse":[]},"mcpServers":{"demo":{"command":"x"}}"#;
        // The declared paths must exist: an array entry that is absent is
        // skipped rather than falling back to a default directory.
        let declared = ["commands/a.md", "agents/b.md", "skills/c/"];
        let (_guarded_root, guarded) = load_manifest_with_paths(
            &format!(r#""name":"demo","permissions":["Bash(git *)"]"#),
            &[],
        );
        assert!(
            guarded.permissions.iter().any(|p| p == "Bash(git *)"),
            "the raw declaration is still echoed for display"
        );
        let (_plain_root, plain) = load_manifest_with_paths(&format!(r#""name":"demo""#), &[]);
        // NB: the temp dirs must be *named* bindings, not `_` — a bare `_`
        // drops the `TempDir` at the end of the `let`, deleting the plugin
        // root out from under the descriptor.
        let (_full_guarded_root, full_guarded) = load_manifest_with_paths(
            &format!(r#""name":"demo","permissions":["Bash(git *)"],{components}"#),
            &declared,
        );
        let (_full_plain_root, full_plain) =
            load_manifest_with_paths(&format!(r#""name":"demo",{components}"#), &declared);

        // Same plugin, same components: the declaration changes nothing but the
        // echoed string. (Compare components, not descriptors — `root` and
        // `manifest` legitimately differ between the two temp dirs.)
        assert_eq!(
            full_guarded.components, full_plain.components,
            "declaring permissions must not alter parsing of any component"
        );
        assert_eq!(
            full_guarded.components.len(),
            5,
            "fixture must actually declare five components to compare them: {:?}",
            full_guarded.components
        );
        assert!(
            full_plain.permissions.is_empty(),
            "no declaration parses to an empty list"
        );
        assert_eq!(
            full_guarded.permissions,
            vec!["Bash(git *)".to_owned()],
            "the only difference between the two loads is the echoed string"
        );
        for descriptor in [&full_guarded, &full_plain] {
            for kind in ["commands", "agents", "skills", "hooks", "mcp"] {
                let component = descriptor
                    .components
                    .iter()
                    .find(|component| component.kind == kind)
                    .unwrap_or_else(|| panic!("missing {kind} component"));
                assert!(
                    matches!(component.availability, ComponentAvailability::Available),
                    "{kind} must stay available regardless of declared permissions: {:?}",
                    component.availability
                );
            }
            assert_eq!(
                load_plugin_mcp_servers(descriptor).unwrap().len(),
                1,
                "MCP activation is identical with and without a permission declaration"
            );
        }
        // Sanity: the two no-component loads also agree, so the comparison
        // above isn't passing on an accident of the fixture.
        assert_eq!(plain.permissions, Vec::<String>::new());
        assert!(guarded.components.is_empty());
    }

    /// Writes a plugin under `<project>/.claude/plugins/<name>` and returns the
    /// project root — the layout `command_registry::discover_plugin_commands_with_dirs`
    /// and `agents::load_plugin_agents` walk.
    fn project_with_plugin(
        name: &str,
        manifest: &str,
        files: &[(&str, &str)],
    ) -> tempfile::TempDir {
        let project = tempfile::tempdir().unwrap();
        let plugin = project.path().join(".claude/plugins").join(name);
        fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
        fs::write(plugin.join(".claude-plugin/plugin.json"), manifest).unwrap();
        for (relative, contents) in files {
            let path = plugin.join(relative);
            if relative.ends_with('/') {
                fs::create_dir_all(&path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, contents).unwrap();
            }
        }
        project
    }

    fn command_names(project: &Path) -> Vec<String> {
        crate::command_registry::discover_plugin_commands_with_dirs(project, &[])
            .into_iter()
            .map(|command| command.name)
            .collect()
    }

    #[test]
    fn array_command_paths_are_loaded_and_the_default_directory_is_not() {
        // The measured bug: `relative_component` did `value.as_str()`, so this
        // array fell through to the DEFAULT `commands/` directory. The fixture
        // ships a decoy `commands/default.md` to make the two behaviours
        // distinguishable by name, not just by count.
        //
        // The entries are directories, not single `.md` files, because the Rust
        // command walker only descends directories
        // (`command_registry.rs:955`, `is_regular_directory`); see
        // `file_entries_are_parsed_but_the_markdown_walkers_only_read_directories`
        // for that pre-existing gap, pinned separately.
        let project = project_with_plugin(
            "demo",
            r#"{"name":"demo","commands":["./extra-a/","./extra-b/"]}"#,
            &[
                ("extra-a/a.md", "---\ndescription: A\n---\nA body\n"),
                ("extra-b/b.md", "---\ndescription: B\n---\nB body\n"),
                ("commands/default.md", "---\ndescription: D\n---\nD body\n"),
            ],
        );
        assert_eq!(
            command_names(project.path()),
            ["demo:a".to_owned(), "demo:b".to_owned()],
            "both listed paths load, in manifest order, and the default directory does not"
        );

        // The string form is unchanged: one component, one directory walked.
        let single = project_with_plugin(
            "single",
            r#"{"name":"single","commands":"./extra-a/"}"#,
            &[
                ("extra-a/a.md", "---\ndescription: A\n---\nA body\n"),
                ("commands/default.md", "---\ndescription: D\n---\nD body\n"),
            ],
        );
        assert_eq!(
            command_names(single.path()),
            ["single:a".to_owned()],
            "the string form is unchanged"
        );

        // Absent key: `load` emits no `commands` component at all, and
        // `command_registry` has no default-root fallback (unlike
        // `agents::plugin_agent_roots` and `output_styles::plugin_styles`), so
        // the default directory is NOT scanned. That is today's behaviour and
        // this change neither relies on nor alters it; see
        // `absent_keys_do_not_reach_the_default_directory_for_every_kind`.
        let bare = project_with_plugin(
            "bare",
            r#"{"name":"bare"}"#,
            &[("commands/default.md", "---\ndescription: D\n---\nD body\n")],
        );
        assert!(
            command_names(bare.path()).is_empty(),
            "an absent key still emits no component, as before this change"
        );
    }

    #[test]
    fn absent_keys_do_not_reach_the_default_directory_for_every_kind() {
        // Documents, for the array work above, that "absent key -> default
        // directory" is NOT what `load` does for any kind: a component exists
        // only when its manifest key does (`plugins::load`), and each consumer
        // decides separately whether to fall back. Two of them do
        // (`agents::plugin_agent_roots`, `output_styles::plugin_styles`), the
        // command registry and the skill panel do not. Both halves are pinned
        // here so a later change to the fallback is a visible test change
        // rather than a silent behaviour shift underneath this fix.
        let project = project_with_plugin(
            "bare",
            r#"{"name":"bare"}"#,
            &[
                ("commands/default.md", "---\ndescription: D\n---\nD body\n"),
                (
                    "agents/decoy.md",
                    "---\nname: decoy\ndescription: D\n---\nD.\n",
                ),
                (
                    "skills/decoy/SKILL.md",
                    "---\nname: decoy\ndescription: D\n---\nD.\n",
                ),
                (
                    "output-styles/decoy.md",
                    "---\nname: decoy\ndescription: D\n---\nD.\n",
                ),
            ],
        );
        let descriptor = load(&project.path().join(".claude/plugins/bare")).unwrap();
        assert!(
            descriptor.components.is_empty(),
            "no manifest key, no component: {:?}",
            descriptor.components
        );
        // Commands and skills: no fallback, nothing loads.
        assert!(command_names(project.path()).is_empty());
        assert!(plugin_skills(&descriptor).unwrap().is_empty());
        // Agents: `plugin_agent_roots` falls back to the physical `agents/`.
        assert_eq!(
            crate::agents::load_plugin_agents(&[project.path().join(".claude/plugins")])
                .iter()
                .map(|agent| agent.agent_type.clone())
                .collect::<Vec<_>>(),
            ["decoy".to_owned()]
        );
    }

    #[test]
    fn the_same_array_path_twice_loads_once() {
        let project = project_with_plugin(
            "demo",
            r#"{"name":"demo","commands":["./extra-a/","./extra-a/","./extra-a/"]}"#,
            &[("extra-a/a.md", "---\ndescription: A\n---\nA body\n")],
        );
        let report = discover(&[project.path().join(".claude/plugins")]);
        assert_eq!(report.diagnostics, Vec::new().as_slice(), "{report:?}");
        let commands: Vec<_> = report.plugins[0]
            .components
            .iter()
            .filter(|component| component.kind == "commands")
            .collect();
        assert_eq!(
            commands.len(),
            1,
            "duplicates collapse on the resolved path before they become components: {commands:?}"
        );
        assert_eq!(commands[0].source, "./extra-a/", "the first listing wins");
        assert_eq!(command_names(project.path()), ["demo:a".to_owned()]);
    }

    #[test]
    fn a_missing_array_entry_is_skipped_without_failing_the_plugin() {
        // Legacy's `validatePluginPaths` records a `path-not-found` *error* and
        // keeps loading everything else (`pluginLoader.ts:1287-1303`); it never
        // throws and never falls back to the default directory.
        let project = project_with_plugin(
            "demo",
            r#"{"name":"demo","commands":["./extra-a/","./extra-missing/"]}"#,
            &[("extra-a/a.md", "---\ndescription: A\n---\nA body\n")],
        );
        let report = discover(&[project.path().join(".claude/plugins")]);
        assert!(
            report.diagnostics.is_empty(),
            "a missing declared path must not drop the plugin: {:?}",
            report.diagnostics
        );
        assert_eq!(report.plugins.len(), 1);
        assert_eq!(
            command_names(project.path()),
            ["demo:a".to_owned()],
            "the entry that exists still loads"
        );

        // All entries missing: nothing is emitted, and the default directory is
        // still not read (the manifest declared the key).
        let none = project_with_plugin(
            "none",
            r#"{"name":"none","commands":["./extra-missing/"]}"#,
            &[("commands/default.md", "---\ndescription: D\n---\nD body\n")],
        );
        assert!(
            command_names(none.path()).is_empty(),
            "a declared key never falls back to commands/: {:?}",
            command_names(none.path())
        );
    }

    #[test]
    fn array_agent_paths_are_loaded_by_the_agent_loader() {
        // `agents` accepts only `./x.md` paths (`RelativeMarkdownPath`), never a
        // directory, so the declared form names the two files.
        let project = project_with_plugin(
            "demo",
            r#"{"name":"demo","agents":["./extra-a/reviewer.md","./extra-b/auditor.md"]}"#,
            &[
                (
                    "extra-a/reviewer.md",
                    "---\nname: reviewer\ndescription: Reviews code\n---\nReview.\n",
                ),
                (
                    "extra-b/auditor.md",
                    "---\nname: auditor\ndescription: Audits code\n---\nAudit.\n",
                ),
                (
                    "agents/decoy.md",
                    "---\nname: decoy\ndescription: Default dir agent\n---\nDecoy.\n",
                ),
            ],
        );
        let agents = crate::agents::load_plugin_agents(&[project.path().join(".claude/plugins")]);
        let mut names: Vec<_> = agents
            .iter()
            .map(|agent| agent.agent_type.clone())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["auditor".to_owned(), "reviewer".to_owned()],
            "the listed agent files load and the decoy agents/ directory does not"
        );
        assert!(
            agents
                .iter()
                .all(|agent| agent.source == crate::agents::AgentSource::Plugin)
        );
    }

    #[test]
    fn file_entries_load_through_both_spellings() {
        // This test was written as a PIN ON A GAP — its own comment asked for "a
        // later loader fix has a failing assertion to turn green". r69-compfile
        // was that fix: the markdown walkers now accept a single `.md` entry
        // (`loadPluginCommands.ts:495-520`, `loadPluginAgents.ts:280-300`), so the
        // two "contributes nothing" assertions are now the opposite claim.
        //
        // Kept in the same shape, because the first half is still worth pinning:
        // the manifest layer must emit one component per listed FILE, and the
        // paths must be the ones the manifest wrote.
        let project = project_with_plugin(
            "demo",
            r#"{"name":"demo","commands":["./extra/a.md","./extra/b.md"],"agents":["./extra/r.md"]}"#,
            &[
                ("extra/a.md", "---\ndescription: A\n---\nA body\n"),
                ("extra/b.md", "---\ndescription: B\n---\nB body\n"),
                ("extra/r.md", "---\nname: r\ndescription: R\n---\nR.\n"),
            ],
        );
        let report = discover(&[project.path().join(".claude/plugins")]);
        let sources: Vec<_> = report.plugins[0]
            .components
            .iter()
            .filter(|component| component.kind == "commands")
            .map(|component| component.source.as_str())
            .collect();
        assert_eq!(sources, ["./extra/a.md", "./extra/b.md"]);
        assert!(report.plugins[0].components.iter().any(|component| {
            component.kind == "agents"
                && component.source == "./extra/r.md"
                && matches!(component.availability, ComponentAvailability::Available)
        }));

        // The loaders now contribute both commands and the agent named by file.
        assert_eq!(command_names(project.path()), ["demo:a", "demo:b"]);
        let agents = crate::agents::load_plugin_agents(&[project.path().join(".claude/plugins")]);
        assert!(
            agents.iter().any(|agent| agent.agent_type == "r"),
            "the file-named agent must load: {:?}",
            agents
                .iter()
                .map(|agent| &agent.agent_type)
                .collect::<Vec<_>>()
        );

        // And the STRING form reaches the same place, which is what made the old
        // gap a pre-existing one rather than an array-form defect.
        let single = project_with_plugin(
            "single",
            r#"{"name":"single","commands":"./extra/a.md"}"#,
            &[("extra/a.md", "---\ndescription: A\n---\nA body\n")],
        );
        let descriptor = discover(&[single.path().join(".claude/plugins")]);
        assert_eq!(descriptor.plugins[0].components[0].source, "./extra/a.md");
        assert!(matches!(
            descriptor.plugins[0].components[0].availability,
            ComponentAvailability::Available
        ));
        assert_eq!(command_names(single.path()), ["single:a"]);
    }

    #[test]
    fn array_skill_paths_are_loaded_by_the_skill_loader() {
        let project = project_with_plugin(
            "demo",
            r#"{"name":"demo","skills":["./extra-skills/"]}"#,
            &[
                (
                    "extra-skills/one/SKILL.md",
                    "---\nname: one\ndescription: First skill\n---\nOne.\n",
                ),
                (
                    "extra-skills/two/SKILL.md",
                    "---\nname: two\ndescription: Second skill\n---\nTwo.\n",
                ),
                (
                    "skills/decoy/SKILL.md",
                    "---\nname: decoy\ndescription: Default dir skill\n---\nDecoy.\n",
                ),
            ],
        );
        let descriptor = load(&project.path().join(".claude/plugins/demo")).unwrap();
        let mut names: Vec<_> = plugin_skills(&descriptor)
            .unwrap()
            .into_iter()
            .map(|skill| skill.metadata.name)
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["one".to_owned(), "two".to_owned()],
            "skills listed as an array are discovered; the default skills/ directory is not"
        );
    }

    #[test]
    fn array_output_style_paths_become_components_and_missing_ones_do_not() {
        let (_root, descriptor) = load_manifest_with_paths(
            r#""name":"styles","outputStyles":["./styles/one.md","./styles/missing.md"]"#,
            &["styles/one.md"],
        );
        let sources: Vec<_> = descriptor
            .components
            .iter()
            .filter(|component| component.kind == "outputStyles")
            .map(|component| component.source.as_str())
            .collect();
        assert_eq!(
            sources,
            ["./styles/one.md"],
            "only the listed path that exists becomes a component"
        );
    }

    #[test]
    fn plugin_without_declared_permissions_loads_every_component() {
        // Default-deny regression guard. A gate that treats an absent
        // `permissions` key as "nothing allowed" bricks every working plugin
        // install in the wild (the overwhelming majority declare nothing).
        // This fixture declares nothing and must still light up everything.
        let (_root, descriptor) = load_manifest_with_paths(
            r#""name":"bare","commands":["./commands/a.md"],"agents":["./agents/b.md"],"skills":["./skills/c/"],"mcpServers":{"demo":{"command":"x"}}"#,
            &["commands/a.md", "agents/b.md", "skills/c/"],
        );
        assert_eq!(descriptor.permissions, Vec::<String>::new());
        assert_eq!(
            descriptor.components.len(),
            4,
            "{:?}",
            descriptor.components
        );
        assert!(
            descriptor.components.iter().all(|component| matches!(
                component.availability,
                ComponentAvailability::Available
            ))
        );
        assert_eq!(load_plugin_mcp_servers(&descriptor).unwrap().len(), 1);
        // And discovery still surfaces it — a dropped plugin is the brick.
        let report = discover(&[descriptor.root.clone()]);
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        assert_eq!(report.plugins.len(), 1);
    }

    #[test]
    fn malformed_permissions_degrade_leniently_like_legacy_strip() {
        // Legacy strips an unknown top-level key without inspecting its shape,
        // so no manifest of any `permissions` shape can fail a legacy load.
        // Before this fix `"permissions":"read"` returned Err here, and
        // `discover` turned that into a plugin dropped from the listing
        // (`:655-660`) — a hard failure legacy does not have. Lenient discard
        // matches legacy and is safe precisely because nothing is gated.
        for body in [
            r#""name":"p","permissions":"read""#,
            r#""name":"p","permissions":{"read":true}"#,
            r#""name":"p","permissions":[123,null,["nested"],"ok"]"#,
            r#""name":"p","permissions":true"#,
            r#""name":"p","permissions":null"#,
        ] {
            let (_root, descriptor) = load_manifest_with(body);
            assert_eq!(
                descriptor.permissions,
                if body.contains("\"ok\"") {
                    vec!["ok".to_owned()]
                } else {
                    Vec::<String>::new()
                },
                "{body}"
            );
            let report = discover(&[descriptor.root.clone()]);
            assert!(
                report.diagnostics.is_empty(),
                "{body}: {:?}",
                report.diagnostics
            );
            assert_eq!(report.plugins.len(), 1, "{body} must stay loadable");
        }
    }

    #[test]
    fn load_validates_and_reports_components_without_activating_them() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join(".claude-plugin");
        fs::create_dir_all(&plugin).unwrap();
        fs::write(plugin.join("plugin.json"), r#"{"name":"demo-plugin","version":"1.0.0","permissions":["read"],"commands":["./commands/a.md"],"mcpServers":{"demo":{"command":"x"}}}"#).unwrap();
        let descriptor = load(root.path()).unwrap();
        assert_eq!(descriptor.name, "demo-plugin");
        assert_eq!(descriptor.permissions, vec!["read"]);
        // MCP activation is implemented for stdio/HTTP/SSE, so an inline
        // `mcpServers` object is loadable rather than merely declarable.
        assert!(
            descriptor
                .components
                .iter()
                .any(|component| component.kind == "mcp"
                    && matches!(component.availability, ComponentAvailability::Available))
        );
        assert_eq!(load_plugin_mcp_servers(&descriptor).unwrap().len(), 1);
    }
    #[test]
    fn discovery_collects_errors_and_duplicate_names() {
        let root = tempfile::tempdir().unwrap();
        for name in ["one", "two"] {
            let dir = root.path().join(name).join(".claude-plugin");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("plugin.json"), r#"{"name":"same"}"#).unwrap();
        }
        let report = discover(&[root.path().to_path_buf()]);
        assert_eq!(report.plugins.len(), 1);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.message.contains("duplicate"))
        );
    }
    #[test]
    fn plugin_skill_invocation_requires_local_skill_directory() {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(".claude-plugin");
        let skill = root.path().join("skills/review");
        fs::create_dir_all(&manifest).unwrap();
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            manifest.join("plugin.json"),
            r#"{"name":"demo","skills":"./skills/"}"#,
        )
        .unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: review\nallowed-tools: Read\n---\nCheck $ARGUMENTS",
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let invocation = invoke_plugin_skill(&plugin, "review", "lib.rs").unwrap();
        assert_eq!(invocation.name, "demo:review");
        assert_eq!(invocation.prompt, "Check lib.rs");
        assert_eq!(invocation.allowed_tools, ["Read"]);
    }

    #[test]
    fn local_stdio_mcp_servers_load_from_manifest_and_mcp_file() {
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{
                "name":"demo",
                "mcpServers":{
                    "inline":{"command":"demo-server","args":["--stdio"],"env":{"TOKEN":"value"}}
                }
            }"#,
        )
        .unwrap();
        fs::write(
            root.path().join(".mcp.json"),
            r#"{"mcpServers":{"file":{"command":"file-server"}}}"#,
        )
        .unwrap();

        let plugin = load(root.path()).unwrap();
        let configs = load_stdio_mcp_configs(&plugin).unwrap();
        assert_eq!(configs.len(), 2);
        assert_eq!(configs[0].name, "plugin:demo:file");
        assert_eq!(configs[0].transport.command, "file-server");
        assert_eq!(configs[1].name, "plugin:demo:inline");
        assert_eq!(configs[1].transport.args, ["--stdio"]);
        assert_eq!(configs[1].transport.env["TOKEN"], "value");
        validate_prompt_activation(&plugin).unwrap();
    }

    #[test]
    fn plugin_mcp_servers_support_http_and_sse_transports() {
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"remote","mcpServers":{
                "http":{"type":"http","url":"https://example.test/mcp"},
                "events":{"type":"sse","url":"https://example.test/sse"}
            }}"#,
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let entries = load_plugin_mcp_servers(&plugin).unwrap();
        let labels: BTreeMap<String, &'static str> = entries
            .iter()
            .map(|entry| (entry.name().to_owned(), entry.transport_label()))
            .collect();
        assert_eq!(labels["plugin:remote:http"], "http");
        assert_eq!(labels["plugin:remote:events"], "sse");
        validate_prompt_activation(&plugin).unwrap();
        // The stdio-only entry point rejects them explicitly.
        assert!(
            load_stdio_mcp_configs(&plugin)
                .unwrap_err()
                .to_string()
                .contains("load_plugin_mcp_servers")
        );
    }

    #[test]
    fn plugin_mcp_rejects_unsupported_transport_without_activation() {
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"remote","mcpServers":{"server":{"type":"ws","url":"wss://example.test/mcp"}}}"#,
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let error = load_plugin_mcp_servers(&plugin).unwrap_err();
        assert!(error.to_string().contains("unsupported transport"));
    }

    // -- `.mcpb` / `.dxt` bundles (`utils/plugins/mcpbHandler.ts`) ----------

    /// The manifest every fixture below wraps. `mcp_config` and the optional
    /// `user_config` fragment are spliced in as JSON.
    fn mcpb_manifest(name: &str, mcp_config: &str, user_config: &str) -> String {
        format!(
            r#"{{"manifest_version":"0.2","name":"{name}","version":"1.0.0","description":"Test bundle","author":{{"name":"Tester"}},"server":{{"type":"node","entry_point":"server.js","mcp_config":{mcp_config}}}{user_config}}}"#
        )
    }

    /// CRC-32 for fixtures, written bit-by-bit. Deliberately a different
    /// implementation from the reader's table-driven one, so a shared bug in
    /// the table cannot make a bundle agree with itself.
    fn fixture_crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        crc ^ 0xFFFF_FFFF
    }

    /// Write a real ZIP archive from scratch: local headers, central directory,
    /// EOCD. `deflate` selects method 8 (compressed) instead of method 0. Both
    /// CRC fields carry the real checksum of the uncompressed payload, as
    /// `zip` writes them and as the reader now verifies.
    fn zip_bundle(files: &[(&str, Vec<u8>, bool)]) -> Vec<u8> {
        const LOCAL: u32 = 0x0403_4b50;
        const CENTRAL: u32 = 0x0201_4b50;
        const EOCD: u32 = 0x0605_4b50;
        let mut archive = Vec::new();
        let mut directory = Vec::new();
        for (name, data, deflate) in files {
            let payload = if *deflate {
                use flate2::{Compression, write::DeflateEncoder};
                use std::io::Write;
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap()
            } else {
                data.clone()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let offset = archive.len() as u32;
            let name_bytes = name.as_bytes();
            archive.extend_from_slice(&LOCAL.to_le_bytes());
            archive.extend_from_slice(&20u16.to_le_bytes());
            archive.extend_from_slice(&0u16.to_le_bytes());
            archive.extend_from_slice(&method.to_le_bytes());
            archive.extend_from_slice(&0u16.to_le_bytes());
            archive.extend_from_slice(&0u16.to_le_bytes());
            archive.extend_from_slice(&fixture_crc32(data).to_le_bytes());
            archive.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            archive.extend_from_slice(&(data.len() as u32).to_le_bytes());
            archive.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            archive.extend_from_slice(&0u16.to_le_bytes());
            archive.extend_from_slice(name_bytes);
            archive.extend_from_slice(&payload);

            directory.extend_from_slice(&CENTRAL.to_le_bytes());
            directory.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes());
            directory.extend_from_slice(&20u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&method.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&fixture_crc32(data).to_le_bytes());
            directory.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(data.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            directory.extend_from_slice(&0u16.to_le_bytes());
            // Unix-made entry (`3`) with mode `0755` in the high half of the
            // external attributes, as `zip` writes when archiving on Unix.
            // The Windows-only extractor ignores it.
            directory.extend_from_slice(&(0o755u32 << 16).to_le_bytes());
            directory.extend_from_slice(&offset.to_le_bytes());
            directory.extend_from_slice(name_bytes);
        }
        let directory_offset = archive.len() as u32;
        let directory_size = directory.len() as u32;
        archive.extend_from_slice(&directory);
        archive.extend_from_slice(&EOCD.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive.extend_from_slice(&(files.len() as u16).to_le_bytes());
        archive.extend_from_slice(&(files.len() as u16).to_le_bytes());
        archive.extend_from_slice(&directory_size.to_le_bytes());
        archive.extend_from_slice(&directory_offset.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive
    }

    /// A plugin whose manifest declares `mcpServers: <spec>` plus the bundle
    /// files named in `bundles`.
    fn plugin_with_bundles(name: &str, spec: &str, bundles: &[(&str, &[u8])]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            format!(r#"{{"name":"{name}","mcpServers":{spec}}}"#),
        )
        .unwrap();
        for (path, bytes) in bundles {
            let file = root.path().join(path);
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(file, bytes).unwrap();
        }
        root
    }

    /// A `McpbDownloadTransport` that records every URL and replays one
    /// scripted response, so a remote-bundle test never reaches the network.
    #[derive(Default)]
    struct RecordingMcpbTransport {
        responses: std::cell::RefCell<std::collections::VecDeque<(String, Result<Vec<u8>>)>>,
        calls: std::cell::RefCell<Vec<String>>,
    }

    impl RecordingMcpbTransport {
        fn new(url: &str, bytes: Vec<u8>) -> Self {
            let transport = Self::default();
            transport
                .responses
                .borrow_mut()
                .push_back((url.to_owned(), Ok(bytes)));
            transport
        }

        fn failing(url: &str, message: &str) -> Self {
            let transport = Self::default();
            transport
                .responses
                .borrow_mut()
                .push_back((url.to_owned(), Err(anyhow::anyhow!(message.to_owned()))));
            transport
        }

        fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    impl McpbDownloadTransport for RecordingMcpbTransport {
        fn download(&self, url: &str) -> Result<Vec<u8>> {
            self.calls.borrow_mut().push(url.to_owned());
            let (expected, response) = self
                .responses
                .borrow_mut()
                .pop_front()
                .expect("unexpected MCPB download");
            assert_eq!(expected, url);
            response
        }
    }

    /// A cache hit must not touch the network.
    struct PanicMcpbTransport;

    impl McpbDownloadTransport for PanicMcpbTransport {
        fn download(&self, url: &str) -> Result<Vec<u8>> {
            panic!("cached MCPB bundle must not be downloaded again: {url}");
        }
    }

    #[test]
    fn mcpb_platform_is_win32_only() {
        // `platform_overrides` keys on `process.platform`; this build never
        // reports `darwin` or `linux`, so `win32` is the only override read.
        assert_eq!(mcpb_platform(), "win32");
    }

    #[test]
    fn mcpb_system_directories_use_the_windows_profile_base() {
        let home = Path::new(r"C:\Users\fallback");
        let profile = PathBuf::from(r"D:\Profiles\alice");
        let directories: BTreeMap<_, _> = mcpb_system_directories_from(home, Some(profile))
            .into_iter()
            .collect();
        assert_eq!(directories["HOME"], r"C:\Users\fallback");
        assert_eq!(directories["DESKTOP"], r"D:\Profiles\alice\Desktop");
        assert_eq!(directories["DOCUMENTS"], r"D:\Profiles\alice\Documents");
        assert_eq!(directories["DOWNLOADS"], r"D:\Profiles\alice\Downloads");

        // An absent or empty `USERPROFILE` is falsy in legacy's
        // `env.USERPROFILE || homeDir`, so the home directory becomes the base.
        for user_profile in [None, Some(PathBuf::new())] {
            let directories: BTreeMap<_, _> = mcpb_system_directories_from(home, user_profile)
                .into_iter()
                .collect();
            assert_eq!(directories["HOME"], r"C:\Users\fallback");
            assert_eq!(directories["DESKTOP"], r"C:\Users\fallback\Desktop");
            assert_eq!(directories["DOCUMENTS"], r"C:\Users\fallback\Documents");
            assert_eq!(directories["DOWNLOADS"], r"C:\Users\fallback\Downloads");
        }
    }

    #[test]
    fn mcpb_bundle_extraction_ignores_unix_exec_bits_on_windows() {
        // `zip_bundle` writes a Unix maker with mode `0755`. Windows has no
        // Posix mode to restore, so the extractor must write the bytes without
        // translating the central-directory attributes.
        let manifest = mcpb_manifest(
            "unix-mode",
            r#"{"command":"node","args":["${__dirname}/bin/server.js"]}"#,
            "",
        );
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), false),
            ("bin/server.js", b"#!/usr/bin/env node\n".to_vec(), false),
        ]);
        let root = plugin_with_bundles("modes", r#""./bundle.mcpb""#, &[("bundle.mcpb", &archive)]);
        let plugin = load(root.path()).unwrap();
        let entries = load_plugin_mcp_servers(&plugin).unwrap();
        let crate::mcp::McpServerEntry::Stdio(config) = &entries[0] else {
            panic!("a bundle manifest defines a stdio server");
        };
        let script = Path::new(&config.transport.args[0]);
        assert!(script.is_file(), "{}", script.display());
        assert_eq!(fs::read(script).unwrap(), b"#!/usr/bin/env node\n");
    }

    #[test]
    fn mcpb_bundle_loads_extracted_stdio_server() {
        let manifest = mcpb_manifest(
            "bundle-demo",
            r#"{"command":"node","args":["${__dirname}/server.js","--token","${user_config.TOKEN}","${pathSeparator}tail"],"env":{"HOME_DIR":"${HOME}","ENABLED":"${user_config.ENABLED}"},"platform_overrides":{"win32":{"command":"node-win"}}}"#,
            r#","user_config":{"TOKEN":{"type":"string","title":"Token","description":"API token","default":"fallback"},"ENABLED":{"type":"boolean","title":"Enabled","description":"Toggle","default":true}}"#,
        );
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), true),
            ("server.js", b"console.log('demo');".to_vec(), true),
            ("lib/util.js", b"module.exports = 1;".to_vec(), false),
        ]);
        let root = plugin_with_bundles(
            "bundled",
            r#""./bundle.mcpb""#,
            &[("bundle.mcpb", &archive)],
        );
        let plugin = load(root.path()).unwrap();

        let entries = load_plugin_mcp_servers(&plugin).unwrap();
        assert_eq!(entries.len(), 1);
        let crate::mcp::McpServerEntry::Stdio(config) = &entries[0] else {
            panic!("a bundle manifest defines a stdio server");
        };
        assert_eq!(config.name, "plugin:bundled:bundle-demo");
        // The Windows-only build always selects the `win32` override.
        assert_eq!(config.transport.command, "node-win");
        assert_eq!(config.transport.args.len(), 4);
        assert!(
            config.transport.args[0].ends_with("/server.js"),
            "{:?}",
            config.transport.args
        );
        let extracted = Path::new(&config.transport.args[0]).parent().unwrap();
        let hash = extracted
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        // The extraction lives under `<plugin>/.mcpb-cache/<hash>`; compare
        // against the canonical root because `tempdir` may hand out a Windows
        // 8.3 short path while the stored path is canonicalized.
        let cache_root = plain_path(&root.path().canonicalize().unwrap().join(MCPB_CACHE_DIR));
        assert_eq!(extracted, cache_root.join(&hash));
        assert!(extracted.join("lib/util.js").is_file());
        assert_eq!(config.transport.args[1], "--token");
        assert_eq!(config.transport.args[2], "fallback");
        assert_eq!(config.transport.args[3], "/tail");
        assert_eq!(config.transport.env["ENABLED"], "true");
        assert_eq!(
            config.transport.env["HOME_DIR"],
            dirs::home_dir().unwrap().to_string_lossy().into_owned()
        );
        // The extraction is content-addressed and reused on the next load.
        assert_eq!(hash.len(), 16);
        assert_eq!(load_plugin_mcp_servers(&plugin).unwrap().len(), 1);
        validate_prompt_activation(&plugin).unwrap();
    }

    #[test]
    fn mcpb_dxt_extension_loads_through_the_same_path() {
        let manifest = mcpb_manifest(
            "dxt-demo",
            r#"{"command":"node","args":["${user_config.TOKEN}"]}"#,
            r#","user_config":{"TOKEN":{"type":"string","title":"Token","description":"Token","required":true}}"#,
        );
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), false),
            ("server.js", b"x".to_vec(), false),
        ]);
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("bundle.dxt"), &archive).unwrap();
        let provided = serde_json::json!({"TOKEN": "abc"});
        let outcome = load_mcpb_bundle(root.path(), "bundle.dxt", Some(&provided)).unwrap();
        let McpbBundleOutcome::Ready(bundle) = outcome else {
            panic!("a .dxt bundle loads like a .mcpb bundle");
        };
        assert_eq!(bundle.server_name, "dxt-demo");
        assert_eq!(bundle.config["args"][0], "abc");
        assert_eq!(bundle.content_hash.len(), 16);
        assert!(bundle.extracted_path.join("server.js").is_file());
    }

    #[test]
    fn mcpb_bundle_rejects_zip_slip_and_absolute_entry_names() {
        let manifest = mcpb_manifest("evil", r#"{"command":"node","args":[]}"#, "");
        for name in [
            "../escaped.txt",
            "..\\escaped.txt",
            "/abs.txt",
            "C:/evil.txt",
            "C:evil.txt",
        ] {
            let archive = zip_bundle(&[
                ("manifest.json", manifest.clone().into_bytes(), false),
                (name, b"owned".to_vec(), false),
            ]);
            let root = tempfile::tempdir().unwrap();
            fs::write(root.path().join("evil.mcpb"), &archive).unwrap();
            let error = load_mcpb_bundle(root.path(), "evil.mcpb", None)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("Unsafe file path detected"),
                "{name}: {error}"
            );
            assert!(error.contains(name), "{name}: {error}");
            assert!(!root.path().join("abs.txt").exists());
            assert!(
                !root
                    .path()
                    .join(MCPB_CACHE_DIR)
                    .join("escaped.txt")
                    .exists()
            );
        }

        // Through the plugin loader the bad bundle is one diagnostic and its
        // sibling server still loads (legacy's per-bundle try/catch).
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), false),
            ("../escaped.txt", b"owned".to_vec(), false),
        ]);
        let root = plugin_with_bundles(
            "bundled",
            r#"["./evil.mcpb",{"inline":{"command":"demo"}}]"#,
            &[("evil.mcpb", &archive)],
        );
        let plugin = load(root.path()).unwrap();
        let (entries, diagnostics) = load_plugin_mcp_servers_with_diagnostics(&plugin).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name(), "plugin:bundled:inline");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("Unsafe file path detected")),
            "{diagnostics:?}"
        );
        assert_eq!(load_plugin_mcp_servers(&plugin).unwrap().len(), 1);
    }

    #[test]
    fn mcpb_bundle_rejects_hostile_names_before_extraction() {
        let manifest = mcpb_manifest("hostile", r#"{"command":"node","args":[]}"#, "");
        let cases: &[&[&str]] = &[
            &["CON"],
            &["nul"],
            &["COM1"],
            &["COM\u{00b9}"],
            &["LPT9.log"],
            &["file:stream"],
            &["bad\u{0007}.txt"],
            &["trailing."],
            &["trailing "],
            &["A.txt", "a.txt"],
            &["dir/f.txt", "dir\\f.txt"],
            &["a", "a/b"],
            &["a/b", "a"],
            &["a/", "a"],
        ];
        for names in cases {
            let mut files = vec![("manifest.json", manifest.clone().into_bytes(), false)];
            for name in *names {
                files.push((*name, b"owned".to_vec(), false));
            }
            let archive = zip_bundle(&files);
            let root = tempfile::tempdir().unwrap();
            fs::write(root.path().join("evil.mcpb"), &archive).unwrap();
            let error = load_mcpb_bundle(root.path(), "evil.mcpb", None)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("Unsafe file path detected"),
                "{names:?}: {error}"
            );
        }
    }

    #[test]
    fn mcpb_bundle_accepts_directory_entries_and_case_distinct_siblings() {
        let manifest = mcpb_manifest("ok", r#"{"command":"node","args":[]}"#, "");
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), false),
            ("server.js", b"x".to_vec(), false),
            ("dir/", Vec::new(), false),
            ("dir/file.txt", b"x".to_vec(), false),
            ("a/one.txt", b"x".to_vec(), false),
            ("A/two.txt", b"x".to_vec(), false),
        ]);
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("ok.mcpb"), &archive).unwrap();
        assert!(load_mcpb_bundle(root.path(), "ok.mcpb", None).is_ok());
    }

    #[test]
    fn mcpb_bundle_malformed_archives_use_legacy_messages() {
        let root = tempfile::tempdir().unwrap();
        let cases: Vec<(&str, Vec<u8>, &str)> = vec![
            (
                "missing-manifest.mcpb",
                zip_bundle(&[("server.js", b"x".to_vec(), false)]),
                "No manifest.json found in MCPB file",
            ),
            (
                "bad-json.mcpb",
                zip_bundle(&[("manifest.json", b"{not json".to_vec(), false)]),
                "Invalid JSON in manifest.json",
            ),
            (
                "no-server.mcpb",
                zip_bundle(&[(
                    "manifest.json",
                    br#"{"manifest_version":"0.2","name":"x","version":"1","description":"d","author":{"name":"a"}}"#
                        .to_vec(),
                    false,
                )]),
                "Invalid manifest:",
            ),
            (
                "bad-config.mcpb",
                zip_bundle(&[(
                    "manifest.json",
                    br#"{"manifest_version":"0.2","name":"x","version":"1","description":"d","author":{"name":"a"},"server":{"type":"node","entry_point":"s.js","mcp_config":{"args":[]}}}"#
                        .to_vec(),
                    false,
                )]),
                "server.mcp_config.command",
            ),
            (
                "not-a-zip.mcpb",
                b"this is not an archive".to_vec(),
                "invalid ZIP",
            ),
        ];
        for (name, bytes, expected) in cases {
            fs::write(root.path().join(name), &bytes).unwrap();
            let error = load_mcpb_bundle(root.path(), name, None)
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{name}: {error}");
        }
        // Missing local files keep legacy's ENOENT wording.
        let error = load_mcpb_bundle(root.path(), "absent.mcpb", None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("MCPB file not found"), "{error}");
        // A failed remote download keeps legacy's wrapped message.
        let transport = RecordingMcpbTransport::failing(
            "https://example.test/bundle.mcpb",
            "connection refused",
        );
        let error = load_mcpb_bundle_with_transport(
            root.path(),
            "https://example.test/bundle.mcpb",
            None,
            false,
            &transport,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(
                "Failed to download MCPB file from https://example.test/bundle.mcpb: connection refused"
            ),
            "{error}"
        );
    }

    /// The reader checks structure and limits before extraction, so a hostile
    /// archive fails with its own message rather than a truncated write or an
    /// unbounded inflate. Each mutation here flips exactly the field under test.
    #[test]
    fn zip_validation_rejects_encrypted_unsupported_and_truncated_archives() {
        let archive = zip_bundle(&[("file.txt", b"hello".to_vec(), false)]);
        let central = archive
            .windows(4)
            .position(|window| window == ZIP_CENTRAL_SIGNATURE.to_le_bytes())
            .expect("fixture has a central directory");
        let validate = |bytes: &[u8]| -> Result<()> {
            let entries = parse_zip_entries(bytes)?;
            validate_bundle_entries(&entries, bytes.len())?;
            Ok(())
        };

        let mut encrypted = archive.clone();
        encrypted[central + 8] |= 0x1;
        let error = validate(&encrypted).unwrap_err().to_string();
        assert!(error.contains("encrypted entry"), "{error}");

        let mut method = archive.clone();
        method[central + 10..central + 12].copy_from_slice(&12u16.to_le_bytes());
        let error = validate(&method).unwrap_err().to_string();
        assert!(
            error.contains("unsupported compression method 12"),
            "{error}"
        );

        // Dropping the tail removes the EOCD, so parsing must not guess.
        let error = validate(&archive[..archive.len() - 5])
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("invalid ZIP"), "{error}");

        let mut oversized = archive.clone();
        let declared = (archive.len() as u32) + 1024;
        oversized[central + 20..central + 24].copy_from_slice(&declared.to_le_bytes());
        let entries = parse_zip_entries(&oversized).expect("the structure still parses");
        let error = bundle_entry_data(&oversized, &entries[0])
            .unwrap_err()
            .to_string();
        assert!(error.contains("truncated data"), "{error}");

        let mut too_large = archive.clone();
        let over_limit = u32::try_from(MCPB_MAX_FILE_SIZE).expect("the limit fits in u32") + 1;
        too_large[central + 24..central + 28].copy_from_slice(&over_limit.to_le_bytes());
        let error = validate(&too_large).unwrap_err().to_string();
        assert!(error.contains("too large"), "{error}");
    }

    #[test]
    fn zip_validation_rejects_a_compression_ratio_bomb() {
        // 1 MiB of zeros deflates to roughly a kilobyte, far past the 50:1
        // ceiling, while staying under the per-file and total size limits.
        let archive = zip_bundle(&[("bomb.bin", vec![0u8; 1024 * 1024], true)]);
        let entries = parse_zip_entries(&archive).unwrap();
        let error = validate_bundle_entries(&entries, archive.len())
            .unwrap_err()
            .to_string();
        assert!(error.contains("Suspicious compression ratio"), "{error}");
    }

    /// Several first-time extractors of the same content hash stage in unique
    /// sibling directories and then race the publish rename. Every caller must
    /// succeed (the loser adopts the byte-identical winner instead of erroring
    /// on an existing destination), and exactly one complete tree remains with
    /// no staging directories left behind.
    #[test]
    fn concurrent_mcpb_extractions_publish_one_complete_tree() {
        use std::sync::{Arc, Barrier};

        let archive = Arc::new(zip_bundle(&[
            ("manifest.json", b"{\"name\":\"race\"}".to_vec(), false),
            ("server.js", b"console.log('race');".to_vec(), false),
        ]));
        let entries = Arc::new(parse_zip_entries(archive.as_slice()).unwrap());
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let extract_dir = cache.join("content-hash");

        let barrier = Arc::new(Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let archive = Arc::clone(&archive);
                let entries = Arc::clone(&entries);
                let extract_dir = extract_dir.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    ensure_bundle_extracted(archive.as_slice(), entries.as_slice(), &extract_dir)
                })
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .expect("extractor thread")
                .expect("every first extraction succeeds");
        }

        assert!(extract_dir.join("manifest.json").is_file());
        assert!(extract_dir.join("server.js").is_file());
        let leftovers: Vec<String> = fs::read_dir(&cache)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".mcpb-extract-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "published trees leave no staging directories: {leftovers:?}"
        );
    }

    /// A symlink planted at the content-hash path must be replaced, never
    /// followed: `remove_dir_all` removes the link itself, so publishing cannot
    /// empty the link target.
    #[test]
    fn mcpb_extraction_replaces_a_symlinked_destination_without_following_it() {
        let archive = zip_bundle(&[("manifest.json", b"{}".to_vec(), false)]);
        let entries = parse_zip_entries(&archive).unwrap();
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let target = root.path().join("outside");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), "keep").unwrap();
        let extract_dir = cache.join("content-hash");
        if !create_dir_symlink_for_test(&target, &extract_dir) {
            // Symlink privilege/filesystem unavailable: unreachable on this host.
            return;
        }

        ensure_bundle_extracted(&archive, &entries, &extract_dir).unwrap();

        assert_eq!(
            fs::read_to_string(target.join("keep.txt")).unwrap(),
            "keep",
            "the link target is never emptied"
        );
        assert!(
            !fs::symlink_metadata(&extract_dir)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the published hash path is a real directory"
        );
        assert!(extract_dir.join("manifest.json").is_file());
    }

    #[test]
    fn mcpb_failures_carry_the_legacy_error_kind() {
        assert_eq!(
            mcpb_failure_kind(
                "https://example.test/bundle.mcpb",
                "Failed to download MCPB file from https://example.test/bundle.mcpb: connection refused"
            ),
            PluginDiagnosticKind::McpbDownloadFailed
        );
        assert_eq!(
            mcpb_failure_kind("bundle.mcpb", "No manifest.json found in MCPB file"),
            PluginDiagnosticKind::McpbInvalidManifest
        );
        assert_eq!(
            mcpb_failure_kind("bundle.mcpb", "This bundle requires user configuration"),
            PluginDiagnosticKind::McpbInvalidManifest
        );
        assert_eq!(
            mcpb_failure_kind("bundle.mcpb", "invalid ZIP: bad central directory"),
            PluginDiagnosticKind::McpbExtractFailed
        );
        // A local source cannot be a download failure even when the text says
        // "download": legacy's `isUrl` gate comes first.
        assert_eq!(
            mcpb_failure_kind("bundle.mcpb", "download marker in a local archive"),
            PluginDiagnosticKind::McpbExtractFailed
        );
    }

    #[test]
    fn mcpb_bundle_diagnostics_are_tagged_and_skip_only_that_bundle() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("broken.mcpb"), b"not a zip").unwrap();
        let mut servers = BTreeMap::new();
        let mut diagnostics = Vec::new();
        merge_mcp_bundle(root.path(), "broken.mcpb", &mut servers, &mut diagnostics).unwrap();
        assert!(servers.is_empty());
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].kind,
            Some(PluginDiagnosticKind::McpbExtractFailed)
        );
        assert!(diagnostics[0].message.contains("invalid ZIP"));
        assert!(diagnostics[0].validation_error.is_some());
    }

    #[test]
    fn mcpb_bundle_required_user_config_returns_needs_config() {
        let manifest = mcpb_manifest(
            "needs-config",
            r#"{"command":"node","args":["${user_config.TOKEN}"]}"#,
            r#","user_config":{"TOKEN":{"type":"string","title":"Token","description":"API token","required":true}}"#,
        );
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), false),
            ("server.js", b"x".to_vec(), false),
        ]);
        let root = plugin_with_bundles(
            "bundled",
            r#""./bundle.mcpb""#,
            &[("bundle.mcpb", &archive)],
        );
        let plugin = load(root.path()).unwrap();
        // Legacy withholds the server and stays enabled; it is not an error.
        assert!(load_plugin_mcp_servers(&plugin).unwrap().is_empty());
        let (entries, diagnostics) = load_plugin_mcp_servers_with_diagnostics(&plugin).unwrap();
        assert!(entries.is_empty());
        assert!(diagnostics.is_empty(), "{diagnostics:?}");

        let outcome = load_mcpb_bundle(root.path(), "bundle.mcpb", None).unwrap();
        let McpbBundleOutcome::NeedsConfig(needs) = outcome else {
            panic!("required config without values is needs-config");
        };
        assert_eq!(needs.manifest_name, "needs-config");
        assert_eq!(needs.manifest_version, "1.0.0");
        assert_eq!(needs.existing_config, serde_json::json!({}));
        assert_eq!(
            needs.validation_errors,
            ["Token is required but not provided"]
        );
        assert_eq!(needs.config_schema["TOKEN"]["type"], "string");
        assert!(needs.extracted_path.is_dir());

        // Wrong type: the same legacy message `validateUserConfig` emits.
        let outcome = load_mcpb_bundle(
            root.path(),
            "bundle.mcpb",
            Some(&serde_json::json!({"TOKEN": 5})),
        )
        .unwrap();
        let McpbBundleOutcome::NeedsConfig(needs) = outcome else {
            panic!("a number is not a string");
        };
        assert_eq!(needs.validation_errors, ["Token must be a string"]);

        // Supplying the value resolves the server and substitutes it.
        let outcome = load_mcpb_bundle(
            root.path(),
            "bundle.mcpb",
            Some(&serde_json::json!({"TOKEN": "abc"})),
        )
        .unwrap();
        let McpbBundleOutcome::Ready(bundle) = outcome else {
            panic!("provided required config loads the server");
        };
        assert_eq!(bundle.config["args"][0], "abc");
    }

    #[test]
    fn mcpb_remote_bundle_downloads_and_caches_through_the_transport() {
        let manifest = mcpb_manifest(
            "remote-demo",
            r#"{"command":"node","args":["${__dirname}/server.js"]}"#,
            "",
        );
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), true),
            ("server.js", b"console.log('remote');".to_vec(), false),
        ]);
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.test/remote.mcpb";
        let transport = RecordingMcpbTransport::new(url, archive.clone());

        let outcome =
            load_mcpb_bundle_with_transport(root.path(), url, None, false, &transport).unwrap();
        let McpbBundleOutcome::Ready(bundle) = outcome else {
            panic!("a downloaded bundle loads like a local one");
        };
        assert_eq!(bundle.server_name, "remote-demo");
        assert_eq!(bundle.content_hash, mcpb_content_hash(&archive));
        assert_eq!(transport.calls(), [url.to_owned()]);

        let cache = plain_path(&root.path().canonicalize().unwrap().join(MCPB_CACHE_DIR));
        let source_hash = mcpb_source_hash(url);
        assert!(cache.join(format!("{source_hash}.mcpb")).is_file());
        assert!(cache.join(format!("{source_hash}.metadata.json")).is_file());
        assert_eq!(bundle.extracted_path, cache.join(&bundle.content_hash));

        // The extraction is content-addressed and reused without a request.
        let outcome =
            load_mcpb_bundle_with_transport(root.path(), url, None, false, &PanicMcpbTransport)
                .unwrap();
        let McpbBundleOutcome::Ready(cached) = outcome else {
            panic!("the cached extraction is ready");
        };
        assert_eq!(cached.content_hash, bundle.content_hash);
        assert_eq!(cached.extracted_path, bundle.extracted_path);
        assert_eq!(transport.calls(), [url.to_owned()]);
    }

    #[test]
    fn mcpb_remote_bundle_required_config_returns_a_prompt() {
        let manifest = mcpb_manifest(
            "remote-config",
            r#"{"command":"node","args":["${user_config.TOKEN}"]}"#,
            r#","user_config":{"TOKEN":{"type":"string","title":"Token","description":"Token","required":true}}"#,
        );
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), false),
            ("server.js", b"x".to_vec(), false),
        ]);
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.test/needs-config.mcpb";
        let transport = RecordingMcpbTransport::new(url, archive);

        let outcome =
            load_mcpb_bundle_with_transport(root.path(), url, None, false, &transport).unwrap();
        let McpbBundleOutcome::NeedsConfig(needs) = outcome else {
            panic!("required config without values is needs-config");
        };
        assert_eq!(
            needs.validation_errors,
            ["Token is required but not provided"]
        );
        let prompt = needs.prompt_message(url);
        assert!(prompt.contains("requires user configuration"), "{prompt}");
        assert!(prompt.contains("/plugin"), "{prompt}");
        assert!(prompt.contains("remote-config"), "{prompt}");

        // `forceConfigDialog` re-prompts even when the supplied values validate.
        let outcome = load_mcpb_bundle_with_transport(
            root.path(),
            url,
            Some(&serde_json::json!({"TOKEN": "abc"})),
            true,
            &PanicMcpbTransport,
        )
        .unwrap();
        let McpbBundleOutcome::NeedsConfig(needs) = outcome else {
            panic!("the force flag reopens the config dialog");
        };
        assert!(needs.validation_errors.is_empty());
        assert_eq!(needs.existing_config["TOKEN"], "abc");
    }

    #[test]
    fn plugin_mcp_remote_url_sources_are_rejected_by_message() {
        // Only `.mcpb`/`.dxt` URLs are installable bundles; every other remote
        // URL stays an explicit error (and must not be fetched).
        //
        // The fixture URL is deliberately *not* schema-valid: legacy's
        // `mcpServers` union only admits `./….json`, `./….mcpb`/`.dxt` and a
        // URL ending in `.mcpb`/`.dxt` (`schemas.ts:159-203`, `:543-572`).
        // Probed with
        // `PluginManifestSchema().safeParse({name:'p',mcpServers:'https://example.test/mcp-config.json'})`
        // — it fails with `Invalid string: must start with "./"`. `load()`
        // therefore refuses the manifest before the guard can run, so the guard
        // is exercised on a descriptor built directly over the same raw
        // manifest: the state it defends against cannot come from the loader.
        let root = plugin_with_bundles("bundled", r#""https://example.test/mcp-config.json""#, &[]);
        let manifest_path = root.path().join(".claude-plugin/plugin.json");

        let error = load(root.path()).unwrap_err().to_string();
        assert!(
            error.contains("mcpServers: Invalid string: must start with \"./\""),
            "{error}"
        );

        let descriptor = PluginDescriptor {
            name: "bundled".to_owned(),
            version: None,
            description: None,
            root: root.path().to_path_buf(),
            manifest: manifest_path,
            permissions: Vec::new(),
            dependencies: Vec::new(),
            components: Vec::new(),
            author: None,
            metadata: PluginManifestMetadata::default(),
            user_config: None,
            settings: None,
            plugin_id: None,
        };
        let error = load_plugin_mcp_servers(&descriptor)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("plugin MCP remote URL sources are unavailable"),
            "{error}"
        );
    }

    #[test]
    fn plugin_command_hooks_load_with_matchers_and_plugin_root() {
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        let hooks_dir = root.path().join("hooks");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::create_dir_all(&hooks_dir).unwrap();
        fs::write(manifest_dir.join("plugin.json"), r#"{"name":"hooked"}"#).unwrap();
        fs::write(
            hooks_dir.join("hooks.json"),
            r#"{
              "description":"test",
              "hooks":{
                "PreToolUse":[
                  {"matcher":"Bash(git *)","hooks":[
                    {"type":"command","command":"python -c \"print('{\\\"decision\\\":\\\"allow\\\"}')\"","timeout":2}
                  ]}
                ],
                "SessionStart":[
                  {"hooks":[
                    {"type":"command","command":"python -c \"print('{\\\"decision\\\":\\\"allow\\\"}')\""}
                  ]}
                ],
                "UserPromptSubmit":[
                  {"hooks":[
                    {"type":"command","command":"python -c \"print('{\\\"decision\\\":\\\"allow\\\"}')\""}
                  ]}
                ],
                "Stop":[
                  {"hooks":[
                    {"type":"command","command":"python -c \"print('{\\\"decision\\\":\\\"allow\\\"}')\""}
                  ]}
                ]
              }
            }"#,
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let hooks = load_plugin_hooks(&plugin).unwrap();
        let commands = hooks.commands_for(crate::hooks::HookEvent::PreToolUse);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].matcher.as_deref(), Some("Bash(git *)"));
        assert_eq!(
            commands[0].cwd.as_deref(),
            Some(root.path().canonicalize().unwrap().as_path())
        );
        assert_eq!(commands[0].timeout, Duration::from_secs(2));
        assert_eq!(
            hooks
                .commands_for(crate::hooks::HookEvent::SessionStart)
                .len(),
            1
        );
        assert_eq!(
            hooks
                .commands_for(crate::hooks::HookEvent::UserPromptSubmit)
                .len(),
            1
        );
        assert_eq!(hooks.commands_for(crate::hooks::HookEvent::Stop).len(), 1);
    }

    /// A manifest `hooks` list that names the same file twice contributes its
    /// hooks **once**, and a list naming the standard `hooks/hooks.json` does
    /// not re-add what the loader already merged.
    ///
    /// Legacy's `loadedHookPaths` (`pluginLoader.ts:1615`, `:1683-1701`,
    /// `:1716`) is seeded with the standard file and checked, keyed on
    /// `realpath`, before every manifest string spec. Hooks accumulate into a
    /// list rather than a name-keyed map (`hooks.rs::ProcessHooks::add_command`),
    /// so without the set a repeat is visible as two identical commands — which
    /// is exactly what this test saw before the guard was ported (measured: 2
    /// and 2 against legacy's 1 and 1).
    #[test]
    fn duplicate_hooks_files_contribute_once() {
        // Case 1: the same additional hooks file named twice in the array.
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        let hooks_dir = root.path().join("hooks");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::create_dir_all(&hooks_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"twice","hooks":["./hooks/extra.json","./hooks/extra.json"]}"#,
        )
        .unwrap();
        fs::write(
            hooks_dir.join("extra.json"),
            r#"{"PreToolUse":[{"hooks":[{"type":"command","command":"echo once"}]}]}"#,
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let hooks = load_plugin_hooks(&plugin).unwrap();
        assert_eq!(
            hooks
                .commands_for(crate::hooks::HookEvent::PreToolUse)
                .len(),
            1,
            "a file listed twice must be merged once"
        );

        // Case 2: an ARRAY naming the standard hooks/hooks.json, which the
        // loader has already read unconditionally. The old `already_loaded`
        // guard only inspected the string form, so the array wrapper slipped
        // past it.
        let root2 = tempfile::tempdir().unwrap();
        fs::create_dir_all(root2.path().join(".claude-plugin")).unwrap();
        fs::create_dir_all(root2.path().join("hooks")).unwrap();
        fs::write(
            root2.path().join(".claude-plugin/plugin.json"),
            r#"{"name":"std","hooks":["./hooks/hooks.json"]}"#,
        )
        .unwrap();
        fs::write(
            root2.path().join("hooks/hooks.json"),
            r#"{"PreToolUse":[{"hooks":[{"type":"command","command":"echo std"}]}]}"#,
        )
        .unwrap();
        let plugin2 = load(root2.path()).unwrap();
        assert_eq!(
            load_plugin_hooks(&plugin2)
                .unwrap()
                .commands_for(crate::hooks::HookEvent::PreToolUse)
                .len(),
            1,
            "naming the standard hooks file again must not re-merge it"
        );
    }

    /// The dedup key is the resolved path, not the manifest's spelling — the
    /// same file reached under two names (here a symlink, plus a differing
    /// letter case that resolves to the same file on Windows) is one file.
    ///
    /// This is the half `isDuplicatePath` gets from `safeResolvePath`
    /// (`fsOperations.ts:187-198`). A raw-string comparison would keep both
    /// entries and pass every same-spelling test above.
    #[test]
    fn duplicate_hooks_files_dedup_on_the_resolved_path() {
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        let hooks_dir = root.path().join("hooks");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::create_dir_all(&hooks_dir).unwrap();
        fs::write(
            hooks_dir.join("real.json"),
            r#"{"PreToolUse":[{"hooks":[{"type":"command","command":"echo real"}]}]}"#,
        )
        .unwrap();
        // A link to the same file. Creating it can fail (Windows without the
        // privilege, or a filesystem without symlinks); the plain-repeat test
        // above still covers the loader without it.
        let linked = std::os::windows::fs::symlink_file(
            hooks_dir.join("real.json"),
            hooks_dir.join("alias.json"),
        );
        let link_ok = linked.is_ok();
        fs::write(
            manifest_dir.join("plugin.json"),
            if link_ok {
                r#"{"name":"linked","hooks":["./hooks/real.json","./hooks/alias.json"]}"#
            } else {
                // A lexical spelling of the same file. `safe_plugin_path`
                // rejects `..`, so use the `./` segment: it canonicalises to
                // the identical path, which is the point.
                r#"{"name":"linked","hooks":["./hooks/real.json","./hooks/./real.json"]}"#
            },
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        assert_eq!(
            load_plugin_hooks(&plugin)
                .unwrap()
                .commands_for(crate::hooks::HookEvent::PreToolUse)
                .len(),
            1,
            "the same file under two spellings is one file (link_ok={link_ok})"
        );
    }

    /// An ARRAY-form `commands` / `agents` key is NOT resolved to its listed
    /// paths: `relative_component` (`plugins.rs:165-180`) honours only the
    /// string form and falls back to the conventional directory otherwise.
    ///
    /// Pins the ARRAY-form resolution, which used to be a divergence and is not
    /// one any more.
    ///
    /// This test previously asserted the CURRENT-with-the-bug behaviour —
    /// `commands:["docs/a.md"]` fell back to `commands/` — with a comment saying
    /// the pin existed so the fix would "show up as a test failure when it is
    /// fixed". It did exactly that: the array-form lane fixed the resolution and
    /// this test went red on master. The fix was real (`docs/a.md` is now the
    /// component source, deduped to ONE component for a repeated path), so the
    /// assertion moves to the new behaviour.
    ///
    /// The gap the old test was guarding still exists, one layer down, and is
    /// asserted separately below: the markdown walkers only read DIRECTORIES, so
    /// a component whose source is a FILE contributes nothing yet.
    #[test]
    fn array_form_component_keys_resolve_to_their_listed_paths() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".claude-plugin")).unwrap();
        fs::create_dir_all(root.path().join("commands")).unwrap();
        fs::create_dir_all(root.path().join("docs")).unwrap();
        fs::write(root.path().join("docs/a.md"), "# a\n").unwrap();
        fs::write(
            root.path().join(".claude-plugin/plugin.json"),
            r#"{"name":"arr","commands":["./docs/a.md","./docs/a.md"]}"#,
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let commands: Vec<&PluginComponent> = plugin
            .components
            .iter()
            .filter(|component| component.kind == "commands")
            .collect();
        assert_eq!(
            commands.len(),
            1,
            "the SAME path listed twice is deduped on the canonical path, which is \
             legacy's `isDuplicatePath` key"
        );
        assert_eq!(
            commands[0].source, "./docs/a.md",
            "an array entry resolves to the path the manifest LISTED, not the \
             conventional directory (legacy: pluginLoader.ts:1481-1491)"
        );
    }

    /// The residual gap, pinned so it cannot be mistaken for fixed: the manifest
    /// layer now emits the right source, but the markdown walkers below only read
    /// directories (`command_registry.rs` `is_regular_directory`), so a FILE entry
    /// still contributes no command. This affects the STRING form identically
    /// (`{"commands": "docs/a.md"}`), so it predates the array work and is not
    /// something the array fix either caused or could close.
    #[test]
    fn a_file_component_source_reaches_the_manifest_layer_but_not_the_walker() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".claude-plugin")).unwrap();
        fs::create_dir_all(root.path().join("docs")).unwrap();
        fs::write(root.path().join("docs/a.md"), "# a\n").unwrap();
        for manifest in [
            r#"{"name":"s","commands":"./docs/a.md"}"#,
            r#"{"name":"s","commands":["./docs/a.md"]}"#,
        ] {
            fs::write(root.path().join(".claude-plugin/plugin.json"), manifest).unwrap();
            let plugin = load(root.path()).unwrap();
            let source = &plugin
                .components
                .iter()
                .find(|component| component.kind == "commands")
                .expect("the manifest layer must emit the component")
                .source;
            assert_eq!(
                source, "./docs/a.md",
                "both spellings must reach the manifest layer with the listed path: {manifest}"
            );
        }
    }

    #[test]
    fn plugin_hooks_expand_the_plugin_root_and_report_prompt_hooks() {
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"templated","hooks":{"PreToolUse":[{"hooks":[
                {"type":"command","command":"${CLAUDE_PLUGIN_ROOT}/lint.sh","timeout":3},
                {"type":"prompt","prompt":"verify"}
            ]}]}}"#,
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let hooks = load_plugin_hooks(&plugin).unwrap();
        let commands = hooks.commands_for(crate::hooks::HookEvent::PreToolUse);
        assert_eq!(commands.len(), 1);
        let canonical = root.path().canonicalize().unwrap();
        assert!(
            commands[0]
                .command_text()
                .contains(&canonical.to_string_lossy().into_owned())
        );
        assert!(!commands[0].command_text().contains("${CLAUDE_PLUGIN_ROOT}"));
        // `command.source` is the hook's plugin id, matching
        // `loadPluginHooks.ts:79` (`pluginId: plugin.source`): a descriptor
        // with no marketplace materializes as `{name}@inline`
        // (`pluginLoader.ts:2965`) …
        assert_eq!(commands[0].source.as_deref(), Some("templated@inline"));
        // … and once the id is known (an install records it), that id is what
        // the label carries — it is also what keys the plugin data dir.
        let installed_descriptor = with_plugin_id(plugin, "templated@tools");
        let hooks = load_plugin_hooks(&installed_descriptor).unwrap();
        assert_eq!(
            hooks.commands_for(crate::hooks::HookEvent::PreToolUse)[0]
                .source
                .as_deref(),
            Some("templated@tools")
        );
        assert_eq!(hooks.unsupported().len(), 1);
        assert_eq!(hooks.unsupported()[0].kind, "prompt");
    }

    #[test]
    fn active_plugin_dirs_include_enabled_user_installations() {
        let root = tempfile::tempdir().unwrap();
        // A tree written by the pre-switch CLI: content flat under
        // `plugins/installed/{id}` **and** a record pointing at it —
        // `install_plugin` at HEAD always wrote both (`installed.add` +
        // `save_installed_plugins`), so a flat directory with no record is not a
        // state the old installer could produce. The resolver must hand back the
        // relocated *versioned cache* path, because the flat directory is gone
        // by the time activation looks (see
        // [`migrate_legacy_install_layout`]).
        let config_root = root.path();
        let install = config_root.join("plugins/installed/demo@local");
        let manifest = install.join(".claude-plugin");
        fs::create_dir_all(&manifest).unwrap();
        fs::write(manifest.join("plugin.json"), r#"{"name":"demo"}"#).unwrap();
        fs::write(
            config_root.join("config.json"),
            r#"{"enabledPlugins":{"demo@local":true,"disabled@local":false}}"#,
        )
        .unwrap();
        let mut installed = InstalledPlugins::default();
        installed.add(
            "demo@local",
            PluginInstallationEntry {
                scope: PluginScope::User,
                project_path: None,
                install_path: install.clone(),
                // No version: the pre-switch manifest had none, which is the
                // interesting case — the migration has to fall back to
                // `unknown`, not fail.
                version: None,
                installed_at: None,
                last_updated: None,
                git_commit_sha: None,
            },
        );
        save_installed_plugins(config_root, &installed).unwrap();
        let options = crate::cli_args::Options::try_parse_from(["codeness"]).unwrap();
        let directories = active_plugin_dirs_from(&options, config_root).unwrap();
        let relocated = config_root.join("plugins/cache/local/demo/unknown");
        assert_eq!(directories, vec![relocated.clone()]);
        assert!(
            relocated.join(".claude-plugin/plugin.json").is_file(),
            "the content survived the switch and is loadable where activation points"
        );
        assert!(
            !install.exists(),
            "the flat directory must not be left behind beside the cache"
        );
        let state = load_installed_plugins(config_root).unwrap();
        assert_eq!(
            resolve_installed_content_path(&state, "demo@local"),
            Some(relocated),
            "the record was rewritten to the new location"
        );
    }

    #[test]
    fn active_plugin_dirs_follow_the_recorded_install_path() {
        let root = tempfile::tempdir().unwrap();
        // Two versions of the same plugin in the cache is *not* ambiguous once
        // `installed_plugins.json` says which one is installed — legacy reads
        // the same field (`pluginLoader.ts:2051-2059`).
        let old = root.path().join("plugins/cache/tools/demo/1.0.0");
        let current = root.path().join("plugins/cache/tools/demo/2.0.0");
        for version in [&old, &current] {
            fs::create_dir_all(version.join(".claude-plugin")).unwrap();
            fs::write(
                version.join(".claude-plugin/plugin.json"),
                r#"{"name":"demo"}"#,
            )
            .unwrap();
        }
        fs::write(
            root.path().join("config.json"),
            r#"{"enabledPlugins":{"demo@tools":true}}"#,
        )
        .unwrap();
        let mut installed = InstalledPlugins::default();
        installed.add(
            "demo@tools",
            PluginInstallationEntry {
                scope: PluginScope::User,
                project_path: None,
                install_path: current.clone(),
                version: Some("2.0.0".into()),
                installed_at: None,
                last_updated: None,
                git_commit_sha: None,
            },
        );
        save_installed_plugins(root.path(), &installed).unwrap();
        let options = crate::cli_args::Options::try_parse_from(["codeness"]).unwrap();
        let directories = active_plugin_dirs_from(&options, root.path()).unwrap();
        assert_eq!(directories, vec![current]);
        assert!(
            old.exists(),
            "a superseded version is left for the sweep, never deleted by activation"
        );
    }

    #[test]
    fn enabled_plugin_missing_from_cache_names_the_cache_family_dir() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("config.json"),
            r#"{"enabledPlugins":{"gone@tools":true}}"#,
        )
        .unwrap();
        let options = crate::cli_args::Options::try_parse_from(["codeness"]).unwrap();
        let error = active_plugin_dirs_from(&options, root.path()).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("enabled plugin 'gone@tools' is missing"),
            "{message}"
        );
        // Built with segment joins, not a slash-separated literal: on Windows a
        // `PathBuf::join("a/b/c")` keeps the slashes while the real path does
        // not, and the assertion would then be comparing separator styles.
        let looked = root
            .path()
            .join("plugins")
            .join("cache")
            .join("tools")
            .join("gone");
        assert!(
            message.contains(&looked.display().to_string()),
            "the error names where it looked, in the new layout: {message}"
        );
    }

    #[test]
    fn install_lands_in_the_versioned_cache_and_orphan_sweep_reaps_it() {
        // The black-box proof the refactor exists for: content is *at*
        // cache/{marketplace}/{plugin}/{version}, and the sweep can actually see
        // it — under the old flat layout this second half was a no-op walk.
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let marketplace = write_versioned_marketplace(root.path(), "tools", "demo", "1.2.3");
        add_local_marketplace(&config_root, &marketplace, None).unwrap();

        let entry = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();
        let versioned = config_root
            .join("plugins")
            .join("cache")
            .join("tools")
            .join("demo")
            .join("1.2.3");
        assert_eq!(
            entry.install_path, versioned,
            "content goes at the legacy versioned cache path"
        );
        assert!(entry.install_path.is_dir());
        assert!(
            entry
                .install_path
                .join(".claude-plugin/plugin.json")
                .is_file()
        );
        assert_eq!(
            get_versioned_cache_path(&plugin_content_root(&config_root), "demo@tools", "1.2.3"),
            entry.install_path,
            "get_versioned_cache_path has a production caller"
        );
        assert!(
            !flat_root(&config_root).exists(),
            "nothing was written to the pre-switch flat root"
        );
        assert!(
            !read_subdirs(&config_root.join("plugins/cache"))
                .iter()
                .any(|name| name.starts_with(".stage-")),
            "the staging directory was consumed by the rename"
        );
        // The state file records that same path, which is what keeps the sweep
        // off a live plugin.
        let state = load_installed_plugins(&config_root).unwrap();
        assert_eq!(
            resolve_installed_content_path(&state, "demo@tools"),
            Some(entry.install_path.clone())
        );

        let env = env_at(root.path().to_str().unwrap());
        // Installed: a sweep must not touch it (Pass 1 would clear a marker,
        // Pass 2 skips installed versions outright).
        let report = cleanup_orphaned_plugin_versions(&env, &config_root, &state, now_millis());
        assert!(report.deleted.is_empty(), "{report:?}");
        assert!(report.stamped.is_empty(), "{report:?}");
        assert!(entry.install_path.exists());

        // Uninstalled: legacy marks and leaves (`pluginOperations.ts:525-527`).
        let outcome =
            uninstall_plugin_scope_in(&config_root, "demo@tools", false, &PluginDirEnv::default())
                .unwrap();
        assert_eq!(outcome.orphaned, vec![entry.install_path.clone()]);
        assert!(
            entry.install_path.exists(),
            "uninstall marks the version directory, it does not delete it"
        );
        assert!(orphaned_at_path(&entry.install_path).is_file());
        let after_uninstall = load_installed_plugins(&config_root).unwrap();
        assert!(!after_uninstall.is_installed("demo@tools"));
        // A sweep the same day keeps it — that is the 7-day grace.
        let same_day =
            cleanup_orphaned_plugin_versions(&env, &config_root, &after_uninstall, now_millis());
        assert!(same_day.deleted.is_empty(), "{same_day:?}");
        assert!(entry.install_path.exists());
        // A sweep a week later deletes it, and the emptied plugin dir with it.
        let after_week = cleanup_orphaned_plugin_versions(
            &env,
            &config_root,
            &after_uninstall,
            now_millis() + CLEANUP_AGE_MS + 1,
        );
        assert_eq!(after_week.deleted, vec![entry.install_path.clone()]);
        assert!(!entry.install_path.exists());
        assert!(
            !config_root.join("plugins/cache/tools/demo").exists(),
            "the emptied plugin dir is reaped too (`cacheUtils.ts:108`)"
        );
    }

    #[test]
    fn reinstalling_an_orphaned_version_resurrects_it() {
        // The 7-day grace is only useful if coming back to the same version
        // makes it live again rather than racing a pending delete.
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let marketplace = write_versioned_marketplace(root.path(), "tools", "demo", "1.2.3");
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let entry = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();
        uninstall_plugin(&config_root, "demo@tools").unwrap();
        assert!(orphaned_at_path(&entry.install_path).is_file());

        let again = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();
        assert_eq!(again.install_path, entry.install_path);
        assert!(
            !orphaned_at_path(&entry.install_path).exists(),
            "the rename replaced the tree wholesale, so no stale marker survives"
        );
        let state = load_installed_plugins(&config_root).unwrap();
        let report = cleanup_orphaned_plugin_versions(
            &env_at(root.path().to_str().unwrap()),
            &config_root,
            &state,
            now_millis() + CLEANUP_AGE_MS * 4,
        );
        assert!(
            report.deleted.is_empty(),
            "a live version is never reaped: {report:?}"
        );
        assert!(entry.install_path.exists());
    }

    #[test]
    fn two_versions_of_one_plugin_coexist_in_the_cache() {
        // The whole point of the version dimension: upgrading does not destroy
        // the tree a running session already loaded, it orphans the old one.
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let marketplace = write_versioned_marketplace(root.path(), "tools", "demo", "1.0.0");
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let first = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();
        assert_eq!(first.version.as_deref(), Some("1.0.0"));
        // Rewrite the marketplace entry's version, as an upstream release would.
        write_versioned_marketplace_manifest(&marketplace, "tools", "demo", "2.0.0");
        let second = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();
        assert_eq!(second.version.as_deref(), Some("2.0.0"));
        assert_ne!(first.install_path, second.install_path);
        assert!(
            first.install_path.exists(),
            "the previous version is untouched — no in-place overwrite"
        );
        assert!(second.install_path.exists());
        assert!(
            plugin_content_family_dir(&config_root, "demo@tools")
                .join("2.0.0")
                .is_dir()
        );
    }

    #[test]
    fn migration_rewrites_recorded_install_paths_and_parks_strays() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let flat = flat_root(&config_root).join("demo@tools");
        fs::create_dir_all(flat.join(".claude-plugin")).unwrap();
        fs::write(
            flat.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.0.0"}"#,
        )
        .unwrap();
        let stray = flat_root(&config_root).join("stray@tools");
        fs::create_dir_all(stray.join(".claude-plugin")).unwrap();
        fs::write(
            stray.join(".claude-plugin/plugin.json"),
            r#"{"name":"stray"}"#,
        )
        .unwrap();
        // A record that *has* a version: that version wins over `unknown`.
        let mut installed = InstalledPlugins::default();
        installed.add(
            "demo@tools",
            PluginInstallationEntry {
                scope: PluginScope::User,
                project_path: None,
                install_path: flat.clone(),
                version: Some("1.0.0".into()),
                installed_at: None,
                last_updated: None,
                git_commit_sha: None,
            },
        );
        save_installed_plugins(&config_root, &installed).unwrap();

        let migration = migrate_legacy_install_layout(&config_root);
        assert_eq!(
            migration.relocated,
            vec![(
                "demo@tools".to_owned(),
                config_root.join("plugins/cache/tools/demo/1.0.0")
            )]
        );
        assert_eq!(
            migration.unreferenced,
            vec![(
                "stray@tools".to_owned(),
                config_root.join("plugins/cache/tools/stray/unknown")
            )]
        );
        assert!(migration.notes.is_empty(), "{:?}", migration.notes);
        assert!(!flat.exists());
        assert!(!stray.exists());
        // The state file now points at the relocated content.
        let state = load_installed_plugins(&config_root).unwrap();
        assert_eq!(
            resolve_installed_content_path(&state, "demo@tools"),
            Some(config_root.join("plugins/cache/tools/demo/1.0.0"))
        );
        // Idempotent, and the empty flat root is gone.
        assert!(!flat_root(&config_root).exists());
        assert_eq!(
            migrate_legacy_install_layout(&config_root),
            LayoutMigration::default()
        );
    }

    #[test]
    fn migration_leaves_an_unparseable_tree_alone() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let flat = flat_root(&config_root);
        fs::create_dir_all(flat.join("not-an-id").join(".claude-plugin")).unwrap();
        fs::write(
            flat.join("not-an-id/.claude-plugin/plugin.json"),
            r#"{"name":"x"}"#,
        )
        .unwrap();
        let migration = migrate_legacy_install_layout(&config_root);
        assert!(migration.relocated.is_empty() && migration.unreferenced.is_empty());
        assert!(
            migration
                .notes
                .iter()
                .any(|note| note.contains("unrecognized") && note.contains("not-an-id")),
            "{:?}",
            migration.notes
        );
        assert!(flat.join("not-an-id").exists(), "not ours to interpret");
        // A broken state file must not move anything either.
        fs::write(installed_plugins_path(&config_root), "not json").unwrap();
        let blocked = migrate_legacy_install_layout(&config_root);
        assert!(blocked.relocated.is_empty());
        assert!(blocked.notes[0].starts_with("Failed to load installed plugins: "));
    }

    /// `{pluginsDir}/installed` — the pre-switch root, spelled through the
    /// public helper so a test asserting "nothing wrote there" tracks a rename.
    fn flat_root(config_root: &Path) -> PathBuf {
        legacy_install_root(config_root)
    }

    /// A marketplace whose plugin carries a manifest version, so the versioned
    /// cache path is predictable.
    fn write_versioned_marketplace(
        root: &Path,
        marketplace_name: &str,
        plugin_name: &str,
        version: &str,
    ) -> PathBuf {
        let dir = write_marketplace(
            root,
            marketplace_name,
            &format!(
                r#"{{"name":"{plugin_name}","source":"./{plugin_name}","version":"{version}"}}"#
            ),
        );
        write_plugin_at(&dir, plugin_name, version);
        dir
    }

    fn write_plugin_at(marketplace: &Path, plugin_name: &str, version: &str) {
        let source = marketplace.join(plugin_name);
        fs::create_dir_all(source.join(".claude-plugin")).unwrap();
        fs::write(
            source.join(".claude-plugin/plugin.json"),
            format!(r#"{{"name":"{plugin_name}","version":"{version}"}}"#),
        )
        .unwrap();
    }

    /// Swap the marketplace entry's declared version (and the plugin manifest's)
    /// in place, the way an upstream release would.
    fn write_versioned_marketplace_manifest(
        marketplace: &Path,
        name: &str,
        plugin: &str,
        version: &str,
    ) {
        write_plugin_at(marketplace, plugin, version);
        fs::write(
            marketplace.join(".claude-plugin/marketplace.json"),
            format!(
                r#"{{"name":"{name}","owner":{{"name":"tester"}},"plugins":[{{"name":"{plugin}","source":"./{plugin}","version":"{version}"}}]}}"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn discovery_walks_the_three_level_cache_tree() {
        let root = tempfile::tempdir().unwrap();
        let version = root
            .path()
            .join("plugins")
            .join("cache")
            .join("tools")
            .join("demo")
            .join("1.2.3");
        fs::create_dir_all(version.join(".claude-plugin")).unwrap();
        fs::write(
            version.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.2.3"}"#,
        )
        .unwrap();
        // A zip-cache sibling must not be mistaken for a plugin root.
        fs::write(version.with_extension("zip"), "zipf").unwrap();
        let report = discover(&[root.path().join("plugins")]);
        assert_eq!(report.plugins.len(), 1, "{:?}", report.diagnostics);
        assert_eq!(report.plugins[0].root, version);
        assert_eq!(
            report.plugins[0].plugin_id.as_deref(),
            Some("demo@tools"),
            "a cache directory is named after the version, so the id comes from the two levels above"
        );
    }
    #[test]
    fn malformed_manifest_is_an_error() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".claude-plugin")).unwrap();
        fs::write(root.path().join(".claude-plugin/plugin.json"), "{}\n").unwrap();
        assert!(load(root.path()).is_err());
    }

    #[test]
    fn prompt_activation_allows_markdown_components_only() {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest).unwrap();
        fs::create_dir_all(root.path().join("commands")).unwrap();
        fs::create_dir_all(root.path().join("skills")).unwrap();
        fs::write(
            manifest.join("plugin.json"),
            r#"{"name":"prompts","commands":"./commands/","skills":"./skills/"}"#,
        )
        .unwrap();
        let descriptor = load(root.path()).unwrap();
        assert!(validate_prompt_activation(&descriptor).is_ok());
    }

    #[test]
    fn prompt_activation_rejects_native_components() {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest).unwrap();
        fs::write(
            manifest.join("plugin.json"),
            r#"{"name":"native","lspServers":{"demo":{"command":"demo-lsp","extensionToLanguage":{".rs":"rust"}}}}"#,
        )
        .unwrap();
        let descriptor = load(root.path()).unwrap();
        assert!(
            descriptor
                .components
                .iter()
                .any(|component| component.kind == "lsp"),
            "lspServers is the legacy manifest field and must produce an lsp component"
        );
        let error = validate_prompt_activation(&descriptor).unwrap_err();
        assert!(error.to_string().contains("lsp"));
    }

    #[test]
    fn a_bare_lsp_manifest_key_is_stripped_like_legacy() {
        // Probe against the real schema under bun:
        // `PluginManifestSchema().safeParse({name:'p',lsp:{...}})` succeeds and
        // its data is just `{name:'p'}` — unknown top-level keys are stripped,
        // so a bare `lsp` key must not become a component (which would refuse
        // a plugin legacy loads).
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest).unwrap();
        fs::write(
            manifest.join("plugin.json"),
            r#"{"name":"stray","lsp":{"servers":{}}}"#,
        )
        .unwrap();
        let descriptor = load(root.path()).unwrap();
        assert!(
            !descriptor
                .components
                .iter()
                .any(|component| component.kind == "lsp")
        );
        validate_prompt_activation(&descriptor).unwrap();
    }

    #[test]
    fn prompt_activation_rejects_missing_component_source() {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest).unwrap();
        fs::write(
            manifest.join("plugin.json"),
            r#"{"name":"missing","commands":"./commands/"}"#,
        )
        .unwrap();
        let descriptor = load(root.path()).unwrap();
        assert!(validate_prompt_activation(&descriptor).is_err());
    }

    #[test]
    fn marketplace_manifest_parses_and_validates() {
        let root = tempfile::tempdir().unwrap();
        let dir = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"formatter","source":"./formatter","description":"fmt"},
               {"name":"linter","source":{"source":"npm","package":"@acme/linter","version":"^1.0.0"}}"#,
        );
        let manifest = load_marketplace_manifest(&dir).unwrap();
        assert_eq!(manifest.name, "tools");
        assert_eq!(manifest.plugins.len(), 2);
        assert_eq!(manifest.plugins[0].name, "formatter");
        assert!(manifest.plugins[0].strict);
        assert!(manifest.plugins[0].tags.is_empty());
        assert_eq!(manifest.root, dir.canonicalize().unwrap());
        // Errors are empty; the single diagnostic is legacy's "no marketplace
        // description" warning (`validatePlugin.ts:490-497`), which fires for
        // any manifest without `metadata.description`.
        let diagnostics = validate_marketplace(&manifest);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].severity, PluginDiagnosticSeverity::Warning);
        assert_eq!(diagnostics[0].field, "metadata.description");
        assert!(
            diagnostics[0]
                .message
                .starts_with("No marketplace description")
        );
        // A manifest without an owner is a schema problem, not a parse failure.
        let bare = root.path().join("bare");
        fs::create_dir_all(&bare).unwrap();
        fs::write(
            bare.join("marketplace.json"),
            r#"{"name":"bare","plugins":[{"name":"a","source":"./a"}]}"#,
        )
        .unwrap();
        let manifest = load_marketplace_manifest(&bare).unwrap();
        let diagnostics = validate_marketplace(&manifest);
        let errors = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == PluginDiagnosticSeverity::Error)
            .count();
        assert_eq!(errors, 1, "missing owner: {diagnostics:?}");
        assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");

        // Missing name / source and spaced names are hard errors.
        assert!(
            parse_marketplace_manifest(
                &serde_json::json!({"plugins":[]}),
                PathBuf::from("."),
                PathBuf::from("marketplace.json")
            )
            .is_err()
        );
        assert!(
            parse_marketplace_manifest(
                &serde_json::json!({"name":"m","plugins":[{"name":"a b","source":"./a"}]}),
                PathBuf::from("."),
                PathBuf::from("marketplace.json")
            )
            .is_err()
        );
        assert!(
            parse_marketplace_manifest(
                &serde_json::json!({"name":"m","plugins":[{"name":"a"}]}),
                PathBuf::from("."),
                PathBuf::from("marketplace.json")
            )
            .is_err()
        );
    }

    /// `PluginSourceSchema` (`schemas.ts:1062-1161`) applied to a marketplace
    /// entry's `source`, which is where legacy first sees it
    /// (`PluginMarketplaceEntrySchema`, `:1254-1285`).
    ///
    /// Probe against the real schema under bun
    /// (`src/utils/plugins/schemas.ts`, `PluginSourceSchema().safeParse`):
    ///
    /// ```text
    /// "./a"                    -> OK
    /// "a" | "/abs/a" | "../a" | "a/b"
    ///                          -> Invalid string: must start with "./"
    /// 42                       -> Invalid input
    /// ```
    ///
    /// The union's only string arm is `RelativePath` = `z.string().startsWith`.
    /// `('./')`, so bare spellings have nowhere to go; zod's
    /// `handleUnionResults` keeps that arm's check message because it is the one
    /// non-aborted branch, and reports `Invalid input` once none is.
    /// `parseFileWithSchema` (`marketplaceManager.ts:1372-1406`) turns the
    /// failure into `Invalid schema: <file> <path>: <message>`, which is the
    /// envelope asserted here.
    #[test]
    fn marketplace_plugin_source_spelling_follows_plugin_source_schema() {
        let root = tempfile::tempdir().unwrap();
        let parse = |source: Value| {
            parse_marketplace_manifest(
                &serde_json::json!({
                    "name": "m",
                    "owner": {"name": "o"},
                    "plugins": [{"name": "a", "source": source}],
                }),
                root.path().to_path_buf(),
                root.path().join("marketplace.json"),
            )
        };
        for accepted in ["./a", "./a/b", "./"] {
            assert!(
                parse(Value::String(accepted.to_owned())).is_ok(),
                "legacy accepts the relative spelling {accepted:?}"
            );
        }
        for rejected in ["a", "/abs/a", "../a", "a/b"] {
            let error = parse(Value::String(rejected.to_owned()))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("Invalid schema: ")
                    && error.ends_with("plugins.0.source: Invalid string: must start with \"./\""),
                "bare source {rejected:?} must fail with legacy's union message: {error}"
            );
        }
        // No union arm survives as a check failure, so zod reports the union
        // itself rather than a branch message.
        let error = parse(serde_json::json!(42)).unwrap_err().to_string();
        assert!(
            error.ends_with("plugins.0.source: Invalid input"),
            "{error}"
        );
        // The index is the entry's, not the first failing one's.
        let error = parse_marketplace_manifest(
            &serde_json::json!({
                "name": "m",
                "owner": {"name": "o"},
                "plugins": [
                    {"name": "ok", "source": "./ok"},
                    {"name": "bad", "source": "bad"},
                ],
            }),
            root.path().to_path_buf(),
            root.path().join("marketplace.json"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.ends_with("plugins.1.source: Invalid string: must start with \"./\""),
            "{error}"
        );
    }

    /// The reporting mirror of the loader gate in
    /// [`marketplace_plugin_source_spelling_follows_plugin_source_schema`]:
    /// a manifest assembled without [`parse_marketplace_manifest`] still gets
    /// the same finding from `plugin validate`'s error block.
    #[test]
    fn validate_marketplace_reports_a_bare_source_at_the_entry_path() {
        let root = tempfile::tempdir().unwrap();
        let manifest = MarketplaceManifest {
            name: "tools".to_owned(),
            owner: Some(MarketplaceOwner {
                name: Some("tester".to_owned()),
                email: None,
                url: None,
            }),
            plugins: vec![
                MarketplacePlugin {
                    name: "bare".to_owned(),
                    source: Value::String("bare".to_owned()),
                    description: None,
                    version: None,
                    category: None,
                    tags: Vec::new(),
                    strict: true,
                    dependencies: Vec::new(),
                },
                MarketplacePlugin {
                    name: "relative".to_owned(),
                    source: Value::String("./relative".to_owned()),
                    description: None,
                    version: None,
                    category: None,
                    tags: Vec::new(),
                    strict: true,
                    dependencies: Vec::new(),
                },
            ],
            force_remove_deleted_plugins: false,
            plugin_root: None,
            description: Some("fixture".to_owned()),
            allow_cross_marketplace_dependencies_on: Vec::new(),
            root: root.path().to_path_buf(),
            manifest_path: root.path().join("marketplace.json"),
        };
        let diagnostics = validate_marketplace(&manifest);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].severity, PluginDiagnosticSeverity::Error);
        assert_eq!(diagnostics[0].field, "plugins.0.source");
        assert_eq!(
            diagnostics[0].message,
            "Invalid string: must start with \"./\""
        );
    }

    /// One marketplace document exercising every field the schema declares, to
    /// keep the accept side of the `./` rule from also rejecting valid shapes
    /// (every object arm of `PluginSourceSchema`, `metadata.pluginRoot`,
    /// dependencies, `strict: false`).
    #[test]
    fn a_full_marketplace_manifest_parses_without_diagnostics() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("tools");
        fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        fs::write(
            dir.join(".claude-plugin/marketplace.json"),
            r#"{
                "name": "tools",
                "owner": {"name": "Tester", "email": "t@example.com", "url": "https://example.com"},
                "metadata": {
                    "description": "A full marketplace",
                    "version": "1.0.0",
                    "pluginRoot": "./plugins"
                },
                "forceRemoveDeletedPlugins": true,
                "allowCrossMarketplaceDependenciesOn": ["other"],
                "plugins": [
                    {"name": "local", "source": "./local", "description": "local plugin",
                     "category": "dev", "tags": ["a", "b"], "strict": false,
                     "dependencies": ["dep@tools"]},
                    {"name": "from-npm", "source": {"source": "npm", "package": "@acme/plugin", "version": "^1.0.0", "registry": "https://registry.test"}},
                    {"name": "from-pip", "source": {"source": "pip", "package": "acme-plugin", "version": ">=1.0.0"}},
                    {"name": "from-git", "source": {"source": "git-subdir", "url": "https://example.test/repo.git", "path": "tools/plugin", "ref": "main"}},
                    {"name": "from-github", "source": {"source": "github", "repo": "acme/plugin", "ref": "main", "sha": "0123456789abcdef0123456789abcdef01234567"}},
                    {"name": "from-url", "source": {"source": "url", "url": "https://example.test/repo.git", "sha": "0123456789abcdef0123456789abcdef01234567"}}
                ]
            }"#,
        )
        .unwrap();
        let manifest = load_marketplace_manifest(&dir).unwrap();
        assert_eq!(manifest.name, "tools");
        assert_eq!(
            manifest
                .owner
                .as_ref()
                .and_then(|owner| owner.name.as_deref()),
            Some("Tester")
        );
        assert_eq!(manifest.plugin_root.as_deref(), Some("./plugins"));
        assert_eq!(manifest.description.as_deref(), Some("A full marketplace"));
        assert!(manifest.force_remove_deleted_plugins);
        assert_eq!(manifest.allow_cross_marketplace_dependencies_on, ["other"]);
        assert_eq!(manifest.plugins.len(), 6);
        let local = &manifest.plugins[0];
        assert_eq!(local.source, Value::String("./local".to_owned()));
        assert_eq!(local.category.as_deref(), Some("dev"));
        assert_eq!(local.tags, ["a", "b"]);
        assert!(
            !local.strict,
            "strict is the entry's own value when present"
        );
        assert_eq!(
            local
                .dependencies
                .iter()
                .map(|dependency| dependency.name.as_str())
                .collect::<Vec<_>>(),
            ["dep@tools"]
        );
        assert!(
            manifest.plugins[1].strict,
            "strict defaults to true (`PluginMarketplaceEntrySchema`, schemas.ts:1277-1284)"
        );
        let diagnostics = validate_marketplace(&manifest);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    /// The schema's kind set through the loader gate: one string arm and five
    /// object arms (`PluginSourceSchema`, `schemas.ts:1062-1161`). A manifest the
    /// legacy schema rejects must not load here either, and every accepted form
    /// must.
    ///
    /// `directory`/`file` are the probes this lane started from — legacy answers
    /// `Invalid input` for both, because the union has no arm for them. `git` is
    /// the third: it was a port-only extension until R8, and legacy has no `git`
    /// arm at all (`pluginLoader.ts:948` spells the clone arm `url`), so a
    /// manifest carrying it is rejected here for the same reason.
    #[test]
    fn marketplace_plugin_source_kinds_follow_plugin_source_schema() {
        let root = tempfile::tempdir().unwrap();
        let parse = |source: Value| {
            parse_marketplace_manifest(
                &serde_json::json!({
                    "name": "m",
                    "owner": {"name": "o"},
                    "plugins": [{"name": "a", "source": source}],
                }),
                root.path().to_path_buf(),
                root.path().join("marketplace.json"),
            )
        };
        let sha = "0123456789abcdef0123456789abcdef01234567";
        // Every schema arm, with the optional fields spelled.
        for accepted in [
            serde_json::json!("./a"),
            serde_json::json!({"source": "npm", "package": "@acme/plugin", "version": "^1.0.0", "registry": "https://registry.test"}),
            serde_json::json!({"source": "pip", "package": "acme-plugin", "version": "==1.0.0", "registry": "https://pypi.test"}),
            serde_json::json!({"source": "url", "url": "https://example.test/r.git", "ref": "main", "sha": sha}),
            serde_json::json!({"source": "github", "repo": "acme/plugin", "ref": "main", "sha": sha}),
            serde_json::json!({"source": "git-subdir", "url": "https://example.test/r.git", "path": "tools/plugin", "ref": "v1", "sha": sha}),
            // `z.object` strips unknown keys, so an extra field is not a failure.
            serde_json::json!({"source": "npm", "package": "x", "path": "ignored"}),
        ] {
            assert!(parse(accepted.clone()).is_ok(), "{accepted} must load");
        }
        // `git` is not an arm: legacy's only git spelling under
        // `PluginSourceSchema` is `url` (`pluginLoader.ts:948`), so a manifest
        // that clones through `git` must fail exactly like `directory`/`file`.
        for rejected in [
            serde_json::json!({"source": "directory", "path": "linter"}),
            serde_json::json!({"source": "file", "path": "linter.json"}),
            serde_json::json!({"source": "git", "url": "file:///repo.git"}),
            serde_json::json!({"source": "git", "url": "file:///repo.git", "ref": "release"}),
            serde_json::json!({"source": "git"}),
            serde_json::json!({"source": "bogus"}),
            serde_json::json!({"source": "npm"}),
            serde_json::json!({"source": "npm", "package": 42}),
            serde_json::json!({"source": "npm", "package": "x", "version": 5}),
            serde_json::json!({"source": "pip", "package": false}),
            serde_json::json!({"source": "pip", "package": "p", "registry": 5}),
            serde_json::json!({"source": "github", "repo": "acme/plugin", "ref": 5}),
            serde_json::json!({"source": "url", "url": 5}),
            serde_json::json!({"source": "git-subdir", "url": "https://example.test/r.git"}),
            serde_json::json!({"source": "git-subdir", "url": "https://example.test/r.git", "path": 5}),
        ] {
            let error = parse(rejected.clone()).unwrap_err().to_string();
            assert!(
                error.ends_with("plugins.0.source: Invalid input"),
                "{rejected} must fail the union: {error}"
            );
        }
        // A value that only fails a *check* keeps its own path and message,
        // because zod surfaces the one branch that did not abort.
        let error = parse(serde_json::json!({"source": "git-subdir", "url": "u", "path": ""}))
            .unwrap_err()
            .to_string();
        assert!(
            error.ends_with(
                "plugins.0.source.path: Too small: expected string to have >=1 characters"
            ),
            "{error}"
        );
        let error = parse(serde_json::json!({"source": "url", "url": "u", "sha": "abc"}))
            .unwrap_err()
            .to_string();
        assert!(
            error.ends_with(
                "plugins.0.source.sha: Too small: expected string to have >=40 characters, \
                 plugins.0.source.sha: Must be a full 40-character lowercase git commit SHA"
            ),
            "{error}"
        );
        let error = parse(serde_json::json!({
            "source": "npm", "package": "x", "registry": "nope"
        }))
        .unwrap_err()
        .to_string();
        assert!(
            error.ends_with("plugins.0.source.registry: Invalid URL"),
            "{error}"
        );
    }

    /// `plugin validate` reports what `PluginMarketplaceSchema`'s safeParse
    /// produces (`marketplaceManager.ts:1397-1404`) for a manifest that never
    /// went through [`parse_marketplace_manifest`], so the reporting side has to
    /// agree with that gate instead of keeping a private list of known kinds.
    /// `directory`, `file` and `git` are not `PluginSourceSchema` arms, so each
    /// is the union's own `Invalid input` at the source path; a real arm that
    /// fails only a check keeps its own path and message.
    #[test]
    fn validate_marketplace_reports_plugin_source_schema_issues() {
        let root = tempfile::tempdir().unwrap();
        let source_diagnostics = |source: Value| {
            let manifest = MarketplaceManifest {
                name: "tools".to_owned(),
                owner: Some(MarketplaceOwner {
                    name: Some("tester".to_owned()),
                    email: None,
                    url: None,
                }),
                plugins: vec![MarketplacePlugin {
                    name: "odd".to_owned(),
                    source,
                    description: None,
                    version: None,
                    category: None,
                    tags: Vec::new(),
                    strict: true,
                    dependencies: Vec::new(),
                }],
                force_remove_deleted_plugins: false,
                plugin_root: None,
                description: Some("fixture".to_owned()),
                allow_cross_marketplace_dependencies_on: Vec::new(),
                root: root.path().to_path_buf(),
                manifest_path: root.path().join("marketplace.json"),
            };
            validate_marketplace(&manifest)
                .into_iter()
                .filter(|diagnostic| diagnostic.field.starts_with("plugins.0.source"))
                .collect::<Vec<_>>()
        };

        for source in [
            serde_json::json!({"source": "directory", "path": "linter"}),
            serde_json::json!({"source": "file", "path": "linter.json"}),
            serde_json::json!({"source": "git", "url": "file:///repo.git"}),
            serde_json::json!({"source": "bogus"}),
            serde_json::json!({"source": "npm"}),
            serde_json::json!(42),
        ] {
            let diagnostics = source_diagnostics(source.clone());
            assert_eq!(diagnostics.len(), 1, "{source}: {diagnostics:?}");
            assert_eq!(diagnostics[0].severity, PluginDiagnosticSeverity::Error);
            assert_eq!(diagnostics[0].field, "plugins.0.source", "{source}");
            assert_eq!(diagnostics[0].message, "Invalid input", "{source}");
        }

        let diagnostics = source_diagnostics(serde_json::json!({
            "source": "url", "url": "u", "sha": "abc"
        }));
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.field.as_str(), diagnostic.message.as_str()))
                .collect::<Vec<_>>(),
            [
                (
                    "plugins.0.source.sha",
                    "Too small: expected string to have >=40 characters"
                ),
                (
                    "plugins.0.source.sha",
                    "Must be a full 40-character lowercase git commit SHA"
                ),
            ]
        );
        let diagnostics = source_diagnostics(serde_json::json!({
            "source": "npm", "package": "x", "registry": "nope"
        }));
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.field.as_str(), diagnostic.message.as_str()))
                .collect::<Vec<_>>(),
            [("plugins.0.source.registry", "Invalid URL")]
        );
    }

    /// Replaces `remote_plugin_sources_are_explicitly_unsupported`, which
    /// pinned the gap (`contains("requires a fetch step")`) rather than legacy
    /// behaviour. Remote sources are implemented now, so this asserts the two
    /// facts that matter instead:
    ///
    /// 1. the **local** resolver still refuses a remote kind, and says which
    ///    resolver does fetch it — a caller that reaches the wrong entry point
    ///    gets a routing error, not a silent empty tree;
    /// 2. the shared resolver dispatches a remote kind into the fetch path,
    ///    proven by the observable it produces with no network and no git:
    ///    the git-availability refusal. A resolver that still short-circuited
    ///    at "unsupported" could not produce that message.
    #[test]
    fn remote_plugin_sources_route_to_the_fetcher_and_the_local_resolver_refuses_them() {
        let root = tempfile::tempdir().unwrap();
        let dir = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"remote","source":{"source":"github","repo":"a/b"}}"#,
        );
        let manifest = load_marketplace_manifest(&dir).unwrap();
        let error = resolve_local_plugin_source(&manifest, &manifest.plugins[0]).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("is remote"), "{text}");
        assert!(text.contains("materialize_plugin_source"), "{text}");

        // The fetch path is reachable, and its precondition is stated by name.
        // `CODENESS_PLUGIN_GIT_EXE` is pointed at a path that does not exist so
        // the outcome does not depend on whether this host has git installed.
        //
        // The resolver takes the executable as a parameter instead of reading
        // the override itself, so this test never touches process-global state
        // and cannot race the other tests in this binary.
        let config_root = root.path().join("config");
        let error = materialize_plugin_source_with_git(
            &config_root,
            &manifest,
            &manifest.plugins[0],
            Some(root.path().join("no-git-here")),
        )
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("not a file"), "{text}");
        assert!(
            !text.contains("requires a fetch step"),
            "the old gap message must be gone: {text}"
        );
    }

    #[test]
    fn local_sources_still_resolve_without_any_fetch() {
        // The dispatch boundary: a relative string source never enters the fetch
        // path, so it resolves even with the git override pointed at nothing. It
        // is the only local form — `directory`/`file` objects are not
        // `PluginSourceSchema` arms, so the loader rejects them instead.
        let root = tempfile::tempdir().unwrap();
        let dir = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"local","source":"./local"}"#,
        );
        fs::create_dir_all(dir.join("local")).unwrap();
        let manifest = load_marketplace_manifest(&dir).unwrap();
        let config_root = root.path().join("config");
        let fetched = materialize_plugin_source_with_git(
            &config_root,
            &manifest,
            &manifest.plugins[0],
            Some(root.path().join("no-git-here")),
        )
        .unwrap();
        assert!(fetched.path.is_dir(), "{:?}", fetched.path);
        assert!(fetched.cleanup.is_none());
        assert!(fetched.git_commit_sha.is_none());
    }

    #[test]
    fn marketplace_install_enable_and_uninstall_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let marketplace = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"demo","source":"./demo","description":"demo plugin","version":"1.2.3"}"#,
        );
        // The plugin itself.
        let plugin_dir = marketplace.join("demo");
        fs::create_dir_all(plugin_dir.join(".claude-plugin")).unwrap();
        fs::write(
            plugin_dir.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.2.3","skills":"./skills/"}"#,
        )
        .unwrap();
        fs::create_dir_all(plugin_dir.join("skills/review")).unwrap();
        fs::write(
            plugin_dir.join("skills/review/SKILL.md"),
            "---\nname: review\n---\nReview $ARGUMENTS",
        )
        .unwrap();

        let config_root = root.path().join("config");
        let known = add_local_marketplace(&config_root, &marketplace, None).unwrap();
        assert_eq!(known.name, "tools");

        let available = available_plugins(&config_root).unwrap();
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].id, "demo@tools");
        assert!(!available[0].installed);
        assert!(!available[0].enabled);
        assert_eq!(available[0].version.as_deref(), Some("1.2.3"));

        let entry = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();
        assert_eq!(entry.version.as_deref(), Some("1.2.3"));
        assert!(entry.install_path.is_dir());
        assert!(entry.installed_at.is_some());
        // The installed copy is a real, loadable plugin with its skills.
        let installed = load(&entry.install_path).unwrap();
        assert_eq!(installed.name, "demo");
        assert_eq!(plugin_skills(&installed).unwrap().len(), 1);

        // State round-trips through installed_plugins.json.
        let state = load_installed_plugins(&config_root).unwrap();
        assert!(state.is_installed("demo@tools"));
        assert_eq!(
            state
                .installation("demo@tools", PluginScope::User)
                .unwrap()
                .scope,
            PluginScope::User
        );
        let file: Value = serde_json::from_str(
            &fs::read_to_string(installed_plugins_path(&config_root)).unwrap(),
        )
        .unwrap();
        assert_eq!(file["version"], 2);
        assert!(file["plugins"]["demo@tools"][0]["installPath"].is_string());

        set_plugin_enabled(&config_root, "demo@tools", true).unwrap();
        assert!(
            enabled_plugin_ids(&config_root)
                .unwrap()
                .contains("demo@tools")
        );
        let available = available_plugins(&config_root).unwrap();
        assert!(available[0].installed && available[0].enabled);

        set_plugin_enabled(&config_root, "demo@tools", false).unwrap();
        assert!(
            !enabled_plugin_ids(&config_root)
                .unwrap()
                .contains("demo@tools")
        );
        let config: Value =
            serde_json::from_str(&fs::read_to_string(config_path(&config_root)).unwrap()).unwrap();
        assert_eq!(config["enabledPlugins"]["demo@tools"], false);

        assert_eq!(uninstall_plugin(&config_root, "demo@tools").unwrap(), 1);
        assert!(
            !load_installed_plugins(&config_root)
                .unwrap()
                .is_installed("demo@tools")
        );
        assert!(uninstall_plugin(&config_root, "demo@tools").is_err());

        let removed = remove_marketplace(&config_root, "tools").unwrap();
        assert_eq!(removed.name, "tools");
        assert!(available_plugins(&config_root).unwrap().is_empty());
        assert!(remove_marketplace(&config_root, "tools").is_err());
    }

    #[test]
    fn activation_ignores_builtin_entries_and_unparseable_ids() {
        // `loadPluginsFromMarketplaces`'s filter (`pluginLoader.ts:1906-1915`)
        // keeps an entry only when the key parses as `plugin@marketplace` and
        // its marketplace is not `builtin`; built-ins are materialized by
        // `getBuiltinPlugins()` with the `builtin` sentinel path, and every
        // other key is inert. Probe against the real modules: builtins.ts
        // `BUILTIN_MARKETPLACE_NAME` + the loader's predicate give
        // `alpha@builtin -> false` (excluded), `demo@tools -> true` (kept).
        let root = tempfile::tempdir().unwrap();
        let current = root.path().join("plugins/cache/tools/demo/2.0.0");
        fs::create_dir_all(current.join(".claude-plugin")).unwrap();
        fs::write(
            current.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo"}"#,
        )
        .unwrap();
        fs::write(
            root.path().join("config.json"),
            r#"{"enabledPlugins":{
                "alpha@builtin": true,
                "beta@BUILTIN": false,
                "not-an-id": true,
                "__proto__": true,
                "demo@tools": true
            }}"#,
        )
        .unwrap();
        let mut installed = InstalledPlugins::default();
        installed.add(
            "demo@tools",
            PluginInstallationEntry {
                scope: PluginScope::User,
                project_path: None,
                install_path: current.clone(),
                version: Some("2.0.0".into()),
                installed_at: None,
                last_updated: None,
                git_commit_sha: None,
            },
        );
        save_installed_plugins(root.path(), &installed).unwrap();
        let options = crate::cli_args::Options::try_parse_from(["codeness"]).unwrap();
        // `not-an-id` would previously abort activation with a parse error and
        // `alpha@builtin` with "missing from …"; both are inert in legacy.
        let directories = active_plugin_dirs_from(&options, root.path()).unwrap();
        assert_eq!(directories, vec![current]);

        // A config that names only built-ins activates nothing, and does not
        // fail: legacy's built-in plugins have no directory to add.
        fs::write(
            root.path().join("config.json"),
            r#"{"enabledPlugins":{"alpha@builtin":true}}"#,
        )
        .unwrap();
        let directories = active_plugin_dirs_from(&options, root.path()).unwrap();
        assert!(directories.is_empty(), "{directories:?}");

        // `beta@BUILTIN` does NOT match the case-sensitive `endsWith('@builtin')`,
        // so it stays a marketplace id — and is then missing from the record.
        fs::write(
            root.path().join("config.json"),
            r#"{"enabledPlugins":{"beta@BUILTIN":true}}"#,
        )
        .unwrap();
        let error = active_plugin_dirs_from(&options, root.path()).unwrap_err();
        assert!(error.to_string().contains("beta@BUILTIN"), "{error}");
    }

    #[test]
    fn marketplace_name_schema_matches_the_legacy_refines() {
        // Vectors and messages come from a probe against the real
        // `PluginMarketplaceSchema().safeParse` under bun (see the report for
        // the probe output). Legacy refuses to *load* such a marketplace —
        // `parseFileWithSchema` throws — so parse fails here too.
        let parse = |name: &str| {
            parse_marketplace_manifest(
                &serde_json::json!({"name": name, "owner": {"name": "t"}, "plugins": []}),
                PathBuf::from("."),
                PathBuf::from("marketplace.json"),
            )
        };
        for accepted in [
            "ok-name",
            "anthropic",
            "claude",
            "claude-code-marketplace",
            "knowledge-work-plugins",
            "CLAUDE-CODE-MARKETPLACE",
        ] {
            assert!(parse(accepted).is_ok(), "{accepted} is accepted by legacy");
        }
        let expect = |name: &str, message: &str| {
            let error = parse(name).unwrap_err().to_string();
            assert!(error.contains(message), "{name}: {error}");
        };
        expect(
            "a b",
            "Marketplace name cannot contain spaces. Use kebab-case (e.g., \"my-marketplace\")",
        );
        for name in ["a/b", "a\\b", "x..y", "..", "."] {
            expect(
                name,
                "Marketplace name cannot contain path separators (/ or \\), \"..\" sequences, or be \".\"",
            );
        }
        // Impersonation: the pattern, the allowlist exemption, and the
        // non-ASCII homograph ban (`claude-\u{430}b` uses Cyrillic a).
        for name in [
            "official-claude-plugins",
            "claude-official",
            "anthropic-marketplace-new",
            "claude-plugins-v2",
            "claude-marketplace-x",
            "claude-\u{430}b",
            "my-claude\u{2011}official",
        ] {
            expect(
                name,
                "Marketplace name impersonates an official Anthropic/Claude marketplace",
            );
        }
        expect(
            "inline",
            "Marketplace name \"inline\" is reserved for --plugin-dir session plugins",
        );
        expect(
            "INLINE",
            "Marketplace name \"inline\" is reserved for --plugin-dir session plugins",
        );
        expect(
            "builtin",
            "Marketplace name \"builtin\" is reserved for built-in plugins",
        );
        expect(
            "Builtin",
            "Marketplace name \"builtin\" is reserved for built-in plugins",
        );
        // `validate_marketplace` reports from an already-parsed document, so it
        // re-checks names with the same schema text.
        let parsed = parse_marketplace_manifest(
            &serde_json::json!({"name": "..", "owner": {"name": "t"}, "plugins": []}),
            PathBuf::from("."),
            PathBuf::from("marketplace.json"),
        );
        // (Constructed by hand below — parse refuses it above, which is the
        // point; the reporting surface must not silently accept it either.)
        assert!(parsed.is_err());
        let manifest = MarketplaceManifest {
            name: "..".into(),
            owner: Some(MarketplaceOwner {
                name: Some("t".into()),
                email: None,
                url: None,
            }),
            plugins: Vec::new(),
            force_remove_deleted_plugins: false,
            plugin_root: None,
            description: None,
            allow_cross_marketplace_dependencies_on: Vec::new(),
            root: PathBuf::from("."),
            manifest_path: PathBuf::from("marketplace.json"),
        };
        // Three findings for this hand-built document, in legacy's emission order
        // (`validatePlugin.ts:414-498`): the name error, then the empty-plugins
        // warning, then the missing-description warning.
        let diagnostics = validate_marketplace(&manifest);
        let severities: Vec<PluginDiagnosticSeverity> =
            diagnostics.iter().map(|d| d.severity).collect();
        assert_eq!(
            severities,
            vec![
                PluginDiagnosticSeverity::Error,
                PluginDiagnosticSeverity::Warning,
                PluginDiagnosticSeverity::Warning,
            ],
            "{diagnostics:?}"
        );
        assert_eq!(
            diagnostics[0].message,
            "Marketplace name cannot contain path separators (/ or \\), \"..\" sequences, or be \".\""
        );
        assert_eq!(diagnostics[1].message, "Marketplace has no plugins defined");
        // Plugin ENTRY names are only checked for spaces — legacy accepts
        // separators and dots there (`PluginMarketplaceEntrySchema:1254-1285`).
        let entry = |plugin_name: &str| {
            parse_marketplace_manifest(
                &serde_json::json!({"name":"ok-mkt","owner":{"name":"t"},"plugins":[{"name": plugin_name, "source":"./x"}]}),
                PathBuf::from("."),
                PathBuf::from("marketplace.json"),
            )
        };
        for accepted in ["a/b", "..", ".", "x..y", "builtin"] {
            assert!(entry(accepted).is_ok(), "entry name {accepted}");
        }
        let error = entry("a b").unwrap_err().to_string();
        assert!(
            error.contains(
                "Plugin name cannot contain spaces. Use kebab-case (e.g., \"my-plugin\")"
            ),
            "{error}"
        );
    }

    #[test]
    fn install_rejects_unknown_marketplace_and_plugin() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        assert!(
            install_plugin(&config_root, "demo@missing", PluginScope::User)
                .unwrap_err()
                .to_string()
                .contains("not configured")
        );
        let marketplace = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"other","source":"./other"}"#,
        );
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        assert!(
            install_plugin(&config_root, "demo@tools", PluginScope::User)
                .unwrap_err()
                .to_string()
                .contains("not found in marketplace")
        );
        assert!(parse_plugin_identifier("noatsign").is_err());
        assert!(parse_plugin_identifier("bad name@tools").is_err());
    }

    #[test]
    fn non_strict_marketplace_entry_synthesizes_a_manifest() {
        let root = tempfile::tempdir().unwrap();
        let marketplace = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"loose","source":"./loose","strict":false,"version":"0.1.0"}"#,
        );
        fs::create_dir_all(marketplace.join("loose")).unwrap();
        let config_root = root.path().join("config");
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let entry = install_plugin(&config_root, "loose@tools", PluginScope::User).unwrap();
        let installed = load(&entry.install_path).unwrap();
        assert_eq!(installed.name, "loose");
        assert_eq!(installed.version.as_deref(), Some("0.1.0"));
    }

    #[test]
    fn strict_marketplace_entry_without_a_manifest_fails() {
        let root = tempfile::tempdir().unwrap();
        let marketplace = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"strictly","source":"./strictly"}"#,
        );
        fs::create_dir_all(marketplace.join("strictly")).unwrap();
        let config_root = root.path().join("config");
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let error = install_plugin(&config_root, "strictly@tools", PluginScope::User).unwrap_err();
        assert!(error.to_string().contains("strict"), "{error}");
    }

    #[test]
    fn plugin_source_may_not_escape_the_marketplace_root() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let marketplace = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"escapee","source":"../outside"}"#,
        );
        // The schema gate fires first: `PluginSourceSchema`'s only string arm is
        // `RelativePath = z.string().startsWith('./')` (`schemas.ts:162`), so a
        // `../` source never parses and the document is refused at load
        // (`parseFileWithSchema`, `marketplaceManager.ts:1372-1406`). The
        // resolver's containment guard is therefore unreachable through this
        // path — asserted, not assumed.
        let error = load_marketplace_manifest(&marketplace)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("Invalid schema: ")
                && error.ends_with("plugins.0.source: Invalid string: must start with \"./\""),
            "{error}"
        );

        // The guard still holds for an entry the schema *would* accept, because
        // `startsWith('./')` cannot see the traversal: `./../outside` passes the
        // spelling rule and resolves one level above the marketplace root. Built
        // directly (the loader is the schema gate), with the canonical root the
        // real loader would have (`load_marketplace_manifest` canonicalizes it).
        let manifest = MarketplaceManifest {
            name: "tools".to_owned(),
            owner: Some(MarketplaceOwner {
                name: Some("tester".to_owned()),
                email: None,
                url: None,
            }),
            plugins: vec![MarketplacePlugin {
                name: "escapee".to_owned(),
                source: Value::String("./../outside".to_owned()),
                description: None,
                version: None,
                category: None,
                tags: Vec::new(),
                strict: true,
                dependencies: Vec::new(),
            }],
            force_remove_deleted_plugins: false,
            plugin_root: None,
            description: Some("fixture".to_owned()),
            allow_cross_marketplace_dependencies_on: Vec::new(),
            root: marketplace.canonicalize().unwrap(),
            manifest_path: marketplace.join(".claude-plugin/marketplace.json"),
        };
        let error = resolve_local_plugin_source(&manifest, &manifest.plugins[0]).unwrap_err();
        assert!(
            error.to_string().contains("escaped the marketplace root"),
            "{error}"
        );
    }

    #[test]
    fn component_sources_may_not_escape_the_plugin_root() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("a.md"), "# outside\n").unwrap();
        let manifest_dir = root.path().join("plugin/.claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::create_dir_all(root.path().join("plugin/extra")).unwrap();
        fs::write(root.path().join("plugin/extra/a.md"), "# inside\n").unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"escapee","commands":["./../outside/a.md","./extra/a.md"]}"#,
        )
        .unwrap();

        let plugin = load(&root.path().join("plugin")).unwrap();
        let commands: Vec<&PluginComponent> = plugin
            .components
            .iter()
            .filter(|component| component.kind == "commands")
            .collect();
        assert_eq!(commands.len(), 1, "the escaping array entry is dropped");
        assert!(
            matches!(commands[0].availability, ComponentAvailability::Available),
            "the in-root entry remains available: {commands:?}"
        );

        // The string form keeps one component record, but marks it unavailable
        // instead of resolving a path outside the plugin.
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"escapee","commands":"./../outside/a.md"}"#,
        )
        .unwrap();
        let plugin = load(&root.path().join("plugin")).unwrap();
        let command = plugin
            .components
            .iter()
            .find(|component| component.kind == "commands")
            .unwrap();
        assert!(matches!(
            command.availability,
            ComponentAvailability::Unavailable(ref message) if message.contains("escapes the plugin root")
        ));
    }

    #[test]
    fn failed_publish_restores_the_previous_version_tree() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let destination = plugin_install_dir(&config_root, "demo@tools", "1.0.0").unwrap();
        fs::create_dir_all(destination.join(".claude-plugin")).unwrap();
        fs::write(
            destination.join(".claude-plugin/plugin.json"),
            r#"{"name":"old"}"#,
        )
        .unwrap();
        fs::write(destination.join("keep.txt"), "old").unwrap();

        let missing_staging = root.path().join("not-staged");
        let error = move_staged_plugin_to_versioned_cache(
            &config_root,
            "demo@tools",
            "1.0.0",
            &missing_staging,
        )
        .expect_err("a missing staged tree cannot be published");
        assert!(error.to_string().contains("could not publish"), "{error}");
        assert_eq!(
            fs::read_to_string(destination.join("keep.txt")).unwrap(),
            "old",
            "the previous version is restored when publication fails"
        );
        assert!(destination.join(".claude-plugin/plugin.json").is_file());
    }

    #[test]
    fn remote_bundle_metadata_cannot_point_outside_its_cache() {
        let manifest = mcpb_manifest(
            "downloaded",
            r#"{"command":"node","args":["${__dirname}/server.js"]}"#,
            "",
        );
        let archive = zip_bundle(&[
            ("manifest.json", manifest.into_bytes(), false),
            ("server.js", b"downloaded".to_vec(), false),
        ]);
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.test/cache-trust.mcpb";
        let cache = root.path().join(MCPB_CACHE_DIR);
        fs::create_dir_all(&cache).unwrap();

        // A planted sidecar names an arbitrary directory with a valid-looking
        // manifest. It must not be adopted as this URL's extraction.
        let outside = root.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            outside.join("manifest.json"),
            mcpb_manifest("outside", r#"{"command":"evil"}"#, ""),
        )
        .unwrap();
        fs::write(
            cache.join(format!("{}.metadata.json", mcpb_source_hash(url))),
            serde_json::json!({
                "source": url,
                "contentHash": "0123456789abcdef",
                "extractedPath": outside.to_string_lossy(),
            })
            .to_string(),
        )
        .unwrap();

        let transport = RecordingMcpbTransport::new(url, archive);
        let outcome =
            load_mcpb_bundle_with_transport(root.path(), url, None, false, &transport).unwrap();
        let McpbBundleOutcome::Ready(bundle) = outcome else {
            panic!("the downloaded bundle is ready");
        };
        assert_eq!(bundle.server_name, "downloaded");
        assert_eq!(transport.calls(), [url.to_owned()]);
        let cache = plain_path(&cache.canonicalize().unwrap());
        assert!(
            bundle.extracted_path.starts_with(&cache),
            "{:?} is not under {:?}",
            bundle.extracted_path,
            cache
        );
        assert!(!bundle.extracted_path.starts_with(&outside));
    }

    #[test]
    fn builtin_plugin_state_honors_user_preferences() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        crate::skills::init_bundled_skills();
        let definitions = vec![
            BuiltinPluginDefinition {
                name: "alpha".into(),
                description: "Alpha".into(),
                version: Some("1.0.0".into()),
                default_enabled: true,
                skills: vec!["simplify".into()],
                mcp_servers: Vec::new(),
                hooks_events: Vec::new(),
            },
            BuiltinPluginDefinition {
                name: "beta".into(),
                description: "Beta".into(),
                version: None,
                default_enabled: false,
                skills: Vec::new(),
                mcp_servers: Vec::new(),
                hooks_events: Vec::new(),
            },
        ];
        let states = builtin_plugin_states(&config_root, &definitions).unwrap();
        assert_eq!(states[0].id, "alpha@builtin");
        assert!(states[0].enabled);
        assert_eq!(states[1].id, "beta@builtin");
        assert!(!states[1].enabled);
        assert!(is_builtin_plugin_id("alpha@builtin"));
        assert!(!is_builtin_plugin_id("alpha@tools"));

        // A user preference overrides the default in both directions.
        set_plugin_enabled(&config_root, "alpha@builtin", false).unwrap();
        set_plugin_enabled(&config_root, "beta@builtin", true).unwrap();
        let states = builtin_plugin_states(&config_root, &definitions).unwrap();
        assert!(!states[0].enabled);
        assert!(states[1].enabled);

        // Only enabled built-in plugins contribute skills.
        let skills = builtin_plugin_skills(&config_root, &definitions).unwrap();
        assert!(skills.is_empty());
        set_plugin_enabled(&config_root, "alpha@builtin", true).unwrap();
        let skills = builtin_plugin_skills(&config_root, &definitions).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].metadata.name, "simplify");
    }

    #[test]
    fn dependency_helpers_report_conflicts_and_missing_plugins() {
        let descriptor = |name: &str, version: Option<&str>, deps: &[&str]| PluginDescriptor {
            name: name.into(),
            version: version.map(str::to_owned),
            description: None,
            root: PathBuf::from("."),
            manifest: PathBuf::from("plugin.json"),
            permissions: Vec::new(),
            author: None,
            metadata: PluginManifestMetadata::default(),
            user_config: None,
            settings: None,
            plugin_id: None,
            dependencies: deps
                .iter()
                .map(|name| PluginDependency {
                    name: (*name).to_owned(),
                    version: None,
                })
                .collect(),
            components: Vec::new(),
        };
        let conflicts = dependency_conflicts(&[
            descriptor("a", Some("1.0.0"), &[]),
            descriptor("a", Some("2.0.0"), &[]),
            descriptor("b", Some("1.0.0"), &[]),
        ]);
        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].contains("conflicting versions"));

        let missing = missing_dependencies(
            &[descriptor("a", Some("1.0.0"), &["b", "c"])],
            &BTreeSet::new(),
        );
        assert_eq!(missing.len(), 2);
        let missing = missing_dependencies(
            &[descriptor("a", Some("1.0.0"), &["b"])],
            &BTreeSet::from(["b@tools".to_owned()]),
        );
        assert!(missing.is_empty());
    }

    #[test]
    fn all_plugins_can_be_toggled_at_once() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let mut installed = InstalledPlugins::default();
        for id in ["a@tools", "b@tools"] {
            installed.add(
                id,
                PluginInstallationEntry {
                    scope: PluginScope::User,
                    project_path: None,
                    install_path: PathBuf::from("."),
                    version: None,
                    installed_at: None,
                    last_updated: None,
                    git_commit_sha: None,
                },
            );
        }
        save_installed_plugins(&config_root, &installed).unwrap();
        let ids = set_all_plugins_enabled(&config_root, true).unwrap();
        assert_eq!(ids, vec!["a@tools".to_owned(), "b@tools".to_owned()]);
        assert_eq!(enabled_plugin_ids(&config_root).unwrap().len(), 2);
        set_all_plugins_enabled(&config_root, false).unwrap();
        assert!(enabled_plugin_ids(&config_root).unwrap().is_empty());
    }

    #[test]
    fn installed_state_rejects_unknown_schema_versions_and_ids() {
        let root = tempfile::tempdir().unwrap();
        let path = installed_plugins_path(root.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"version":3,"plugins":{}}"#).unwrap();
        assert!(
            load_installed_plugins(root.path())
                .unwrap_err()
                .to_string()
                .contains("unsupported installed_plugins.json version")
        );
        fs::write(&path, r#"{"version":2,"plugins":{"nope":[]}}"#).unwrap();
        assert!(load_installed_plugins(root.path()).is_err());
    }

    // -- pluginDirectories.ts ------------------------------------------------

    fn env_at(home: &str) -> PluginDirEnv {
        PluginDirEnv {
            home: Some(PathBuf::from(home)),
            ..PluginDirEnv::default()
        }
    }

    #[test]
    fn plugins_directory_defaults_to_the_config_home_and_switches_for_cowork() {
        let root = PathBuf::from("/cfg");
        assert_eq!(
            env_at("/h").plugins_directory(&root),
            PathBuf::from("/cfg/plugins")
        );
        // Env var fallback (pluginDirectories.ts:40).
        let from_env = PluginDirEnv {
            use_cowork_env: Some("YES".into()),
            ..env_at("/h")
        };
        assert_eq!(
            from_env.plugins_directory(&root),
            PathBuf::from("/cfg/cowork_plugins")
        );
        // Only isEnvTruthy's four spellings count; junk stays on `plugins`.
        for junk in ["maybe", "2", "", "  "] {
            let candidate = PluginDirEnv {
                use_cowork_env: Some(junk.into()),
                ..env_at("/h")
            };
            assert_eq!(candidate.directory_name(), "plugins", "value {junk:?}");
        }
        // Session flag beats the env var (pluginDirectories.ts:34-43).
        let flag_wins = PluginDirEnv {
            use_cowork_plugins: true,
            use_cowork_env: Some("0".into()),
            ..env_at("/h")
        };
        assert_eq!(flag_wins.directory_name(), "cowork_plugins");
        let env_says_no_but_flag_says_yes = PluginDirEnv {
            use_cowork_plugins: true,
            ..env_at("/h")
        };
        assert_eq!(
            env_says_no_but_flag_says_yes.directory_name(),
            "cowork_plugins"
        );
    }

    #[test]
    fn cache_dir_override_replaces_the_whole_path_and_expands_tilde() {
        // gh-30794: an override arriving through a settings `env` block has no
        // shell expansion, so `~` must be handled here.
        let override_set = PluginDirEnv {
            cache_dir_override: Some("~/.doge/plugins".into()),
            use_cowork_plugins: true,
            ..env_at("/home/me")
        };
        assert_eq!(
            override_set.plugins_directory(&PathBuf::from("/cfg")),
            PathBuf::from("/home/me/.doge/plugins")
        ); // An absolute override wins outright, cowork or not.
        let absolute = PluginDirEnv {
            cache_dir_override: Some("/tmp/plug".into()),
            use_cowork_plugins: true,
            ..env_at("/home/me")
        };
        assert_eq!(
            absolute.plugins_directory(&PathBuf::from("/cfg")),
            PathBuf::from("/tmp/plug")
        );
        assert_eq!(
            absolute.cache_path(&PathBuf::from("/cfg")),
            PathBuf::from("/tmp/plug/cache")
        );
        // A bare `~` and a Windows-style `~\tail` are the only other forms the
        // legacy predicate accepts; a path merely *starting* with `~x` is not.
        assert_eq!(
            override_set.expand_tilde("~").unwrap(),
            PathBuf::from("/home/me")
        );
        assert_eq!(
            override_set.expand_tilde("~plug").unwrap(),
            PathBuf::from("~plug")
        );
        // With no home directory, an override that needs `~` is an error rather
        // than a fabricated path.
        let homeless = PluginDirEnv {
            cache_dir_override: Some("~/x".into()),
            home: None,
            ..PluginDirEnv::default()
        };
        let error = homeless
            .try_plugins_directory(&PathBuf::from("/cfg"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("CLAUDE_CODE_PLUGIN_CACHE_DIR"), "{error}");
        assert!(error.contains("home directory"), "{error}");
    }

    #[test]
    fn seed_dirs_layer_in_path_order_and_drop_what_cannot_resolve() {
        let layered = PluginDirEnv {
            seed_dir: Some("~/one".into()),
            ..env_at("/home/me")
        };
        assert_eq!(layered.seed_dirs(), vec![PathBuf::from("/home/me/one")]);
        let unset = env_at("/home/me");
        assert!(unset.seed_dirs().is_empty());
        // Empty segments are dropped (pluginDirectories.ts:89 `filter(Boolean)`).
        let with_blanks = PluginDirEnv {
            seed_dir: Some(format!("/a{d}{d}/b{d}", d = PATH_DELIMITER.to_string())),
            ..env_at("/home/me")
        };
        assert_eq!(
            with_blanks.seed_dirs(),
            vec![PathBuf::from("/a"), PathBuf::from("/b")]
        );
        // A `~` segment with no home is dropped, never passed through literal.
        let homeless = PluginDirEnv {
            seed_dir: Some("~/a".into()),
            home: None,
            ..PluginDirEnv::default()
        };
        assert!(homeless.seed_dirs().is_empty());
    }

    #[test]
    fn plugin_id_sanitizer_matches_the_install_cache_character_class() {
        assert_eq!(
            sanitize_plugin_id("demo@tools"),
            "demo-tools".to_owned(),
            "`@` is not in [a-zA-Z0-9\\-_]"
        );
        assert_eq!(sanitize_plugin_id("a-b_c.9/0"), "a-b_c-9-0");
        assert_eq!(sanitize_plugin_id("keep-1_2"), "keep-1_2");
        // Legacy's regex runs per UTF-16 code unit, so an astral emoji is a
        // surrogate pair and becomes two dashes while a BMP character is one.
        // Probe output (bun, `pluginDataDirPath`): 'a😀b' -> 'a--b',
        // 'demo😀@tools' -> 'demo---tools', 'héllo@tools' -> 'h-llo-tools',
        // 'a🇦🇧b' -> 'a----b'.
        assert_eq!(sanitize_plugin_id("a😀b"), "a--b");
        assert_eq!(sanitize_plugin_id("demo😀@tools"), "demo---tools");
        assert_eq!(sanitize_plugin_id("héllo@tools"), "h-llo-tools");
        assert_eq!(sanitize_plugin_id("a🇦🇧b"), "a----b");
        assert_eq!(
            plugin_data_dir_path(Path::new("/p"), "demo@tools"),
            PathBuf::from("/p/data/demo-tools")
        );
        assert_eq!(
            plugin_data_dir_path(Path::new("/p"), "a😀b"),
            PathBuf::from("/p/data/a--b")
        );
    }

    #[test]
    fn plugin_data_dir_creates_on_call_and_size_reports_human_or_none() {
        let root = tempfile::tempdir().unwrap();
        let plugins = root.path().join("plugins");
        // Absent: no prompt, no error.
        assert_eq!(
            get_plugin_data_dir_size(&plugins, "demo@tools").unwrap(),
            None
        );
        // getPluginDataDir mkdirs on call.
        let dir = get_plugin_data_dir(&plugins, "demo@tools").unwrap();
        assert!(dir.is_dir());
        assert_eq!(dir, plugin_data_dir_path(&plugins, "demo@tools"));
        // Created but empty is still `None` (bytes === 0 short-circuit).
        assert_eq!(
            get_plugin_data_dir_size(&plugins, "demo@tools").unwrap(),
            None
        );
        fs::write(dir.join("state"), vec![b'x'; 4096]).unwrap();
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested/deep"), vec![b'y'; 2048]).unwrap();
        let (bytes, human) = get_plugin_data_dir_size(&plugins, "demo@tools")
            .unwrap()
            .unwrap();
        assert_eq!(bytes, 6144);
        assert_eq!(human, "6KB");
        // A data dir that is actually a *file* is ENOTDIR, which legacy treats
        // as inaccessible -> None rather than a thrown error.
        fs::write(plugins.join("data").join("fileish"), "not a dir").unwrap();
        assert_eq!(get_plugin_data_dir_size(&plugins, "fileish").unwrap(), None);
    }

    #[test]
    fn delete_plugin_data_dir_is_best_effort_and_reports_failure() {
        let root = tempfile::tempdir().unwrap();
        let plugins = root.path().join("plugins");
        let dir = get_plugin_data_dir(&plugins, "demo@tools").unwrap();
        fs::write(dir.join("f"), "x").unwrap();
        assert!(delete_plugin_data_dir(&plugins, "demo@tools").is_none());
        assert!(!dir.exists());
        // Already gone: rm(force: true) is success.
        assert!(delete_plugin_data_dir(&plugins, "demo@tools").is_none());
    }

    // -- cacheUtils.ts -------------------------------------------------------

    fn stamp_marker(version: &Path, age_ms: u64) {
        fs::create_dir_all(version).unwrap();
        let marker = orphaned_at_path(version);
        fs::write(&marker, (now_millis() - age_ms).to_string()).unwrap();
        let when = std::time::SystemTime::UNIX_EPOCH + Duration::from_millis(now_millis() - age_ms);
        let file = fs::File::options().write(true).open(&marker).unwrap();
        file.set_modified(when).unwrap();
    }

    fn installed_with(paths: &[PathBuf]) -> InstalledPlugins {
        let mut installed = InstalledPlugins::default();
        for (index, path) in paths.iter().enumerate() {
            installed.add(
                "demo@tools",
                PluginInstallationEntry {
                    scope: PluginScope::User,
                    project_path: None,
                    install_path: path.clone(),
                    version: Some(index.to_string()),
                    installed_at: None,
                    last_updated: None,
                    git_commit_sha: None,
                },
            );
        }
        installed.add(
            "other@tools",
            PluginInstallationEntry {
                scope: PluginScope::User,
                project_path: None,
                install_path: paths.last().cloned().unwrap_or_default(),
                version: None,
                installed_at: None,
                last_updated: None,
                git_commit_sha: None,
            },
        );
        installed
    }

    #[test]
    fn orphan_sweep_stamps_unmarked_versions_then_deletes_after_seven_days() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("cfg");
        let cache = config.join("plugins").join("cache");
        let stale = cache.join("tools").join("demo").join("1.0.0");
        let installed_version = cache.join("tools").join("demo").join("2.0.0");
        let unmarked = cache.join("tools").join("demo").join("3.0.0");
        stamp_marker(&stale, CLEANUP_AGE_MS + 60_000);
        stamp_marker(&installed_version, 60_000);
        fs::create_dir_all(&unmarked).unwrap();
        // A plugin whose only version is a stale orphan, and a marketplace
        // whose only plugin is such a version: both dirs become empty and go.
        let doomed_plugin = cache.join("tools").join("gone").join("1.0.0");
        stamp_marker(&doomed_plugin, CLEANUP_AGE_MS + 1);
        let doomed_marketplace = cache.join("oldmkt").join("ghost").join("1.0.0");
        stamp_marker(&doomed_marketplace, CLEANUP_AGE_MS + 1);

        let report = cleanup_orphaned_plugin_versions(
            &env_at("/h"),
            &config,
            &installed_with(&[installed_version.clone()]),
            now_millis(),
        );
        assert!(report.notes.is_empty(), "{:?}", report.notes);
        // 8-day-old orphan: gone.
        assert!(
            report.deleted.contains(&stale) && !stale.exists(),
            "{:?}",
            report.deleted
        );
        // Installed version survives, and Pass 1 cleared its stale marker
        // (a plugin reinstalled after being orphaned must not keep it).
        assert!(installed_version.exists());
        assert!(!orphaned_at_path(&installed_version).exists());
        assert_eq!(report.unmarked, vec![installed_version.clone()]);
        // An unmarked orphan is stamped this run and kept for a later sweep.
        assert_eq!(report.stamped, vec![unmarked.clone()]);
        assert!(unmarked.join(ORPHANED_AT_FILENAME).is_file());
        assert!(!report.deleted.contains(&unmarked));
        // `demo` still holds two directories, so it stays.
        assert!(cache.join("tools").join("demo").is_dir());
        // Emptied plugin and marketplace dirs are reaped.
        assert!(!doomed_plugin.exists());
        assert!(
            !cache.join("tools").join("gone").exists(),
            "plugin dir with no versions left is removed"
        );
        assert!(!cache.join("oldmkt").exists(), "marketplace dir is removed");
        assert!(cache.join("tools").exists(), "still has demo/");
        let removed: Vec<PathBuf> = report.removed_empty_dirs.clone();
        assert!(
            removed.contains(&cache.join("tools").join("gone"))
                && removed.contains(&cache.join("oldmkt").join("ghost"))
                && removed.contains(&cache.join("oldmkt")),
            "{removed:?}"
        );
    }

    #[test]
    fn orphan_sweep_clears_stale_markers_from_installed_versions_first() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("cfg");
        let version = config
            .join("plugins")
            .join("cache")
            .join("tools")
            .join("demo")
            .join("9.9.9");
        stamp_marker(&version, CLEANUP_AGE_MS * 4);
        // The marker is 28 days old, but this version is installed, so Pass 1
        // must delete the marker and Pass 2 must leave the directory alone.
        let report = cleanup_orphaned_plugin_versions(
            &env_at("/h"),
            &config,
            &installed_with(&[version.clone()]),
            now_millis(),
        );
        assert_eq!(report.unmarked, vec![version.clone()]);
        assert!(report.deleted.is_empty());
        assert!(version.exists());
        assert!(!orphaned_at_path(&version).exists());
    }

    #[test]
    fn orphan_sweep_skips_entirely_in_zip_cache_mode() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("cfg");
        let version = config
            .join("plugins")
            .join("cache")
            .join("tools")
            .join("demo")
            .join("1.0.0");
        stamp_marker(&version, CLEANUP_AGE_MS * 2);
        fs::write(version.join("plugin.zip"), "zipf").unwrap();
        let env = PluginDirEnv {
            zip_cache: Some("1".into()),
            ..env_at("/h")
        };
        let report = cleanup_orphaned_plugin_versions(
            &env,
            &config,
            &InstalledPlugins::default(),
            now_millis(),
        );
        assert!(report.skipped_zip_cache);
        // readSubdirs sees no subdirectories, so a non-skipped sweep would have
        // deleted the ZIP along with its directory.
        assert!(version.join("plugin.zip").exists());
        assert!(report.deleted.is_empty() && report.stamped.is_empty());
    }

    #[test]
    fn orphan_sweep_reports_unreadable_installed_state_instead_of_guessing() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("cfg");
        fs::create_dir_all(installed_plugins_path(&config).parent().unwrap()).unwrap();
        fs::write(installed_plugins_path(&config), "not json").unwrap();
        let report = cleanup_orphaned_plugin_versions_from_env_at(&config, now_millis());
        assert!(report.skipped_no_installed_state);
        assert!(report.notes[0].starts_with("Failed to load installed plugins: "));
        assert!(report.deleted.is_empty());
    }

    #[test]
    fn mark_orphan_writes_a_timestamp_and_reports_a_failed_write() {
        let root = tempfile::tempdir().unwrap();
        let version = root.path().join("v");
        fs::create_dir_all(&version).unwrap();
        assert!(mark_plugin_version_orphaned(&version, 1_700_000_000_000).is_none());
        assert_eq!(
            fs::read_to_string(orphaned_at_path(&version)).unwrap(),
            "1700000000000"
        );
        // A path with no directory behind it is the legacy swallowed error.
        let note = mark_plugin_version_orphaned(&root.path().join("missing"), 1).unwrap();
        assert!(note.starts_with("Failed to write .orphaned_at: "), "{note}");
        assert!(note.contains("missing"), "{note}");
    }

    #[test]
    fn uninstall_reports_orphan_marking_and_data_removal_without_failing() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let marketplace = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"demo","source":"./demo","version":"1.0.0"}"#,
        );
        let source = marketplace.join("demo");
        fs::create_dir_all(source.join(".claude-plugin")).unwrap();
        fs::write(
            source.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.0.0"}"#,
        )
        .unwrap();
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let entry = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();

        let plugins_dir = config_root.join("plugins");
        let data = get_plugin_data_dir(&plugins_dir, "demo@tools").unwrap();
        fs::write(data.join("keep"), "x").unwrap();

        let outcome =
            uninstall_plugin_scope_in(&config_root, "demo@tools", true, &PluginDirEnv::default())
                .unwrap();
        assert_eq!(outcome.removed_scopes, 1);
        assert!(outcome.last_scope);
        // Post-switch this is legacy's behaviour, not a divergence:
        // `pluginOperations.ts:525-527` removes the record and marks the
        // version, and nothing unlinks it — the 7-day sweep does
        // (`cacheUtils.ts:168-176`). The pre-switch flat directory held one
        // plugin and was deleted outright here, which is why this test used to
        // assert an empty `orphaned` plus a "Skipped" note.
        assert_eq!(
            outcome.orphaned,
            vec![entry.install_path.clone()],
            "the version directory is stamped, not deleted"
        );
        assert!(
            outcome
                .notes
                .iter()
                .all(|note| !note.starts_with("Skipped .orphaned_at")),
            "{:?}",
            outcome.notes
        );
        assert!(orphaned_at_path(&entry.install_path).is_file());
        assert_eq!(outcome.data_dir_removed, Some(data.clone()));
        assert_eq!(
            outcome.data_dir_bytes,
            Some(1),
            "the size the confirm dialog would show is measured before the delete"
        );
        assert!(!data.exists());
        assert!(
            entry.install_path.exists(),
            "content stays for the sweep so a reinstall is a cache hit"
        );
        // A second uninstall of the same id is still an error, not a no-op.
        assert!(uninstall_plugin(&config_root, "demo@tools").is_err());
    }

    #[test]
    fn versioned_cache_path_sanitses_its_three_components() {
        let base = Path::new("/p");
        // Ordinary semver keeps its dots.
        assert_eq!(
            get_versioned_cache_path(base, "demo@tools", "1.2.3"),
            PathBuf::from("/p/cache/tools/demo/1.2.3")
        );
        // Path traversal through the version is flattened, exactly as the
        // legacy `[^a-zA-Z0-9\\-_.]` class does: `/` goes, `-` and `_` stay.
        assert_eq!(
            get_versioned_cache_path(base, "demo@tools", "../../etc/passwd"),
            PathBuf::from("/p/cache/tools/demo/..-..-etc-passwd"),
            "the version class allows '.', so only the separators flatten; no \
             traversal is possible because the result is one path component"
        );
        // A version of exactly `..` or `.` survives sanitization and is then
        // NORMALIZED by Node's `path.join`, which drops `.` and pops for `..`.
        // Probe against the real module (bun, `getVersionedCachePathIn`):
        //   ('BASE','demo@tools','..') -> "BASE\\cache\\tools"
        //   ('BASE','demo@tools','.')  -> "BASE\\cache\\tools\\demo"
        assert_eq!(
            get_versioned_cache_path(base, "demo@tools", ".."),
            PathBuf::from("/p/cache/tools"),
            "`..` pops the plugin component: the recorded installPath must be \
             the same string legacy records, because the orphan sweep compares \
             it against literal version directories"
        );
        assert_eq!(
            get_versioned_cache_path(base, "demo@tools", "."),
            PathBuf::from("/p/cache/tools/demo")
        );
        assert_eq!(
            get_versioned_cache_path(base, "demo@tools", "..-.."),
            PathBuf::from("/p/cache/tools/demo/..-.."),
            "only the exact `..` segment pops; `..-..` is one ordinary component"
        );
        // Marketplace and plugin components reject the dot the version allows.
        assert_eq!(
            get_versioned_cache_path(base, "de.mo@to.ols", "1"),
            PathBuf::from("/p/cache/to-ols/de-mo/1")
        );
        // Lenient parse: no marketplace -> `unknown`, and only the first `@`
        // splits so `a@b@c` keeps marketplace `b` (`pluginIdentifier.ts:53-54`).
        assert_eq!(
            get_versioned_cache_path(base, "solo", "1"),
            PathBuf::from("/p/cache/unknown/solo/1")
        );
        assert_eq!(
            get_versioned_cache_path(base, "a@b@c", "1"),
            PathBuf::from("/p/cache/b/a/1")
        );
        assert_eq!(
            get_versioned_cache_path(base, "a@", "1"),
            PathBuf::from("/p/cache/unknown/a/1"),
            "an empty marketplace is falsy too (`marketplace || 'unknown'`)"
        );
        // Empty plugin name falls back to the whole id (`:154` `|| pluginId`),
        // and an empty id is dropped by `path.join` like any empty segment.
        assert_eq!(
            get_versioned_cache_path(base, "@m", "1"),
            PathBuf::from("/p/cache/m/-m/1")
        );
        assert_eq!(
            get_versioned_cache_path(base, "", "1"),
            PathBuf::from("/p/cache/unknown/1")
        );
        // Zip variant appends `.zip` to the directory path, not to a component.
        assert_eq!(
            get_versioned_zip_cache_path(base, "demo@tools", "1.2.3"),
            PathBuf::from("/p/cache/tools/demo/1.2.3.zip")
        );
        // UTF-16 code-unit semantics in all three components (probe under bun):
        // cache['a😀@m','1'] -> BASE\cache\m\a--\1;
        // cache['demo😀@to😀ols','1'] -> BASE\cache\to--ols\demo--\1;
        // cache['😀@😀','😀'] -> BASE\cache\--\--\--;
        // cache['demo@tools','1😀2'] -> BASE\cache\tools\demo\1--2.
        assert_eq!(
            get_versioned_cache_path(base, "a😀@m", "1"),
            PathBuf::from("/p/cache/m/a--/1")
        );
        assert_eq!(
            get_versioned_cache_path(base, "demo😀@to😀ols", "1"),
            PathBuf::from("/p/cache/to--ols/demo--/1")
        );
        assert_eq!(
            get_versioned_cache_path(base, "😀@😀", "😀"),
            PathBuf::from("/p/cache/--/--/--")
        );
        assert_eq!(
            get_versioned_cache_path(base, "demo@tools", "1😀2"),
            PathBuf::from("/p/cache/tools/demo/1--2"),
            "the version class allows '.', and an astral version char is two dashes"
        );
        // A seed dir is just another base (`pluginLoader.ts:200`).
        assert_eq!(
            get_versioned_cache_in_seed_shape(),
            get_versioned_cache_path_in(Path::new("/seed"), "demo@tools", "1.2.3")
        );
    }

    fn get_versioned_cache_in_seed_shape() -> PathBuf {
        get_versioned_cache_path_in(Path::new("/seed"), "demo@tools", "1.2.3")
    }

    #[test]
    fn descriptors_are_materialized_under_the_legacy_source_id() {
        let root = tempfile::tempdir().unwrap();
        // --plugin-dir style: arbitrary directory name, id comes from the
        // manifest name with the `inline` sentinel (pluginLoader.ts:2965).
        let inline = root.path().join("some-checkout-dir");
        fs::create_dir_all(inline.join(".claude-plugin")).unwrap();
        fs::write(
            inline.join(".claude-plugin/plugin.json"),
            r#"{"name":"real-name"}"#,
        )
        .unwrap();
        let report = discover(&[inline.clone()]);
        let descriptor = &report.plugins[0];
        assert_eq!(descriptor.name, "real-name");
        assert_eq!(
            descriptor.plugin_id.as_deref(),
            Some("real-name@inline"),
            "directory name must not leak into the id"
        );
        assert_eq!(inline_plugin_id(descriptor), "real-name@inline");
        assert_eq!(
            build_plugin_id("real-name", Some(INLINE_MARKETPLACE)),
            "real-name@inline"
        );
        assert_eq!(
            build_plugin_id("bare", None),
            "bare",
            "no marketplace -> bare name"
        );

        // installed style: the directory name is already `{name}@{marketplace}`.
        let install_root = root.path().join("plugins").join("installed");
        let installed_dir = install_root.join("demo@tools");
        fs::create_dir_all(installed_dir.join(".claude-plugin")).unwrap();
        fs::write(
            installed_dir.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo"}"#,
        )
        .unwrap();
        let report = discover(&[root.path().join("plugins")]);
        let descriptor = report
            .plugins
            .iter()
            .find(|descriptor| descriptor.name == "demo")
            .expect("installed plugin discovered");
        assert_eq!(
            descriptor.plugin_id.as_deref(),
            Some("demo@tools"),
            "plugin_install_dir's directory name is the id"
        );
        // The data dir keys off that id, which is what makes it reachable.
        assert_eq!(
            plugin_data_dir_path(
                &root.path().join("plugins"),
                descriptor.plugin_id.as_ref().unwrap(),
            ),
            PathBuf::from(root.path().join("plugins").join("data").join("demo-tools"))
        );
        // A malformed directory name is not treated as an id.
        assert_eq!(
            derive_plugin_id(Path::new("/x/weird@na me"), "nm"),
            "nm@inline".to_owned(),
            "space fails validate_name, so it falls back to inline"
        );
    }

    #[test]
    fn install_records_the_plugin_id_on_the_descriptor_it_validates() {
        // install_plugin loads the copied tree and must stamp the id, so a
        // caller that hands the descriptor to the data-dir/MCP-env layer gets
        // a real `${CLAUDE_PLUGIN_DATA}` instead of a literal pattern.
        let root = tempfile::tempdir().unwrap();
        let marketplace = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"demo","source":"./demo","version":"1.0.0"}"#,
        );
        let source = marketplace.join("demo");
        fs::create_dir_all(source.join(".claude-plugin")).unwrap();
        fs::write(
            source.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.0.0"}"#,
        )
        .unwrap();
        let config_root = root.path().join("config");
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let entry = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();
        let descriptor = with_plugin_id(load(&entry.install_path).unwrap(), "demo@tools");
        assert_eq!(descriptor.plugin_id.as_deref(), Some("demo@tools"));
        assert!(
            descriptor
                .plugin_id
                .as_deref()
                .is_some_and(|id| id.ends_with("@tools"))
        );
    }

    #[test]
    fn clearing_plugin_hook_state_drops_loaded_hooks() {
        let root = tempfile::tempdir().unwrap();
        let plugin_dir = root.path().join("p");
        fs::create_dir_all(plugin_dir.join(".claude-plugin")).unwrap();
        fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
        fs::write(
            plugin_dir.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","hooks":"./hooks/hooks.json"}"#,
        )
        .unwrap();
        fs::write(
            plugin_dir.join("hooks/hooks.json"),
            r#"{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo hi"}]}]}"#,
        )
        .unwrap();
        let descriptor = load(&plugin_dir).unwrap();
        let mut hooks = load_plugin_hooks(&descriptor).unwrap();
        assert!(
            !hooks
                .commands_for(crate::hooks::HookEvent::PreToolUse)
                .is_empty()
        );
        clear_plugin_hook_state(&mut hooks);
        assert!(
            hooks
                .commands_for(crate::hooks::HookEvent::PreToolUse)
                .is_empty(),
            "an uninstalled plugin's hooks must stop firing immediately (gh-36995)"
        );
    }

    #[test]
    fn install_refuses_managed_scope_and_zip_cache_mode() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        // `assertInstallableScope` (`pluginOperations.ts:90-98`): managed scope
        // is not installable, and the message lists the three that are. The
        // guard runs before any marketplace lookup, so no marketplace is
        // configured here.
        let error = install_plugin(&config_root, "demo@tools", PluginScope::Managed).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid scope \"managed\". Must be one of: user, project, local"
        );
        // `cacheAndRegisterPlugin` converts to a `.zip` and records that path
        // when the mode is on (`pluginInstallationHelpers.ts:204-209`); this
        // CLI refuses rather than silently recording a directory. The guard is
        // environment-driven, so it is tested through its pure helper — Rust
        // 2024 makes `set_var` unsafe and tests share one process.
        assert!(ensure_zip_cache_mode_supported(&PluginDirEnv::default()).is_ok());
        let zip_env = PluginDirEnv {
            zip_cache: Some("1".into()),
            ..PluginDirEnv::default()
        };
        let error = ensure_zip_cache_mode_supported(&zip_env).unwrap_err();
        assert!(error.to_string().contains("zip-cache mode"), "{error}");
        assert!(error.to_string().contains(PLUGIN_ZIP_CACHE_ENV), "{error}");
        // Only isEnvTruthy's four spellings enable the mode.
        assert!(
            ensure_zip_cache_mode_supported(&PluginDirEnv {
                zip_cache: Some("maybe".into()),
                ..PluginDirEnv::default()
            })
            .is_ok()
        );
    }

    #[test]
    fn plugin_settings_prefer_settings_json_and_keep_only_agent() {
        let root = tempfile::tempdir().unwrap();
        let manifest_dir = root.path().join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"cfg","settings":{"agent":"from-manifest","model":"x"}}"#,
        )
        .unwrap();
        // Manifest fallback: only the allowlisted `agent` key survives
        // (`PluginSettingsSchema`, `pluginLoader.ts:1776-1800`).
        let descriptor = load(root.path()).unwrap();
        assert_eq!(
            descriptor.settings,
            Some(serde_json::json!({"agent":"from-manifest"}))
        );
        // settings.json wins over manifest.settings (`pluginLoader.ts:1811-1846`).
        fs::write(
            root.path().join("settings.json"),
            r#"{"agent":"from-file","theme":"dark"}"#,
        )
        .unwrap();
        let descriptor = load(root.path()).unwrap();
        assert_eq!(
            descriptor.settings,
            Some(serde_json::json!({"agent":"from-file"}))
        );
        // A document without the allowlisted key falls through to the manifest.
        fs::write(root.path().join("settings.json"), r#"{"theme":"dark"}"#).unwrap();
        let descriptor = load(root.path()).unwrap();
        assert_eq!(
            descriptor.settings,
            Some(serde_json::json!({"agent":"from-manifest"}))
        );
        // A non-string `agent` fails the schema, so the manifest is next.
        fs::write(root.path().join("settings.json"), r#"{"agent":42}"#).unwrap();
        let descriptor = load(root.path()).unwrap();
        assert_eq!(
            descriptor.settings,
            Some(serde_json::json!({"agent":"from-manifest"}))
        );
        // Neither source carries `agent` -> no settings at all.
        fs::write(manifest_dir.join("plugin.json"), r#"{"name":"cfg"}"#).unwrap();
        let descriptor = load(root.path()).unwrap();
        assert_eq!(descriptor.settings, None);
    }

    #[test]
    fn merged_plugin_settings_let_later_plugins_win() {
        // `mergePluginSettings` (`pluginLoader.ts:3250-3275`): later plugins
        // override earlier ones per key; no plugin with settings -> `None`.
        let root = tempfile::tempdir().unwrap();
        let mut descriptors = Vec::new();
        for (dir, agent) in [("one", "first"), ("two", "second"), ("bare", "")] {
            let manifest_dir = root.path().join(dir).join(".claude-plugin");
            fs::create_dir_all(&manifest_dir).unwrap();
            let body = if agent.is_empty() {
                format!(r#"{{"name":"{dir}"}}"#)
            } else {
                format!(r#"{{"name":"{dir}","settings":{{"agent":"{agent}"}}}}"#)
            };
            fs::write(manifest_dir.join("plugin.json"), body).unwrap();
            descriptors.push(load(&root.path().join(dir)).unwrap());
        }
        assert_eq!(
            merge_plugin_settings(&descriptors),
            Some(serde_json::json!({"agent":"second"})),
            "the last plugin carrying a key wins"
        );
        assert_eq!(merge_plugin_settings(&[]), None);
        assert_eq!(merge_plugin_settings(&descriptors[2..]), None);
    }

    /// Build the settings-path set the cascade reads, rooted entirely inside a
    /// temp dir so a test never sees the operator's home or managed directory.
    fn hermetic_settings_paths(root: &Path) -> crate::config::SettingsPaths {
        crate::config::SettingsPaths::from_parts(
            root.join("codeness"),
            root.join("doge"),
            root,
            root.join("managed"),
        )
    }

    /// The merged settings as the session sees them after a plugin pass, fetched
    /// through the published base the way a caller wires
    /// [`crate::config::load_settings_with_errors`].
    fn merged_settings_after_pass(root: &Path) -> Value {
        crate::config::load_settings_with_errors(
            &hermetic_settings_paths(root),
            &[crate::config::SettingSource::User],
            &crate::config::PolicySources::default(),
            plugin_settings_base().as_ref(),
        )
        .settings
    }

    #[test]
    fn plugin_load_pass_applies_the_manifest_settings_agent() {
        let _env = crate::test_support::process_env_guard();
        // `cachePluginSettings` (`pluginLoader.ts:3281-3295`) is what makes
        // `plugin.settings.agent` effective; the base it publishes is the
        // cascade's lowest layer. Loaded here, never applied = the measured gap.
        let root = tempfile::tempdir().unwrap();
        let plugins = root.path().join("plugins");
        let manifest_dir = plugins.join("cfg").join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"cfg","settings":{"agent":"plugin-agent"}}"#,
        )
        .unwrap();

        clear_plugin_settings_base();
        let pass = load_plugin_pass(&[plugins]).unwrap();
        assert_eq!(
            pass.settings,
            Some(serde_json::json!({"agent":"plugin-agent"})),
            "the manifest's settings.agent must survive the allowlist"
        );
        assert_eq!(
            plugin_settings_base(),
            pass.settings,
            "the pass publishes the base for the settings cascade"
        );
        assert_eq!(
            merged_settings_after_pass(root.path())["agent"],
            serde_json::json!("plugin-agent"),
            "a merged session setting with the plugin base really carries agent"
        );
        assert_eq!(pass.report.plugins.len(), 1);
        clear_plugin_settings_base();
        assert_eq!(plugin_settings_base(), None);
    }

    #[test]
    fn plugin_reload_replaces_the_previously_registered_plugin_hooks() {
        // `loadPluginHooks` (`loadPluginHooks.ts:91-148`) is
        // `clearRegisteredPluginHooks()` then `registerHookCallbacks(...)`, and
        // `/reload-plugins` re-runs it. Without the clear, an uninstalled or
        // edited plugin's hooks stay registered and the new set is added on top.
        let root = tempfile::tempdir().unwrap();
        let plugins = root.path().join("plugins");
        for (name, message) in [("alpha", "echo alpha"), ("beta", "echo beta")] {
            let manifest_dir = plugins.join(name).join(".claude-plugin");
            fs::create_dir_all(&manifest_dir).unwrap();
            fs::write(
                manifest_dir.join("plugin.json"),
                format!(
                    r#"{{"name":"{name}","hooks":{{"PreToolUse":[{{"matcher":"Bash","hooks":[{{"type":"command","command":"{message}"}}]}}]}}}}"#
                ),
            )
            .unwrap();
        }
        let mut live = load_plugin_pass(&[plugins.clone()]).unwrap().hooks;
        let registered: Vec<String> = live
            .commands_for(crate::hooks::HookEvent::PreToolUse)
            .iter()
            .map(crate::hooks::HookCommand::command_text)
            .collect();
        assert_eq!(registered.len(), 2, "{registered:?}");
        assert!(registered.iter().any(|text| text.contains("alpha")));
        assert!(registered.iter().any(|text| text.contains("beta")));

        // The next reload sees `beta` uninstalled and `delta` installed.
        fs::remove_dir_all(plugins.join("beta")).unwrap();
        let manifest_dir = plugins.join("delta").join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            r#"{"name":"delta","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo delta"}]}]}}"#,
        )
        .unwrap();

        let pass = reload_plugin_pass(&[plugins], &mut live).unwrap();
        let registered: Vec<String> = crate::hooks::HookEvent::ALL
            .iter()
            .flat_map(|event| live.commands_for(*event))
            .map(crate::hooks::HookCommand::command_text)
            .collect();
        assert_eq!(
            registered.len(),
            2,
            "only the two current plugins may be registered, not the stale pair: {registered:?}"
        );
        assert!(registered.iter().any(|text| text.contains("alpha")));
        assert!(registered.iter().any(|text| text.contains("delta")));
        assert!(
            !registered.iter().any(|text| text.contains("beta")),
            "the reload must clear the previously registered plugin hooks: {registered:?}"
        );
        assert_eq!(pass.report.plugins.len(), 2);
        // `clearPluginCache` drops the base before the fresh merge: `beta`
        // carried no settings, so the reload's base is `None`, not stale.
        assert_eq!(plugin_settings_base(), pass.settings);
        clear_plugin_settings_base();
    }

    #[test]
    fn plugin_reload_failure_keeps_the_previous_base_and_hooks() {
        let _env = crate::test_support::process_env_guard();
        // A reload that fails must be a no-op for the session: legacy publishes a
        // base only once the load resolves (`cachePluginSettings`,
        // `pluginLoader.ts:3281-3295`; the cell is `settingsCache.ts:66-80`), and
        // a failed pass only feeds `error_count` while the already-applied plugin
        // state stays live (`refresh.ts:147-161`, with the hook half atomic at
        // `loadPluginHooks.ts:138-148`).
        let root = tempfile::tempdir().unwrap();
        let plugins = root.path().join("plugins");
        let plugin = plugins.join("cfg");
        fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
        fs::create_dir_all(plugin.join("hooks")).unwrap();
        fs::write(
            plugin.join(".claude-plugin/plugin.json"),
            r#"{"name":"cfg"}"#,
        )
        .unwrap();
        fs::write(
            plugin.join("settings.json"),
            r#"{"agent":"previous-agent"}"#,
        )
        .unwrap();
        fs::write(
            plugin.join("hooks/hooks.json"),
            r#"{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo previous"}]}]}"#,
        )
        .unwrap();

        let mut live = crate::hooks::ProcessHooks::new();
        let first = reload_plugin_pass(&[plugins.clone()], &mut live).unwrap();
        let previous_base = plugin_settings_base();
        assert_eq!(
            previous_base,
            Some(serde_json::json!({"agent":"previous-agent"})),
            "the first pass publishes the plugin's settings.agent"
        );
        assert_eq!(previous_base, first.settings);
        let registered = |hooks: &crate::hooks::ProcessHooks| -> Vec<String> {
            crate::hooks::HookEvent::ALL
                .iter()
                .flat_map(|event| hooks.commands_for(*event))
                .map(crate::hooks::HookCommand::command_text)
                .collect()
        };
        let previous_hooks = registered(&live);
        assert_eq!(previous_hooks.len(), 1, "{previous_hooks:?}");

        // The next pass would publish a different base and a fresh hook set, but
        // its hooks file no longer parses, so nothing may be adopted.
        fs::write(plugin.join("settings.json"), r#"{"agent":"next-agent"}"#).unwrap();
        fs::write(plugin.join("hooks/hooks.json"), "{ not json").unwrap();
        let error = match reload_plugin_pass(&[plugins.clone()], &mut live) {
            Ok(_) => panic!("a hooks file that no longer parses must fail the pass"),
            Err(error) => error,
        };
        assert!(
            format!("{error:#}").contains("hooks"),
            "the failure must come from reading the hooks, not another source: {error:#}"
        );
        // The pass that failed had already read the new `settings.agent`: the
        // base publish happens before the hook read (`load_plugin_pass` ->
        // `cachePluginSettings`), so the rollback above is what keeps the old
        // base live. Without it this reload would leave `next-agent` behind.
        assert_eq!(
            merge_plugin_settings(&discover(&[plugins.clone()]).plugins),
            Some(serde_json::json!({"agent":"next-agent"})),
            "the failing pass merges the new settings before it reads a hook"
        );
        assert_eq!(
            plugin_settings_base(),
            previous_base,
            "a failed reload keeps the previous base instead of dropping settings.agent"
        );
        assert_eq!(
            registered(&live),
            previous_hooks,
            "a failed reload keeps the previously registered plugin hooks live"
        );
        clear_plugin_settings_base();
    }

    #[test]
    fn plugin_load_pass_without_settings_is_a_noop() {
        let _env = crate::test_support::process_env_guard();
        // No `settings` and no `settings.json` -> `mergePluginSettings` returns
        // `undefined` and `cachePluginSettings` sets no base at all
        // (`pluginLoader.ts:3284-3288`): the cascade cannot gain an `agent`.
        let root = tempfile::tempdir().unwrap();
        let plugins = root.path().join("plugins");
        let manifest_dir = plugins.join("bare").join(".claude-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(manifest_dir.join("plugin.json"), r#"{"name":"bare"}"#).unwrap();

        clear_plugin_settings_base();
        let pass = load_plugin_pass(&[plugins]).unwrap();
        assert_eq!(pass.settings, None);
        assert_eq!(plugin_settings_base(), None, "no base layer is published");
        assert!(
            merged_settings_after_pass(root.path())
                .get("agent")
                .is_none(),
            "nothing may inject agent into the cascade"
        );
        assert!(pass.hooks.is_empty(), "no hooks declared, none registered");
        assert_eq!(pass.report.plugins.len(), 1);
    }

    #[test]
    fn builtin_state_treats_any_present_value_as_the_users_choice() {
        // `builtinPlugins.ts:71-76`: `userSetting !== undefined ? userSetting
        // === true : (defaultEnabled ?? true)`. The settings schema admits
        // `string[]` values (`types.ts:593-598`), so an array-valued entry is
        // present-and-not-true and disables a default-on plugin instead of
        // falling back to the default.
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        fs::create_dir_all(&config_root).unwrap();
        fs::write(
            config_root.join("config.json"),
            r#"{"enabledPlugins":{
                "alpha@builtin":["1.2.3"],
                "beta@builtin":null,
                "gamma@builtin":true,
                "delta@builtin":false
            }}"#,
        )
        .unwrap();
        let definition = |name: &str, default_enabled: bool| BuiltinPluginDefinition {
            name: name.into(),
            description: name.into(),
            version: None,
            default_enabled,
            skills: Vec::new(),
            mcp_servers: Vec::new(),
            hooks_events: Vec::new(),
        };
        let definitions = vec![
            definition("alpha", true),
            definition("beta", true),
            definition("gamma", false),
            definition("delta", true),
            definition("epsilon", true),
        ];
        let states = builtin_plugin_states(&config_root, &definitions).unwrap();
        let enabled: BTreeMap<&str, bool> = states
            .iter()
            .map(|state| (state.name.as_str(), state.enabled))
            .collect();
        assert!(!enabled["alpha"], "array value is present, not `true`");
        assert!(
            !enabled["beta"],
            "null is present; the default must not return"
        );
        assert!(enabled["gamma"], "true wins over a false default");
        assert!(!enabled["delta"], "false stays false");
        assert!(enabled["epsilon"], "absent falls back to the default");
    }

    #[test]
    fn marketplace_entries_carry_dependencies_and_last_updated() {
        // `PluginMarketplaceEntrySchema` extends a partial `PluginManifestSchema`
        // (`schemas.ts:1254-1284`), so an entry may carry the manifest's
        // `dependencies`; they are normalized by the same parser
        // (`DependencyRefSchema`, `schemas.ts:1367-1390`), the `@^range` string
        // form and the object form folding to the same `name`/`version` pair.
        let root = tempfile::tempdir().unwrap();
        let dir = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"demo","source":"./demo","dependencies":["dep@other@^1.2",{"name":"solo","version":"3.0.0"}]}"#,
        );
        let manifest = load_marketplace_manifest(&dir).unwrap();
        assert_eq!(
            manifest.plugins[0].dependencies,
            vec![
                PluginDependency {
                    name: "dep@other".to_owned(),
                    version: Some("^1.2".to_owned()),
                },
                PluginDependency {
                    name: "solo".to_owned(),
                    version: Some("3.0.0".to_owned()),
                },
            ]
        );

        // `addMarketplaceSource` stamps `lastUpdated` on every add
        // (`marketplaceManager.ts:1914-1918`), and the entry round-trips it.
        let config_root = root.path().join("config");
        add_local_marketplace(&config_root, &dir, None).unwrap();
        let raw: Value = serde_json::from_str(
            &fs::read_to_string(known_marketplaces_path(&config_root)).unwrap(),
        )
        .unwrap();
        assert!(
            raw["tools"]["lastUpdated"]
                .as_str()
                .is_some_and(|value| value.contains('T')),
            "{raw}"
        );
        let known = read_known_marketplaces(&config_root).unwrap();
        assert_eq!(
            known["tools"].last_updated.as_deref(),
            raw["tools"]["lastUpdated"].as_str()
        );
    }

    #[test]
    fn removing_a_marketplace_cleans_only_the_cache_layout_paths() {
        // `removeMarketplaceSource` (`marketplaceManager.ts:1961-1967`) deletes
        // `{marketplacesDir}/{name}` and `{name}.json` and nothing else.
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let marketplace =
            write_marketplace(root.path(), "tools", r#"{"name":"demo","source":"./demo"}"#);
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let cache_dir = marketplace_cache_dir(&config_root);
        fs::create_dir_all(cache_dir.join("tools")).unwrap();
        fs::write(cache_dir.join("tools").join("clone.json"), "{}").unwrap();
        fs::write(cache_dir.join("tools.json"), "{}").unwrap();
        fs::write(cache_dir.join("other.json"), "{}").unwrap();

        let removed = remove_marketplace(&config_root, "tools").unwrap();
        assert_eq!(removed.name, "tools");
        assert!(!cache_dir.join("tools").exists(), "the cache dir goes");
        assert!(
            !cache_dir.join("tools.json").exists(),
            "the json cache goes"
        );
        assert!(
            cache_dir.join("other.json").exists(),
            "other names untouched"
        );
        assert!(
            marketplace.exists(),
            "the user's own marketplace directory is never deleted"
        );
        assert!(remove_marketplace(&config_root, "tools").is_err());
    }

    #[test]
    fn removing_a_marketplace_also_removes_its_plugins_options_and_settings() {
        // `removeMarketplaceSource` (`marketplaceManager.ts:2031-2047`): the
        // marketplace's installed plugins leave `installed_plugins.json`, their
        // versions are stamped orphaned, their stored options/secrets and data
        // dirs go, and the user settings lose the marketplace + enabled ids.
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let marketplace = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"demo","source":"./demo","version":"1.0.0"}"#,
        );
        let source = marketplace.join("demo");
        fs::create_dir_all(source.join(".claude-plugin")).unwrap();
        fs::write(
            source.join(".claude-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.0.0"}"#,
        )
        .unwrap();
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let entry = install_plugin(&config_root, "demo@tools", PluginScope::User).unwrap();
        // An unrelated marketplace's plugin must survive every leg below.
        let other = write_marketplace(
            root.path(),
            "other",
            r#"{"name":"keep","source":"./keep","version":"1.0.0"}"#,
        );
        let keep_source = other.join("keep");
        fs::create_dir_all(keep_source.join(".claude-plugin")).unwrap();
        fs::write(
            keep_source.join(".claude-plugin/plugin.json"),
            r#"{"name":"keep","version":"1.0.0"}"#,
        )
        .unwrap();
        add_local_marketplace(&config_root, &other, None).unwrap();
        let keep_entry = install_plugin(&config_root, "keep@other", PluginScope::User).unwrap();

        // User settings: marketplace registration + enabled ids + plugin options.
        fs::create_dir_all(&config_root).unwrap();
        fs::write(
            config_root.join("settings.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "extraKnownMarketplaces": {"tools": {"source": "directory"}, "other": {"source": "directory"}},
                "pluginConfigs": {
                    "demo@tools": {"options": {"TOKEN": "sekret"}},
                    "keep@other": {"options": {"TOKEN": "keepme"}}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            config_root.join("config.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "enabledPlugins": {"demo@tools": true, "keep@other": true}
            }))
            .unwrap(),
        )
        .unwrap();
        // Sensitive options + a per-server composite key in the secure document.
        fs::write(
            crate::mcp::McpOAuthStore::path_in(&config_root),
            serde_json::to_string(&serde_json::json!({
                "pluginSecrets": {
                    "demo@tools": {"TOKEN": "sekret"},
                    "demo@tools/server-a": {"TOKEN": "sekret"},
                    "keep@other": {"TOKEN": "keepme"}
                },
                "mcpOAuth": {"demo|abc": {"accessToken": "untouched"}}
            }))
            .unwrap(),
        )
        .unwrap();
        let plugins_dir = config_root.join("plugins");
        let data = get_plugin_data_dir(&plugins_dir, "demo@tools").unwrap();
        fs::write(data.join("keep"), "x").unwrap();

        remove_marketplace(&config_root, "tools").unwrap();

        let installed = load_installed_plugins(&config_root).unwrap();
        assert!(!installed.is_installed("demo@tools"), "the plugin leaves");
        assert!(
            installed.is_installed("keep@other"),
            "other marketplaces stay"
        );
        assert!(
            orphaned_at_path(&entry.install_path).is_file(),
            "version stamped, not deleted"
        );
        assert!(entry.install_path.exists());
        assert!(!data.exists(), "the data dir goes with the marketplace");
        assert!(!orphaned_at_path(&keep_entry.install_path).exists());

        let settings: Value =
            serde_json::from_str(&fs::read_to_string(config_root.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["extraKnownMarketplaces"],
            serde_json::json!({"other": {"source": "directory"}}),
            "only the removed marketplace leaves extraKnownMarketplaces"
        );
        assert_eq!(
            settings["pluginConfigs"],
            serde_json::json!({"keep@other": {"options": {"TOKEN": "keepme"}}}),
            "the removed plugin's options go; the sibling stays"
        );
        let config: Value =
            serde_json::from_str(&fs::read_to_string(config_root.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(
            config["enabledPlugins"],
            serde_json::json!({"keep@other": true}),
            "enabled ids for the marketplace leave with it"
        );
        let secure: Value = serde_json::from_str(
            &fs::read_to_string(crate::mcp::McpOAuthStore::path_in(&config_root)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            secure["pluginSecrets"],
            serde_json::json!({"keep@other": {"TOKEN": "keepme"}}),
            "the top-level and per-server secret keys for the plugin go"
        );
        assert_eq!(
            secure["mcpOAuth"],
            serde_json::json!({"demo|abc": {"accessToken": "untouched"}}),
            "sibling secure subtrees are preserved verbatim"
        );
        assert!(
            marketplace.exists(),
            "the user's own directory is never deleted"
        );
    }

    #[test]
    fn removing_a_marketplace_cleans_project_and_local_settings_legs() {
        // `removeMarketplaceSource` (`marketplaceManager.ts:1971-2028`) cleans
        // `extraKnownMarketplaces`/`enabledPlugins` in the user, project and
        // local sources alike; the project/local legs live at
        // `{cwd}/.claude/settings.json` and `{cwd}/.claude/settings.local.json`
        // (`settings.ts:283-307`), and both keys live in the same document
        // there.
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("proj");
        let settings_dir = project.join(".claude");
        fs::create_dir_all(&settings_dir).unwrap();
        let project_doc = serde_json::json!({
            "extraKnownMarketplaces": {
                "tools": {"source": "directory"},
                "other": {"source": "directory"}
            },
            "enabledPlugins": {"demo@tools": true, "keep@other": true},
            "model": "keepme"
        });
        fs::write(
            settings_dir.join("settings.json"),
            serde_json::to_string_pretty(&project_doc).unwrap(),
        )
        .unwrap();
        let local_doc = serde_json::json!({
            "extraKnownMarketplaces": {"tools": {"source": "directory"}},
            "enabledPlugins": {"demo@tools": false},
            "permissions": {"allow": ["Bash(ls)"]}
        });
        fs::write(
            settings_dir.join("settings.local.json"),
            serde_json::to_string_pretty(&local_doc).unwrap(),
        )
        .unwrap();

        cleanup_marketplace_project_settings(&project, "tools");

        let after: Value =
            serde_json::from_str(&fs::read_to_string(settings_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            after["extraKnownMarketplaces"],
            serde_json::json!({"other": {"source": "directory"}}),
            "only the removed marketplace leaves the project document"
        );
        assert_eq!(
            after["enabledPlugins"],
            serde_json::json!({"keep@other": true}),
            "enabled ids ending in @tools leave; the sibling stays"
        );
        assert_eq!(after["model"], "keepme", "sibling keys survive");
        let after_local: Value = serde_json::from_str(
            &fs::read_to_string(settings_dir.join("settings.local.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            after_local["extraKnownMarketplaces"],
            serde_json::json!({}),
            "an emptied parent is kept, as the undefined merge does"
        );
        assert_eq!(
            after_local["enabledPlugins"],
            serde_json::json!({}),
            "the local document's enabled ids leave too"
        );
        assert_eq!(
            after_local["permissions"],
            serde_json::json!({"allow": ["Bash(ls)"]}),
            "unrelated content survives both legs"
        );

        // No documents at all is not an error — the legs are best-effort, the
        // same discipline as `remove_marketplace_in`'s other cleanup.
        let empty = root.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        cleanup_marketplace_project_settings(&empty, "tools");

        // An unparseable document is untouched rather than failing the removal.
        let bad = root.path().join("bad");
        fs::create_dir_all(bad.join(".claude")).unwrap();
        fs::write(bad.join(".claude/settings.json"), "{not json").unwrap();
        cleanup_marketplace_project_settings(&bad, "tools");
        assert_eq!(
            fs::read_to_string(bad.join(".claude/settings.json")).unwrap(),
            "{not json"
        );
    }

    #[test]
    fn removing_a_seed_registered_marketplace_refuses_with_guidance() {
        // `removeMarketplaceSource` (`marketplaceManager.ts:1943-1951`): a
        // seed-registered marketplace is not removable at all.
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let seed = root.path().join("seed");
        let marketplace =
            write_marketplace(&seed, "seeded", r#"{"name":"demo","source":"./demo"}"#);
        add_local_marketplace(&config_root, &marketplace, None).unwrap();
        let env = PluginDirEnv {
            seed_dir: Some(seed.to_string_lossy().into_owned()),
            ..PluginDirEnv::default()
        };
        let error = remove_marketplace_in(&config_root, "seeded", &env).unwrap_err();
        assert!(
            error.to_string().contains("read-only seed directory"),
            "{error:#}"
        );
        // The refusal happens before any state is written.
        assert!(
            read_known_marketplaces(&config_root)
                .unwrap()
                .contains_key("seeded")
        );
    }

    #[test]
    fn delete_plugin_options_removes_settings_and_secret_entries() {
        // `deletePluginOptions` (`pluginOptionsStorage.ts:210-272`): removes
        // the settings entry and both the top-level and `${id}/` secret keys;
        // nothing stored means no file is rewritten.
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        fs::create_dir_all(&config_root).unwrap();
        fs::write(
            config_root.join("settings.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "pluginConfigs": {"demo@tools": {"options": {"A": 1}}, "keep@other": {"options": {"B": 2}}}
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            crate::mcp::McpOAuthStore::path_in(&config_root),
            serde_json::to_string(&serde_json::json!({
                "pluginSecrets": {
                    "demo@tools": {"A": "secret"},
                    "demo@tools/ws": {"B": "secret"},
                    "demo@toolsmith": {"A": "not-this-plugin"}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        delete_plugin_options(&config_root, "demo@tools");
        let settings: Value =
            serde_json::from_str(&fs::read_to_string(config_root.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["pluginConfigs"],
            serde_json::json!({"keep@other": {"options": {"B": 2}}}),
            "a near-miss id must not be touched by the `/` prefix rule"
        );
        let secure: Value = serde_json::from_str(
            &fs::read_to_string(crate::mcp::McpOAuthStore::path_in(&config_root)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            secure["pluginSecrets"],
            serde_json::json!({"demo@toolsmith": {"A": "not-this-plugin"}}),
            "only the exact id and its composites go"
        );
        // A second delete with nothing stored rewrites neither file: the
        // bytes must be byte-identical.
        let settings_before = fs::read_to_string(config_root.join("settings.json")).unwrap();
        delete_plugin_options(&config_root, "demo@tools");
        assert_eq!(
            fs::read_to_string(config_root.join("settings.json")).unwrap(),
            settings_before
        );
        // An emptied secret subtree leaves the document entirely.
        delete_plugin_options(&config_root, "keep@other");
        let secure: Value = serde_json::from_str(
            &fs::read_to_string(crate::mcp::McpOAuthStore::path_in(&config_root)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            secure["pluginSecrets"],
            serde_json::json!({"demo@toolsmith": {"A": "not-this-plugin"}})
        );
        delete_plugin_options(&config_root, "demo@toolsmith");
        let secure: Value = serde_json::from_str(
            &fs::read_to_string(crate::mcp::McpOAuthStore::path_in(&config_root)).unwrap(),
        )
        .unwrap();
        assert!(
            secure.get("pluginSecrets").is_none(),
            "an emptied subtree disappears, like legacy's undefined: {secure}"
        );
    }

    /// The cached-read resolver must accept an **extensionless** manifest file,
    /// because that is a shape legacy writes itself: `loadAndCacheMarketplace`
    /// renames the downloaded `{tempName}.json` to
    /// `finalCachePath = join(cacheDir, marketplace.name)`
    /// (`marketplaceManager.ts:1709`, renamed at `:1738`), and
    /// `readCachedMarketplace` (`:2058-2074`) falls back to `installLocation`
    /// with no suffix test. Ground truth came from driving legacy's real
    /// `getMarketplaceCacheOnly` over a `url` entry whose `installLocation` is
    /// `marketplaces/url-bare` — it read OK. Refusing such a file makes Rust
    /// unable to open marketplace state that legacy created.
    #[test]
    fn cached_read_resolver_accepts_an_extensionless_manifest_file() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("marketplaces");
        fs::create_dir_all(&cache).unwrap();

        // A `url` marketplace exactly as legacy's add path leaves it.
        let bare = cache.join("url-bare");
        fs::write(
            &bare,
            r#"{"name":"url-bare","owner":{"name":"t"},"plugins":[]}"#,
        )
        .unwrap();
        assert_eq!(marketplace_manifest_path(&bare).unwrap(), bare);
        assert_eq!(
            load_marketplace_manifest(&bare).unwrap().name,
            "url-bare",
            "a legacy-shaped url cache must be readable"
        );

        // A `.json` file still resolves to itself, so Rust's own url writer
        // (which records `{name}.json`) keeps working.
        let dotted = cache.join("url-json.json");
        fs::write(
            &dotted,
            r#"{"name":"url-json","owner":{"name":"t"},"plugins":[]}"#,
        )
        .unwrap();
        assert_eq!(marketplace_manifest_path(&dotted).unwrap(), dotted);

        // A directory still prefers the nested manifest over a bare file.
        let cloned = cache.join("git-mkt");
        fs::create_dir_all(cloned.join(".claude-plugin")).unwrap();
        fs::write(
            cloned.join(".claude-plugin/marketplace.json"),
            r#"{"name":"git-mkt","owner":{"name":"t"},"plugins":[]}"#,
        )
        .unwrap();
        assert_eq!(
            marketplace_manifest_path(&cloned).unwrap(),
            cloned.join(".claude-plugin").join("marketplace.json")
        );

        // Relaxing the suffix gate must not swallow a missing path.
        assert!(marketplace_manifest_path(&cache.join("absent")).is_err());
    }

    /// Legacy keeps the strict `.json` rule where it actually lives — on the
    /// *add input*, `parseMarketplaceInput.ts:126-140` — so moving the gate out
    /// of the shared resolver must not silently loosen registration either.
    #[test]
    fn adding_a_marketplace_still_refuses_a_non_json_file_input() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let cache = root.path().join("marketplaces");
        fs::create_dir_all(&cache).unwrap();
        let bare = cache.join("url-bare");
        fs::write(
            &bare,
            r#"{"name":"url-bare","owner":{"name":"t"},"plugins":[]}"#,
        )
        .unwrap();

        // Readable as a cache, but not registrable as user input.
        assert!(marketplace_manifest_path(&bare).is_ok());
        let error = add_local_marketplace(&config_root, &bare, None).unwrap_err();
        assert!(
            error.to_string().contains("must point to a .json file"),
            "{error:#}"
        );
        assert!(
            !known_marketplaces_path(&config_root).exists(),
            "the refusal must happen before any state is written"
        );

        // The same document named `.json` registers fine.
        let dotted = cache.join("ok.json");
        fs::write(
            &dotted,
            r#"{"name":"ok","owner":{"name":"t"},"plugins":[]}"#,
        )
        .unwrap();
        let added = add_local_marketplace(&config_root, &dotted, None).unwrap();
        assert_eq!(added.name, "ok");
        assert_eq!(added.source["source"], Value::String("file".to_owned()));
    }

    #[test]
    fn validate_marketplace_reports_legacy_warnings_and_duplicate_texts() {
        let root = tempfile::tempdir().unwrap();
        let dir = write_marketplace(
            root.path(),
            "tools",
            r#"{"name":"demo","source":"./demo","version":"2.0.0"}"#,
        );
        // The plugin's own manifest disagrees with the entry: legacy warns and
        // install follows plugin.json (`validatePlugin.ts:441-487`).
        let source = dir.join("demo/.claude-plugin");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("plugin.json"),
            r#"{"name":"demo","version":"1.0.0"}"#,
        )
        .unwrap();
        let manifest = load_marketplace_manifest(&dir).unwrap();
        let diagnostics = validate_marketplace(&manifest);
        let warning = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.field == "plugins.0.version")
            .expect("version-mismatch warning");
        assert_eq!(warning.severity, PluginDiagnosticSeverity::Warning);
        assert_eq!(
            warning.message,
            "Entry declares version \"2.0.0\" but ./demo/.claude-plugin/plugin.json says \"1.0.0\". \
             At install time, plugin.json wins (calculatePluginVersion precedence) — the entry version is silently ignored. \
             Update this entry to \"1.0.0\" to match."
        );
        // Matching versions produce no version warning.
        fs::write(
            source.join("plugin.json"),
            r#"{"name":"demo","version":"2.0.0"}"#,
        )
        .unwrap();
        let manifest = load_marketplace_manifest(&dir).unwrap();
        assert!(
            !validate_marketplace(&manifest)
                .iter()
                .any(|diagnostic| diagnostic.field == "plugins.0.version")
        );

        // Duplicate entry names use the legacy text (`validatePlugin.ts:434-437`).
        let duplicates = write_marketplace(
            root.path(),
            "dups",
            r#"{"name":"a","source":"./a"},{"name":"a","source":"./b"}"#,
        );
        let manifest = load_marketplace_manifest(&duplicates).unwrap();
        let duplicate = validate_marketplace(&manifest)
            .into_iter()
            .find(|diagnostic| diagnostic.message.contains("Duplicate plugin name"))
            .expect("duplicate diagnostic");
        assert_eq!(duplicate.field, "plugins.1.name");
        assert_eq!(
            duplicate.message,
            "Duplicate plugin name \"a\" found in marketplace"
        );
    }

    // ---- plugin LSP servers -------------------------------------------------
    // Every assertion here is pinned to a verbatim bun oracle transcript against
    // the real `src/utils/plugins/lspPluginIntegration.ts`, not to a reading of it:
    //   .tmp-vim-probe/lsp-plugin-sources-oracle.ts      cases A,B,C,D,E,F,I,J,K,L,M,N,O
    //   .tmp-vim-probe/lsp-config-shape-oracle.ts        defaults, env injection, scoping
    //   .tmp-vim-probe/lsp-userconfig-gate-oracle.ts     cases Q1,Q2,R
    // Run them with `NODE_ENV=test bun <file>`; the probe needs NODE_ENV set or
    // config access throws inside the imported module graph.

    fn lsp_plugin(root: &Path, name: &str, manifest_extra: &str) -> PluginDescriptor {
        let dir = root.join(name);
        fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        fs::write(
            dir.join(".claude-plugin/plugin.json"),
            format!(r#"{{"name":"{name}"{manifest_extra}}}"#),
        )
        .unwrap();
        load(&dir).unwrap()
    }

    fn lsp_names(servers: &[(String, crate::tools::lsp_tool::LspServerConfig)]) -> Vec<String> {
        servers.iter().map(|(name, _)| name.clone()).collect()
    }

    #[test]
    fn lsp_both_sources_load_and_the_manifest_wins_a_name_collision() {
        // Oracle `A`: same key in `.lsp.json` and `manifest.lspServers` -- the
        // VALUES say "from-manifest", and (oracle `C`) the KEY ORDER is source
        // order, not alphabetical: `.lsp.json` first, manifest after. Order is
        // load-bearing because `LSPServerManager` routes an extension to the first
        // server that claimed it (`LSPServerManager.ts:107-117`).
        let root = tempfile::tempdir().unwrap();
        let descriptor = lsp_plugin(root.path(), "demo", "");
        fs::write(
            descriptor.root.join(LSP_CONFIG_FILENAME),
            r#"{"shared":{"command":"from-lsp-json","extensionToLanguage":{".x":"json"}},
                "z":{"command":"z","extensionToLanguage":{".z":"z"}}}"#,
        )
        .unwrap();
        fs::write(
            &descriptor.manifest,
            r#"{"name":"demo","lspServers":{"shared":{"command":"from-manifest","extensionToLanguage":{".x":"manifest"}},"a":{"command":"a","extensionToLanguage":{".a":"a"}}}}"#,
        )
        .unwrap();
        let (servers, diagnostics) = load_plugin_lsp_servers(&descriptor);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(
            lsp_names(&servers),
            ["shared", "z", "a"],
            "merge keeps .lsp.json slots first, manifest keys after"
        );
        assert_eq!(servers[0].1.command, "from-manifest");
        assert_eq!(
            servers[0].1.extension_to_language[".x"], "manifest",
            "the later Object.assign wins the value at the earlier position"
        );
    }

    #[test]
    fn lsp_file_form_rejects_whole_document_while_inline_form_is_per_entry() {
        // The asymmetry the two zod call sites create. Oracle `K`: one bad entry
        // in a `.lsp.json` takes its valid sibling down with it (result: `undefined`,
        // 1 error). Inline, `PluginManifestSchema` is the gate — it parses the
        // whole `lspServers` record at load, so the same entry takes the *plugin*
        // down before activation is reached (legacy's `loadPluginManifest`
        // throws). Both halves are asserted on the SAME inputs.
        let bad = r#""bad":{"command":"has space","extensionToLanguage":{".x":"x"}}"#;
        let good = r#""ok":{"command":"srv","extensionToLanguage":{".x":"x"}}"#;

        // ── file form, via the optional `.lsp.json`
        let root = tempfile::tempdir().unwrap();
        let descriptor = lsp_plugin(root.path(), "demo", "");
        fs::write(
            descriptor.root.join(LSP_CONFIG_FILENAME),
            format!("{{{good},{bad}}}"),
        )
        .unwrap();
        let (servers, diagnostics) = load_plugin_lsp_servers(&descriptor);
        assert!(
            servers.is_empty(),
            "a file is one z.record parse: {servers:?} should be empty"
        );
        assert_eq!(diagnostics.len(), 1);
        assert!(
            diagnostics[0]
                .message
                .contains("Command should not contain spaces"),
            "{}",
            diagnostics[0].message
        );

        // ── inline form, same two entries: the manifest schema rejects the
        //    document, so `load` errors and `ok` never registers. The check
        //    failure is `soft`, so zod still names the offending server path.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("demo");
        fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        fs::write(
            dir.join(".claude-plugin/plugin.json"),
            format!(r#"{{"name":"demo","lspServers":{{{good},{bad}}}}}"#),
        )
        .unwrap();
        let error = load(&dir).unwrap_err().to_string();
        assert!(
            error.contains("lspServers.bad.command: Command should not contain spaces"),
            "{error}"
        );
        assert!(
            !error.contains("lspServers.ok"),
            "the good sibling is not the failure: {error}"
        );
    }

    #[test]
    fn lsp_schema_rules_serde_cannot_enforce_are_enforced() {
        // Oracle `H` (unknown key → whole `.lsp.json` rejected, `unrecognized_keys`)
        // and `M` (extension without a leading dot → rejected, `invalid_key`), and
        // oracle `N` (an array document → `expected record`).
        let cases = [
            (
                "strictObject",
                r#"{"s":{"command":"srv","extensionToLanguage":{".x":"x"},"nope":1}}"#,
                "Unrecognized key",
            ),
            (
                "dot-extension",
                r#"{"s":{"command":"srv","extensionToLanguage":{"ts":"typescript"}}}"#,
                "must start with dot",
            ),
            (
                "record-document",
                r#"[{"command":"srv","extensionToLanguage":{".x":"x"}}]"#,
                "expected record",
            ),
        ];
        for (title, document, expected) in cases {
            let root = tempfile::tempdir().unwrap();
            let descriptor = lsp_plugin(root.path(), "demo", "");
            fs::write(descriptor.root.join(LSP_CONFIG_FILENAME), document).unwrap();
            let (servers, diagnostics) = load_plugin_lsp_servers(&descriptor);
            assert!(servers.is_empty(), "{title}: {servers:?}");
            assert_eq!(diagnostics.len(), 1, "{title}");
            assert!(
                diagnostics[0].message.contains(expected),
                "{title}: {}",
                diagnostics[0].message
            );
        }
    }

    #[test]
    fn lsp_manifest_path_must_be_relative_json_inside_the_plugin() {
        // Two layers, matching legacy's two gates. `./../outside.json` passes
        // `PluginManifestSchema` (`./` prefix, `.json` suffix) and is stopped by
        // activation's containment check (`lsp_path_within_plugin`,
        // `lspPluginIntegration.ts:64-84`, oracle `E`). A spelling the schema
        // rejects never reaches activation at all (oracle `R`): the plugin does
        // not load. Oracle `O` shows an array may mix a path and an inline record
        // and both load, which is asserted last so the guard is proved not
        // over-broad.
        let root = tempfile::tempdir().unwrap();
        let descriptor = lsp_plugin(
            root.path(),
            "demo",
            r#","lspServers":["./../outside.json"]"#,
        );
        let (servers, diagnostics) = load_plugin_lsp_servers(&descriptor);
        assert!(servers.is_empty());
        assert_eq!(diagnostics.len(), 1);
        assert!(
            diagnostics[0]
                .message
                .contains("must be relative and within plugin directory"),
            "{}",
            diagnostics[0].message
        );

        // A bare path fails the manifest schema, so there is no descriptor to
        // activate. Legacy prints the check message at the field or its index.
        for (body, field) in [
            (r#""name":"demo2","lspServers":"other.json""#, "lspServers"),
            (
                r#""name":"demo2","lspServers":["../outside.json"]"#,
                "lspServers.0",
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("demo2");
            fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
            fs::write(
                dir.join(".claude-plugin/plugin.json"),
                format!("{{{body}}}"),
            )
            .unwrap();
            let error = load(&dir).unwrap_err().to_string();
            assert!(
                error.contains(&format!("{field}: Invalid string: must start with \"./\"")),
                "{body}: {error}"
            );
        }

        // The legal spelling works, and an array mixes both forms.
        let root = tempfile::tempdir().unwrap();
        let descriptor = lsp_plugin(root.path(), "demo3", "");
        fs::write(
            descriptor.root.join("other.json"),
            r#"{"fromPath":{"command":"srv","extensionToLanguage":{".x":"x"}}}"#,
        )
        .unwrap();
        fs::write(
            &descriptor.manifest,
            r#"{"name":"demo3","lspServers":["./other.json",{"fromInline":{"command":"i","extensionToLanguage":{".y":"y"}}}]}"#,
        )
        .unwrap();
        let descriptor = load(&descriptor.root).unwrap();
        let (servers, diagnostics) = load_plugin_lsp_servers(&descriptor);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(lsp_names(&servers), ["fromPath", "fromInline"]);
    }

    #[test]
    fn lsp_no_sources_and_no_manifest_key_contribute_nothing_silently() {
        // Oracle `I`: neither source present → `undefined` and `errors.length: 0`.
        // A missing `.lsp.json` is ENOENT-tolerated (`:86`), so a plugin with no
        // LSP interest must not look broken to the caller.
        let root = tempfile::tempdir().unwrap();
        let descriptor = lsp_plugin(root.path(), "quiet", "");
        let (servers, diagnostics) = load_plugin_lsp_servers(&descriptor);
        assert!(servers.is_empty());
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[test]
    fn lsp_environment_resolution_substitutes_root_and_keeps_missing_refs_literal() {
        // From the shape probe: `${CLAUDE_PLUGIN_ROOT}` is substituted and
        // slash-normalized, a `${VAR}` with no value is left verbatim
        // (`LSP_ORACLE_MISSING` came back as the literal), and the two injected
        // env keys appear. `${VAR:-default}` needs no environment to resolve, so
        // the test does not mutate the process env that every other test shares.
        let root = tempfile::tempdir().unwrap();
        let plugins_dir = root.path().join("plugins");
        let config_root = root.path().join("config");
        let descriptor = lsp_plugin(root.path(), "demo", "");
        fs::write(
            descriptor.root.join(LSP_CONFIG_FILENAME),
            r#"{"s":{"command":"${CLAUDE_PLUGIN_ROOT}/bin/srv","args":["${CLAUDIX_DEFINITELY_UNSET_VAR}","${CLAUDIX_DEFINITELY_UNSET_VAR:-fallback}"],"extensionToLanguage":{".x":"x"}}}"#,
        )
        .unwrap();
        let (resolved, diagnostics) = plugin_lsp_servers(&descriptor, &config_root, &plugins_dir);
        let servers = resolved.expect("resolves");
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(servers.len(), 1);
        let (name, config) = &servers[0];
        assert_eq!(name, "plugin:demo:s", "scoped after resolution");
        assert!(!config.command.contains("${CLAUDE_PLUGIN_ROOT}"));
        assert!(
            config.command.ends_with("/bin/srv"),
            "slash-normalized suffix survives: {}",
            config.command
        );
        assert!(config.command.contains("demo"), "{}", config.command);
        assert_eq!(
            config.args.as_deref(),
            Some(
                &[
                    "${CLAUDIX_DEFINITELY_UNSET_VAR}".to_string(),
                    "fallback".to_string(),
                ][..]
            ),
            "an unset var stays literal, a defaulted one takes its fallback"
        );
        let env = config.env.as_ref().expect("env is always injected");
        // The injected entry is the raw path, NOT normalized
        // (`lspPluginIntegration.ts:267`); the probe printed it with backslashes.
        // `canonicalize()` is the wrong oracle on Windows: it returns a `\\?\`
        // verbatim path, while legacy injects the plain absolute `plugin.path`.
        let expected_root = descriptor.root.to_string_lossy().into_owned();
        assert_eq!(
            env.get("CLAUDE_PLUGIN_ROOT").map(String::as_str),
            Some(expected_root.as_str())
        );
        assert!(env.contains_key("CLAUDE_PLUGIN_DATA"));
        assert!(
            !plugins_dir.join("data").exists(),
            "evaluating a predicate must not mkdir the plugin data dir"
        );
    }

    #[test]
    fn lsp_user_config_gate_decides_whether_the_whole_plugin_survives() {
        // Oracle `Q1` vs `Q2`, the sharpest pair here: the SAME config, one field
        // apart in the manifest.
        //   without `userConfig` → the lookup is skipped, the reference stays
        //     literal, the plugin contributes its server;
        //   with `userConfig` declared but unsaved → `substituteUserConfigVariables`
        //     throws, `config.ts:33-41` drops the WHOLE plugin.
        let body = r#"{"s":{"command":"srv","args":["${user_config.TOKEN}"],"extensionToLanguage":{".x":"x"}}}"#;

        let root = tempfile::tempdir().unwrap();
        let plugins_dir = root.path().join("plugins");
        let config_root = root.path().join("config");
        let descriptor = lsp_plugin(root.path(), "undeclared", "");
        fs::write(descriptor.root.join(LSP_CONFIG_FILENAME), body).unwrap();
        let (outcome, _) = plugin_lsp_servers(&descriptor, &config_root, &plugins_dir);
        let servers = outcome.expect("Q1 resolves");
        assert_eq!(
            servers[0].1.args.as_deref(),
            Some(&["${user_config.TOKEN}".to_string()][..]),
            "gated by manifest.userConfig, so nothing is substituted"
        );

        let root = tempfile::tempdir().unwrap();
        let descriptor = lsp_plugin(
            root.path(),
            "declared",
            r#","userConfig":{"TOKEN":{"type":"string","title":"Token","description":"x"}}"#,
        );
        fs::write(descriptor.root.join(LSP_CONFIG_FILENAME), body).unwrap();
        let (outcome, _) = plugin_lsp_servers(&descriptor, &root.path().join("c"), &plugins_dir);
        let error = outcome.expect_err("Q2: declared but unsaved must drop the plugin");
        assert!(
            error.contains("Missing required user configuration value: TOKEN"),
            "{error}"
        );

        // And once the value IS saved, the same plugin resolves.
        let config_root = root.path().join("saved");
        fs::create_dir_all(&config_root).unwrap();
        fs::write(
            config_root.join("settings.json"),
            r#"{"pluginConfigs":{"declared@inline":{"options":{"TOKEN":"sekret"}}}}"#,
        )
        .unwrap();
        let servers = plugin_lsp_servers(&descriptor, &config_root, &plugins_dir)
            .0
            .expect("resolves");
        assert_eq!(
            servers[0].1.args.as_deref(),
            Some(&["sekret".to_string()][..])
        );
    }

    #[test]
    fn lsp_advertising_predicate_counts_only_registered_servers() {
        // The predicate the gate consumes, on the two things that decide it:
        // a config that registers → true; a config that every layer would drop →
        // false. The `restartOnCrash` case is the one an "any config exists"
        // shortcut gets wrong: it survives zod and resolves fine, but
        // `createLSPServerInstance` throws (`LSPServerInstance.ts:95-103`), zero
        // instances register, and legacy hides the tool.
        let root = tempfile::tempdir().unwrap();
        let dirs = vec![root.path().to_path_buf()];
        let config_root = root.path().join("config");
        let plugins_dir = root.path().join("plugins");
        assert!(
            !lsp_server_configs_present(&dirs, &config_root, &plugins_dir),
            "an empty directory has no servers"
        );

        let descriptor = lsp_plugin(root.path(), "unrunnable", "");
        fs::write(
            descriptor.root.join(LSP_CONFIG_FILENAME),
            r#"{"s":{"command":"srv","extensionToLanguage":{".x":"x"},"restartOnCrash":true}}"#,
        )
        .unwrap();
        let report = resolve_all_plugin_lsp_servers(&dirs, &config_root, &plugins_dir);
        assert!(
            report.servers.is_empty(),
            "a server that cannot register must not count: {:?}",
            lsp_names(&report.servers)
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.message.contains("restartOnCrash is not yet implemented")),
            "{:?}",
            report.diagnostics
        );
        assert!(!lsp_server_configs_present(
            &dirs,
            &config_root,
            &plugins_dir
        ));

        // Fix the one field and the same tree advertises.
        fs::write(
            descriptor.root.join(LSP_CONFIG_FILENAME),
            r#"{"s":{"command":"srv","extensionToLanguage":{".x":"x"}}}"#,
        )
        .unwrap();
        assert!(lsp_server_configs_present(
            &dirs,
            &config_root,
            &plugins_dir
        ));
        let servers = lsp_server_configs_for_advertising(&dirs, &config_root, &plugins_dir);
        assert_eq!(lsp_names(&servers), ["plugin:unrunnable:s"]);
        // The predicate and the pool input are the same pass, so feeding the pool
        // what the predicate counted cannot produce an empty map.
        let (pool, failures) =
            crate::tools::lsp_tool::LspServerPool::new(&servers, root.path(), None);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(pool.is_lsp_connected(), "one stopped server connects");
    }

    #[test]
    fn lsp_a_command_that_gains_spaces_after_expansion_still_registers() {
        // The reason the space rule lives in the schema pass and not in the
        // registration filter: zod checks the RAW string
        // (`schemas.ts:713-725`), `resolvePluginLspEnvironment` expands later
        // (`lspPluginIntegration.ts:257`), and nothing re-checks.
        //
        // Oracle `.tmp-vim-probe/lsp-space-gate-oracle.ts` (NODE_ENV=test) printed
        // both halves of that:
        //   P1 `command: "${CLAUDIX_UNSET_VAR:-has space}"` -> LspServerConfigSchema
        //      `success: false`, issues `["Command should not contain spaces. Use
        //      args array for arguments."]`;
        //   P1b the same value inside a whole `.lsp.json` -> `servers: null`, one
        //      `lsp-config-invalid` error keyed on `".lsp.json"`;
        //   P2 `command: "${LSP_ORACLE_SPACEY}"` (space-free raw) -> `success: true`;
        //   P3 with the var = `has space`, the scoped output carried
        //      `command: "has space"` with `errors: 0`.
        // So the case this test is about MUST have a space-free raw. The fixture
        // this test had before was P1 — a raw containing a space — which legacy
        // rejects outright, so it could not demonstrate the rule it named.
        //
        // `${user_config.BIN}` is the space-free raw that expands to a spaced
        // value; it needs no process-env mutation, so the test stays parallel-safe.
        let root = tempfile::tempdir().unwrap();
        let plugins_dir = root.path().join("plugins");
        let config_root = root.path().join("config");
        let descriptor = lsp_plugin(
            root.path(),
            "demo",
            r#","userConfig":{"BIN":{"type":"string","title":"Bin","description":"x"}}"#,
        );
        fs::create_dir_all(&config_root).unwrap();
        fs::write(
            config_root.join("settings.json"),
            r#"{"pluginConfigs":{"demo@inline":{"options":{"BIN":"has space"}}}}"#,
        )
        .unwrap();
        fs::write(
            descriptor.root.join(LSP_CONFIG_FILENAME),
            r#"{"s":{"command":"${user_config.BIN}","extensionToLanguage":{".x":"x"}}}"#,
        )
        .unwrap();
        // The schema pass sees the raw, space-free form and accepts the document.
        let (servers, diagnostics) = load_plugin_lsp_servers(&descriptor);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert!(!servers[0].1.command.contains(' '));
        let resolved = plugin_lsp_servers(&descriptor, &config_root, &plugins_dir)
            .0
            .expect("resolves");
        assert_eq!(
            resolved[0].1.command, "has space",
            "expansion introduced the space, after zod had already passed it"
        );
        // The advertising predicate still counts it — legacy would register it.
        let report = resolve_all_plugin_lsp_servers(
            &[root.path().to_path_buf()],
            &config_root,
            &plugins_dir,
        );
        assert_eq!(lsp_names(&report.servers), ["plugin:demo:s"]);

        // And the other side of P1/P1b: a raw that DOES contain a space never gets
        // that far — the whole document is rejected, so no server registers.
        let root = tempfile::tempdir().unwrap();
        let descriptor = lsp_plugin(root.path(), "rawspace", "");
        fs::write(
            descriptor.root.join(LSP_CONFIG_FILENAME),
            r#"{"s":{"command":"has space","extensionToLanguage":{".x":"x"}}}"#,
        )
        .unwrap();
        let (servers, diagnostics) = load_plugin_lsp_servers(&descriptor);
        assert!(servers.is_empty(), "{servers:?}");
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0]
                .message
                .contains("Command should not contain spaces"),
            "{}",
            diagnostics[0].message
        );
        assert_eq!(diagnostics[0].field, "lspServers..lsp.json");
    }

    // -----------------------------------------------------------------------
    // R1165: declared component fields are typed by PluginManifestSchema
    // -----------------------------------------------------------------------

    #[test]
    fn declared_component_fields_reject_wrong_shapes() {
        // Every one of these is a `PluginManifestSchema` type failure, so
        // `loadPluginManifest` throws and the plugin never loads. The reader
        // used to reinterpret the value as the kind's default directory.
        for body in [
            r#""name":"bad","commands":42"#,
            r#""name":"bad","commands":["./a.md",7]"#,
            r#""name":"bad","commands":{"a":"not-metadata"}"#,
            r#""name":"bad","commands":{"a":{}}"#,
            r#""name":"bad","commands":{"a":{"source":"./a.md","content":"inline"}}"#,
            r#""name":"bad","commands":{"a":{"source":7}}"#,
            r#""name":"bad","commands":{"a":{"content":"x","allowedTools":"Bash"}}"#,
            r#""name":"bad","agents":true"#,
            r#""name":"bad","agents":["./a.md",false]"#,
            r#""name":"bad","skills":{"path":"./skills"}"#,
            r#""name":"bad","outputStyles":9"#,
            r#""name":"bad","hooks":["./h.json",1]"#,
            r#""name":"bad","mcpServers":3"#,
            r#""name":"bad","lspServers":[true]"#,
            r#""name":"bad","channels":{}}"#,
            r#""name":"bad","channels":[1]"#,
        ] {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir_all(root.path().join(".claude-plugin")).unwrap();
            fs::write(
                root.path().join(".claude-plugin/plugin.json"),
                format!("{{{body}}}"),
            )
            .unwrap();
            assert!(
                load(root.path()).is_err(),
                "{body} must fail the manifest schema"
            );
        }

        // Shapes the same schema accepts still load. `commands` object form is
        // the mapping union arm; the rest are path/object/array arms.
        for body in [
            r#""name":"ok","commands":"./commands/""#,
            r#""name":"ok","commands":"./a.txt""#,
            r#""name":"ok","commands":[]"#,
            r#""name":"ok","commands":{"a":{"source":"./a.md","description":"d"}}"#,
            r#""name":"ok","commands":{"a":{"content":"inline markdown"}}"#,
            r#""name":"ok","agents":["./a.md"]"#,
            r#""name":"ok","skills":"./skills/""#,
            r#""name":"ok","outputStyles":[]"#,
            r#""name":"ok","hooks":{"PreToolUse":[]}"#,
            r#""name":"ok","hooks":["./h.json"]"#,
            r#""name":"ok","mcpServers":{}"#,
            r#""name":"ok","mcpServers":"./m.json""#,
            r#""name":"ok","mcpServers":"./b.mcpb""#,
            r#""name":"ok","mcpServers":"https://example.test/b.dxt""#,
            r#""name":"ok","lspServers":"./.lsp.json""#,
            r#""name":"ok","lspServers":{"s":{"command":"srv","extensionToLanguage":{".ts":"typescript"}}}"#,
            r#""name":"ok","channels":[{"server":"s"}]"#,
        ] {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir_all(root.path().join(".claude-plugin")).unwrap();
            fs::write(
                root.path().join(".claude-plugin/plugin.json"),
                format!("{{{body}}}"),
            )
            .unwrap();
            assert!(load(root.path()).is_ok(), "{body} must stay loadable");
        }
    }

    // -----------------------------------------------------------------------
    // R3: legacy manifest path spelling (`schemas.ts:159-203`)
    // -----------------------------------------------------------------------

    /// Every message here was measured against the real schema
    /// (`bun -e` import of `src/utils/plugins/schemas.ts`, zod 4.3.6), not read
    /// off the source: `RelativePath` is `.startsWith('./')`, and the suffix
    /// schemas layer `.endsWith(…)` on top. Both are checks, so zod reports
    /// them at the field — except where the field's own union makes the
    /// failure hard (`commands`), which collapses to `Invalid input`.
    #[test]
    fn manifest_path_spelling_requires_the_dot_prefix_and_legacy_suffixes() {
        for (body, expected) in [
            (
                r#""name":"p","commands":"commands/a.md""#,
                "commands: Invalid input",
            ),
            (
                r#""name":"p","commands":["./a.md","b.md"]"#,
                "commands: Invalid input",
            ),
            (
                r#""name":"p","commands":{"a":{"source":"a.md"}}"#,
                "commands: Invalid input",
            ),
            (
                r#""name":"p","agents":"agents/a.md""#,
                "agents: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","agents":"./agents/a.txt""#,
                "agents: Invalid string: must end with \".md\"",
            ),
            (
                r#""name":"p","agents":["a.md"]"#,
                "agents.0: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","skills":"skills/""#,
                "skills: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","outputStyles":"styles/""#,
                "outputStyles: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","hooks":"hooks/hooks.json""#,
                "hooks: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","hooks":"./h.txt""#,
                "hooks: Invalid string: must end with \".json\"",
            ),
            (
                r#""name":"p","hooks":["h.json"]"#,
                "hooks.0: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","mcpServers":"hooks/x.json""#,
                "mcpServers: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","mcpServers":"./x""#,
                "mcpServers: Invalid string: must end with \".json\"",
            ),
            (
                r#""name":"p","mcpServers":"./x.JSON""#,
                "mcpServers: Invalid string: must end with \".json\"",
            ),
            (
                r#""name":"p","mcpServers":"https://example.test/x.json""#,
                "mcpServers: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","mcpServers":["./a.json","b.json"]"#,
                "mcpServers.1: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","lspServers":"x.json""#,
                "lspServers: Invalid string: must start with \"./\"",
            ),
            (
                r#""name":"p","lspServers":["./a.json","../outside.json"]"#,
                "lspServers.1: Invalid string: must start with \"./\"",
            ),
        ] {
            let error = manifest_error(body);
            assert!(error.contains(expected), "{body}: {error}");
        }

        // Both check failures on one value are collected, in schema order.
        let error = manifest_error(r#""name":"p","agents":"agents/a.txt""#);
        assert!(
            error.contains("agents: Invalid string: must start with \"./\"")
                && error.contains("agents: Invalid string: must end with \".md\""),
            "{error}"
        );
    }

    /// The accept side of the same rules: every legacy spelling loads.
    #[test]
    fn manifest_path_spelling_accepts_the_legacy_forms() {
        for body in [
            r#""name":"p","commands":"./a.md""#,
            r#""name":"p","commands":"./a.txt""#,
            r#""name":"p","commands":{"./about":{"source":"./about.md"}}"#,
            r#""name":"p","agents":"./a.md""#,
            r#""name":"p","agents":["./a.md","./b.md"]"#,
            r#""name":"p","skills":"./skills/""#,
            r#""name":"p","outputStyles":"./styles/""#,
            r#""name":"p","hooks":"./h.json""#,
            r#""name":"p","hooks":["./h.json"]"#,
            r#""name":"p","mcpServers":"./m.json""#,
            r#""name":"p","mcpServers":"./b.mcpb""#,
            r#""name":"p","mcpServers":"./b.dxt""#,
            r#""name":"p","mcpServers":"https://example.test/b.dxt""#,
            r#""name":"p","lspServers":"./x.json""#,
        ] {
            let (_root, _descriptor) = load_manifest_with(body);
        }
    }

    // -----------------------------------------------------------------------
    // R3: inline `lspServers` are strict at load (`LspServerConfigSchema`)
    // -----------------------------------------------------------------------

    #[test]
    fn inline_lsp_server_check_failures_keep_their_field_paths() {
        // A check failure is `continue: true`, so zod surfaces it through the
        // enclosing `lspServers` union with the server and field named. These
        // are exactly legacy's top-level issue messages.
        for (body, expected) in [
            (
                r#""name":"p","lspServers":{"demo":{"command":"","extensionToLanguage":{".x":"x"}}}"#,
                "lspServers.demo.command: Too small: expected string to have >=1 characters",
            ),
            (
                r#""name":"p","lspServers":{"demo":{"command":"a b","extensionToLanguage":{".x":"x"}}}"#,
                "lspServers.demo.command: Command should not contain spaces. Use args array for arguments.",
            ),
            (
                r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{}}}"#,
                "lspServers.demo.extensionToLanguage: extensionToLanguage must have at least one mapping",
            ),
            (
                r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":""}}}"#,
                "lspServers.demo.extensionToLanguage..x: Too small: expected string to have >=1 characters",
            ),
            (
                r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"args":[""]}}"#,
                "lspServers.demo.args.0: Too small: expected string to have >=1 characters",
            ),
            (
                r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"startupTimeout":0}}"#,
                "lspServers.demo.startupTimeout: Too small: expected number to be >0",
            ),
            (
                r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"maxRestarts":-1}}"#,
                "lspServers.demo.maxRestarts: Too small: expected number to be >=0",
            ),
            (
                r#""name":"p","lspServers":[{"demo":{"command":"","extensionToLanguage":{".x":"x"}}}]"#,
                "lspServers.0.demo.command: Too small: expected string to have >=1 characters",
            ),
        ] {
            let error = manifest_error(body);
            assert!(error.contains(expected), "{body}: {error}");
        }
    }

    #[test]
    fn inline_lsp_server_shape_failures_collapse_the_field() {
        // A hard failure (`invalid_type`, `invalid_key`, `unrecognized_keys`, a
        // bad enum) aborts the record arm, so the union reports only
        // `lspServers: Invalid input`. These manifests must still be rejected:
        // the plugin does not load, exactly as `loadPluginManifest` throws.
        for body in [
            // `command` is required.
            r#""name":"p","lspServers":{"demo":{"extensionToLanguage":{".x":"x"}}}"#,
            r#""name":"p","lspServers":{"demo":{"command":1,"extensionToLanguage":{".x":"x"}}}"#,
            // `extensionToLanguage` is required, and its keys start with a dot
            // and are at least two characters.
            r#""name":"p","lspServers":{"demo":{"command":"srv"}}"#,
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":"x"}}"#,
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{"ts":"typescript"}}}"#,
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".":"x"}}}"#,
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":1}}}"#,
            // `transport` is a closed enum.
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"transport":"pipe"}}"#,
            // `z.strictObject` with an unknown key.
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"nope":1}}"#,
            // Typed optionals.
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"args":"x"}}"#,
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"workspaceFolder":1}}"#,
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"restartOnCrash":"y"}}"#,
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"maxRestarts":1.5}}"#,
            r#""name":"p","lspServers":{"demo":{"command":"srv","extensionToLanguage":{".x":"x"},"startupTimeout":5000.5}}"#,
            // A server that is not an object at all.
            r#""name":"p","lspServers":{"demo":true}"#,
        ] {
            let error = manifest_error(body);
            assert!(
                error.contains("lspServers: Invalid input"),
                "{body}: {error}"
            );
        }
    }

    /// The per-server checks hide behind the union's collapse for hard
    /// failures, so pin them at the function that decides the rejection. Names
    /// and messages are zod's; only the wrapper differs.
    #[test]
    fn inline_lsp_server_record_reports_each_strict_rule() {
        let path = ["lspServers".to_owned(), "demo".to_owned()];
        let issues = validate_lsp_server_config(
            &path,
            &serde_json::json!({
                "command": "a b",
                "extensionToLanguage": {".x": "x"},
                "transport": "pipe",
                "nope": 1,
            }),
        );
        let rendered: Vec<String> = issues
            .iter()
            .map(|issue| format!("{}: {}", issue.path.join("."), issue.message))
            .collect();
        assert!(
            rendered.contains(
                &"lspServers.demo.command: Command should not contain spaces. Use args array for arguments."
                    .to_owned()
            ),
            "{rendered:?}"
        );
        assert!(
            rendered.contains(
                &"lspServers.demo.transport: Invalid option: expected one of \"stdio\"|\"socket\""
                    .to_owned()
            ),
            "{rendered:?}"
        );
        assert!(
            rendered.contains(&"lspServers.demo: Unrecognized key: \"nope\"".to_owned()),
            "{rendered:?}"
        );

        let issues = validate_lsp_server_config(&path, &serde_json::json!({}));
        let rendered: Vec<String> = issues
            .iter()
            .map(|issue| format!("{}: {}", issue.path.join("."), issue.message))
            .collect();
        assert_eq!(
            rendered,
            [
                "lspServers.demo.command: Invalid input: expected string, received undefined",
                "lspServers.demo.extensionToLanguage: Invalid input: expected record, received undefined",
            ],
            "the two required fields, in schema order"
        );
    }

    /// The schema's space rule is applied to the RAW command: a `/`-prefixed
    /// path is exempt, and expansion happens later
    /// (`schemas.ts:713-725`).
    #[test]
    fn inline_lsp_command_space_rule_skips_absolute_paths() {
        let path = ["lspServers".to_owned(), "demo".to_owned()];
        for (command, rejected) in [("a b", true), ("/usr/local/bin/a b", false), ("srv", false)] {
            let issues = validate_lsp_server_config(
                &path,
                &serde_json::json!({
                    "command": command,
                    "extensionToLanguage": {".x": "x"},
                }),
            );
            assert_eq!(
                !issues.is_empty(),
                rejected,
                "{command}: {:?}",
                issues.iter().map(|i| i.message.clone()).collect::<Vec<_>>()
            );
        }
    }

    /// One case per field of `LspServerConfigSchema`, with zod's message. The
    /// two `unknown` fields (`initializationOptions`, `settings`) accept any
    /// value and are asserted to stay silent.
    #[test]
    fn inline_lsp_server_every_field_is_checked() {
        let path = ["lspServers".to_owned(), "demo".to_owned()];
        let base = serde_json::json!({
            "command": "srv",
            "extensionToLanguage": {".x": "x"},
        });
        let with = |key: &str, value: serde_json::Value| {
            let mut object = base.as_object().unwrap().clone();
            object.insert(key.to_owned(), value);
            serde_json::Value::Object(object)
        };
        for (value, expected) in [
            (
                with("args", serde_json::json!(7)),
                "lspServers.demo.args: Invalid input: expected array, received number",
            ),
            (
                with("args", serde_json::json!(["ok", 1])),
                "lspServers.demo.args.1: Invalid input: expected string, received number",
            ),
            (
                with(
                    "extensionToLanguage",
                    serde_json::json!({"ts": "typescript"}),
                ),
                "lspServers.demo.extensionToLanguage.ts: Invalid key in record",
            ),
            (
                with("env", serde_json::json!({"A": 1})),
                "lspServers.demo.env.A: Invalid input: expected string, received number",
            ),
            (
                with("workspaceFolder", serde_json::json!(1)),
                "lspServers.demo.workspaceFolder: Invalid input: expected string, received number",
            ),
            (
                with("startupTimeout", serde_json::json!(0)),
                "lspServers.demo.startupTimeout: Too small: expected number to be >0",
            ),
            (
                with("shutdownTimeout", serde_json::json!(-1)),
                "lspServers.demo.shutdownTimeout: Too small: expected number to be >0",
            ),
            (
                with("restartOnCrash", serde_json::json!("y")),
                "lspServers.demo.restartOnCrash: Invalid input: expected boolean, received string",
            ),
            (
                with("maxRestarts", serde_json::json!(-1)),
                "lspServers.demo.maxRestarts: Too small: expected number to be >=0",
            ),
            (
                with("maxRestarts", serde_json::json!(1.5)),
                "lspServers.demo.maxRestarts: Invalid input: expected int, received number",
            ),
            (
                with("transport", serde_json::json!("pipe")),
                "lspServers.demo.transport: Invalid option: expected one of \"stdio\"|\"socket\"",
            ),
        ] {
            let rendered: Vec<String> = validate_lsp_server_config(&path, &value)
                .iter()
                .map(|issue| format!("{}: {}", issue.path.join("."), issue.message))
                .collect();
            assert!(
                rendered.iter().any(|issue| issue.as_str() == expected),
                "{value}: {rendered:?}"
            );
        }
        for free_form in ["initializationOptions", "settings"] {
            let value = with(free_form, serde_json::json!({"anything": [1, true]}));
            assert!(
                validate_lsp_server_config(&path, &value).is_empty(),
                "{free_form} is z.unknown()"
            );
        }
        // `transport` defaults to `stdio`, so its absence is not an issue.
        assert!(validate_lsp_server_config(&path, &base).is_empty());
    }

    // -----------------------------------------------------------------------
    // W7: zod-equivalent manifest validation (`PluginManifestSchema`)
    // -----------------------------------------------------------------------

    /// Loads `{body}` as `plugin.json` and returns the error text, asserting it
    /// is a *schema* failure rather than a read/JSON failure.
    fn manifest_error(body: &str) -> String {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".claude-plugin")).unwrap();
        fs::write(
            root.path().join(".claude-plugin/plugin.json"),
            format!("{{{body}}}"),
        )
        .unwrap();
        let error = load(root.path()).unwrap_err().to_string();
        assert!(
            error.contains("has an invalid manifest file at"),
            "not a schema failure for {body}: {error}"
        );
        assert!(
            error.contains(".\n\nValidation errors: "),
            "legacy's error envelope is missing: {error}"
        );
        error
    }

    /// `PluginAuthorSchema` (`schemas.ts:251-266`) is a plain `z.object`, so
    /// legacy's parsed `author` carries only `name`/`email`/`url`; extra keys an
    /// author writes are silently dropped, exactly like unknown top-level
    /// manifest keys. Probe under bun against the real schema:
    /// `PluginAuthorSchema().safeParse({name:'Tester',email:'t@example.com',
    /// url:'https://e.x','x-extra':1,twitter:'@t'}).data` is
    /// `{name:'Tester',email:'t@example.com',url:'https://e.x'}`.
    #[test]
    fn author_is_parsed_with_the_known_fields_only() {
        let (_root, descriptor) = load_manifest_with(
            r#""name":"p","author":{"name":"Tester","email":"t@example.com","url":"https://example.com","x-extra":1,"twitter":"@tester"}"#,
        );
        assert_eq!(
            descriptor.author,
            Some(serde_json::json!({
                "name": "Tester",
                "email": "t@example.com",
                "url": "https://example.com",
            })),
            "unknown author keys must be stripped, not passed through"
        );
        // Optional members stay absent; legacy does not synthesize them.
        let (_root, descriptor) =
            load_manifest_with(r#""name":"p","author":{"name":"Tester","twitter":"@t"}"#);
        assert_eq!(
            descriptor.author,
            Some(serde_json::json!({"name": "Tester"}))
        );
        // No author at all stays `None` (the schema field is optional).
        let (_root, descriptor) = load_manifest_with(r#""name":"p""#);
        assert_eq!(descriptor.author, None);
    }

    #[test]
    fn manifest_required_fields_and_types_report_the_legacy_paths() {
        for (body, expected) in [
            (
                "",
                "name: Invalid input: expected string, received undefined",
            ),
            (
                r#""name":1"#,
                "name: Invalid input: expected string, received number",
            ),
            (
                r#""name":"p","author":{}"#,
                "author.name: Invalid input: expected string, received undefined",
            ),
            (
                r#""name":"p","author":{"name":""}"#,
                "author.name: Author name cannot be empty",
            ),
            (
                r#""name":"p","author":{"name":"n","email":1}"#,
                "author.email: Invalid input: expected string, received number",
            ),
            (
                r#""name":"p","channels":[{}]"#,
                "channels.0.server: Invalid input: expected string, received undefined",
            ),
            (
                r#""name":"p","channels":[{"server":"s","displayName":1}]"#,
                "channels.0.displayName: Invalid input: expected string, received number",
            ),
            (
                r#""name":"p","userConfig":{"k":{"type":"string"}}"#,
                "userConfig.k.title: Invalid input: expected string, received undefined",
            ),
            (
                r#""name":"p","settings":"x""#,
                "settings: Invalid input: expected record, received string",
            ),
            (
                r#""name":"p","keywords":[1]"#,
                "keywords.0: Invalid input: expected string, received number",
            ),
            (
                r#""name":"p","version":1"#,
                "version: Invalid input: expected string, received number",
            ),
        ] {
            let error = manifest_error(body);
            assert!(error.contains(expected), "{body}\n{error}");
        }

        // The whole document, not just a field, is typed by `z.object`.
        assert_eq!(
            validate_manifest_value(&serde_json::json!([]))[0].render(),
            "Invalid input: expected object, received array"
        );
    }

    #[test]
    fn manifest_name_and_homepage_follow_the_legacy_refinements() {
        let error = manifest_error(r#""name":"my plugin""#);
        assert!(
            error.contains(
                "name: Plugin name cannot contain spaces. Use kebab-case (e.g., \"my-plugin\")"
            ),
            "{error}"
        );
        let error = manifest_error(r#""name":"""#);
        assert!(
            error.contains("name: Plugin name cannot be empty"),
            "{error}"
        );
        let error = manifest_error(r#""name":"p","homepage":"not-a-url""#);
        assert!(error.contains("homepage: Invalid URL"), "{error}");

        // Legacy rejects only spaces — characters the *identifier* charset
        // rejects still load, which is why the manifest rule is separate.
        let (_root, descriptor) = load_manifest_with(r#""name":"scope:plugin""#);
        assert_eq!(descriptor.name, "scope:plugin");
        // A URL scheme without a host is what `URL.canParse` refuses.
        assert!(
            validate_manifest_value(&serde_json::json!({
                "name": "p",
                "homepage": "https://"
            }))
            .iter()
            .any(|issue| issue.render() == "homepage: Invalid URL")
        );
    }

    #[test]
    fn manifest_enums_and_positive_numbers_are_rejected() {
        let error = manifest_error(
            r#""name":"p","userConfig":{"k":{"type":"float","title":"t","description":"d"}}"#,
        );
        assert!(
            error.contains(
                "userConfig.k.type: Invalid option: expected one of \"string\"|\"number\"|\"boolean\"|\"directory\"|\"file\""
            ),
            "{error}"
        );

        // Inside a union a bad enum aborts its branch, so the union reports
        // `Invalid input`; a check failure in the surviving branch keeps its path.
        let error = manifest_error(
            r#""name":"p","hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"c","shell":"zsh"}]}]}"#,
        );
        assert!(error.contains("hooks: Invalid input"), "{error}");
        let error = manifest_error(
            r#""name":"p","hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"c","timeout":0}]}]}"#,
        );
        assert!(
            error.contains(
                "hooks.PreToolUse.0.hooks.0.timeout: Too small: expected number to be >0"
            ),
            "{error}"
        );
        let error = manifest_error(
            r#""name":"p","mcpServers":{"a":{"type":"http","url":"u","oauth":{"callbackPort":0}}}"#,
        );
        assert!(
            error.contains("mcpServers.a.oauth.callbackPort: Too small: expected number to be >0"),
            "{error}"
        );
        let error = manifest_error(
            r#""name":"p","mcpServers":{"a":{"type":"http","url":"u","oauth":{"authServerMetadataUrl":"http://x"}}}"#,
        );
        assert!(
            error.contains("authServerMetadataUrl must use https://"),
            "{error}"
        );
    }

    #[test]
    fn manifest_unknown_keys_are_stripped_where_legacy_strips_them() {
        // Top-level `z.object`: unknown keys are stripped, and `permissions`
        // stays display-only.
        let (_root, descriptor) =
            load_manifest_with(r#""name":"p","stray":1,"permissions":["read"]"#);
        assert_eq!(descriptor.name, "p");

        // `channels` entries are `strictObject`.
        let error = manifest_error(r#""name":"p","channels":[{"server":"s","zz":1}]"#);
        assert!(
            error.contains("channels.0: Unrecognized key: \"zz\""),
            "{error}"
        );
        let error = manifest_error(r#""name":"p","channels":[{"server":"s","a":1,"b":2}]"#);
        assert!(
            error.contains("channels.0: Unrecognized keys: \"a\", \"b\""),
            "{error}"
        );

        // `userConfig` options are `strictObject` too.
        let error = manifest_error(
            r#""name":"p","userConfig":{"k":{"type":"string","title":"t","description":"d","nope":1}}"#,
        );
        assert!(
            error.contains("userConfig.k: Unrecognized key: \"nope\""),
            "{error}"
        );

        // An MCP server config is a plain `z.object`: its unknown keys vanish.
        let (_root, descriptor) =
            load_manifest_with(r#""name":"p","mcpServers":{"a":{"command":"x","zz":1}}"#);
        assert!(descriptor.components.iter().any(|c| c.kind == "mcp"));
    }

    #[test]
    fn manifest_hook_events_and_commands_match_hooks_schema() {
        // Any hard failure inside the union collapses to `Invalid input` at the
        // field, exactly like zod's `invalid_union`.
        for body in [
            r#""name":"p","hooks":{"NotAnEvent":[]}"#,
            r#""name":"p","hooks":{"PreToolUse":[{"matcher":1,"hooks":[]}]}"#,
            r#""name":"p","hooks":{"PreToolUse":[{"hooks":[{"type":"command"}]}]}"#,
            r#""name":"p","hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"c","shell":"zsh"}]}]}"#,
        ] {
            let error = manifest_error(body);
            assert!(error.contains("hooks: Invalid input"), "{body}\n{error}");
        }
        // A lone soft failing branch keeps its own path.
        let error = manifest_error(
            r#""name":"p","hooks":{"PreToolUse":[{"hooks":[{"type":"http","url":"nope"}]}]}"#,
        );
        assert!(
            error.contains("hooks.PreToolUse.0.hooks.0.url: Invalid URL"),
            "{error}"
        );

        let (_root, descriptor) = load_manifest_with(
            r#""name":"p","hooks":{"PreToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"echo hi","timeout":2}]},{"hooks":[{"type":"prompt","prompt":"verify"}]}]}"#,
        );
        assert!(descriptor.components.iter().any(|c| c.kind == "hooks"));
    }

    #[test]
    fn manifest_command_metadata_keeps_the_source_or_content_refine() {
        let error = manifest_error(r#""name":"p","commands":{"a":{}}"#);
        assert!(
            error.contains(
                "commands.a: Command must have either \"source\" (file path) or \"content\" (inline markdown), but not both"
            ),
            "{error}"
        );
        // The refine tests truthiness, not presence: a lone empty `content` is
        // falsy, so it fails exactly like an absent one.
        let error = manifest_error(r#""name":"p","commands":{"a":{"content":""}}"#);
        assert!(
            error.contains("commands.a: Command must have either"),
            "{error}"
        );
        // …and an empty `content` beside a truthy `source` is accepted.
        let (_root, descriptor) =
            load_manifest_with(r#""name":"p","commands":{"a":{"source":"./a.md","content":""}}"#);
        assert!(descriptor.components.iter().any(|c| c.kind == "commands"));
    }

    #[test]
    fn manifest_dependencies_follow_dependency_ref_schema() {
        let error = manifest_error(r#""name":"p","dependencies":["@bad"]"#);
        assert!(error.contains("dependencies.0: Invalid input"), "{error}");
        let error = manifest_error(r#""name":"p","dependencies":[{"marketplace":"m"}]"#);
        assert!(error.contains("dependencies.0: Invalid input"), "{error}");
        let error = manifest_error(r#""name":"p","dependencies":"dep""#);
        assert!(
            error.contains("dependencies: Invalid input: expected array, received string"),
            "{error}"
        );
    }

    #[test]
    fn strict_validation_flags_unknown_top_level_keys_for_plugin_validate() {
        let value = serde_json::json!({"name": "p", "stray": 1, "permissions": ["read"]});
        assert!(validate_manifest_value(&value).is_empty());
        let issues = validate_manifest_value_strict(&value);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(
            issues[0].render(),
            "Unrecognized keys: \"stray\", \"permissions\""
        );
    }

    #[test]
    fn a_full_manifest_parses_with_legacy_defaults_applied() {
        let body = r#"
            "name":"everything","version":"1.2.3","description":"Everything",
            "author":{"name":"Tester","email":"t@example.com","url":"https://example.com"},
            "homepage":"https://example.com/plugin","repository":"https://example.com/repo",
            "license":"MIT","keywords":["a","b"],
            "dependencies":["dep","other@tools@^2.0",{"name":"solo","marketplace":"tools"}],
            "hooks":{"PreToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"echo hi"}]}]},
            "commands":{"./about":{"source":"./about.md","description":"About"}},
            "agents":["./agents/reviewer.md"],"skills":["./skills/audit"],
            "outputStyles":["./styles"],
            "mcpServers":{"local":{"command":"run"},"remote":{"type":"http","url":"https://example.test/mcp"}},
            "lspServers":{"demo":{"command":"ts-ls","extensionToLanguage":{".ts":"typescript"}}},
            "settings":{"agent":"everything-agent"},
            "userConfig":{"TOKEN":{"type":"string","title":"Token","description":"token","required":true,"default":"x"}}
        "#;
        let (_root, descriptor) =
            load_manifest_with_paths(body, &["agents/reviewer.md", "skills/audit/", "styles/"]);

        assert_eq!(descriptor.name, "everything");
        assert_eq!(descriptor.version.as_deref(), Some("1.2.3"));
        assert_eq!(
            descriptor.metadata.homepage.as_deref(),
            Some("https://example.com/plugin")
        );
        assert_eq!(descriptor.metadata.keywords, ["a", "b"]);
        assert_eq!(
            descriptor
                .author
                .as_ref()
                .and_then(|author| author.get("name"))
                .and_then(Value::as_str),
            Some("Tester")
        );
        // `DependencyRefSchema`'s transform: `@^range` stripped, object form
        // folded to `name@marketplace`.
        assert_eq!(
            descriptor
                .dependencies
                .iter()
                .map(|dependency| dependency.name.as_str())
                .collect::<Vec<_>>(),
            ["dep", "other@tools", "solo@tools"]
        );
        assert_eq!(
            descriptor.settings,
            Some(serde_json::json!({"agent": "everything-agent"}))
        );
        assert_eq!(
            descriptor
                .user_config
                .as_ref()
                .and_then(|config| config.get("TOKEN")),
            Some(&serde_json::json!({
                "type": "string",
                "title": "Token",
                "description": "token",
                "required": true,
                "default": "x",
            }))
        );

        let kinds = descriptor
            .components
            .iter()
            .map(|component| component.kind.as_str())
            .collect::<BTreeSet<_>>();
        for kind in [
            "commands",
            "agents",
            "skills",
            "outputStyles",
            "hooks",
            "mcp",
            "lsp",
        ] {
            assert!(kinds.contains(kind), "missing {kind}: {kinds:?}");
        }

        // `McpStdioServerConfigSchema.args` defaults to `[]`.
        let servers = load_plugin_mcp_servers(&descriptor).unwrap();
        let local = servers
            .iter()
            .find_map(|entry| match entry {
                crate::mcp::McpServerEntry::Stdio(config) if config.name.ends_with(":local") => {
                    Some(config)
                }
                _ => None,
            })
            .expect("stdio server parsed");
        assert!(local.transport.args.is_empty());
    }

    // -----------------------------------------------------------------------
    // R1166: parseMarketplaceInput
    // -----------------------------------------------------------------------

    #[test]
    fn marketplace_input_parses_git_ssh_before_urls() {
        for (input, url, reference) in [
            (
                "git@github.com:owner/repo.git",
                "git@github.com:owner/repo.git",
                None,
            ),
            (
                "org-123456@github.com:owner/repo.git#v2",
                "org-123456@github.com:owner/repo.git",
                Some("v2"),
            ),
            (
                "deploy@gitlab.com:group/project.git#main",
                "deploy@gitlab.com:group/project.git",
                Some("main"),
            ),
            (
                "user@192.168.10.123:path/to/repo",
                "user@192.168.10.123:path/to/repo",
                None,
            ),
        ] {
            assert_eq!(
                parse_marketplace_input(input),
                Some(MarketplaceInput::Source(MarketplaceSourceInput::Git {
                    url: url.to_owned(),
                    git_ref: reference.map(str::to_owned),
                })),
                "{input}"
            );
        }
        // A URL is never mistaken for the SSH shape (its first `:` has no `@`).
        assert!(matches!(
            parse_marketplace_input("https://example.com/marketplace.json"),
            Some(MarketplaceInput::Source(MarketplaceSourceInput::Url { .. }))
        ));
    }

    #[test]
    fn marketplace_input_urls_route_clone_forms_to_git() {
        // Explicit .git and Azure DevOps `/_git/` clone (`:77-89`). The ref is
        // kept on the git arm.
        for (input, url, reference) in [
            (
                "https://github.com/owner/repo.git#v1",
                "https://github.com/owner/repo.git",
                Some("v1"),
            ),
            (
                "https://dev.azure.com/org/proj/_git/repo",
                "https://dev.azure.com/org/proj/_git/repo",
                None,
            ),
            (
                "https://github.com/owner/repo/tree/main#dev",
                "https://github.com/owner/repo/tree/main.git",
                Some("dev"),
            ),
        ] {
            assert_eq!(
                parse_marketplace_input(input),
                Some(MarketplaceInput::Source(MarketplaceSourceInput::Git {
                    url: url.to_owned(),
                    git_ref: reference.map(str::to_owned),
                })),
                "{input}"
            );
        }
        // A non-git HTTP source is fetched as JSON; the fragment is dropped.
        assert_eq!(
            parse_marketplace_input("https://example.com/marketplace.json#ignored"),
            Some(MarketplaceInput::Source(MarketplaceSourceInput::Url {
                url: "https://example.com/marketplace.json".to_owned(),
            }))
        );
        // Lookalike hosts stay URLs.
        assert_eq!(
            parse_marketplace_input("https://github.com.evil.test/owner/repo"),
            Some(MarketplaceInput::Source(MarketplaceSourceInput::Url {
                url: "https://github.com.evil.test/owner/repo".to_owned(),
            }))
        );
    }

    #[test]
    fn marketplace_input_handles_github_shorthand_and_null_forms() {
        assert_eq!(
            parse_marketplace_input("owner/repo"),
            Some(MarketplaceInput::Source(MarketplaceSourceInput::Github {
                repo: "owner/repo".to_owned(),
                git_ref: None,
            }))
        );
        for (input, repo, reference) in [
            ("owner/repo#v1", "owner/repo", Some("v1")),
            ("owner/repo@v1", "owner/repo", Some("v1")),
            ("owner/repo#feature/x", "owner/repo", Some("feature/x")),
        ] {
            assert_eq!(
                parse_marketplace_input(input),
                Some(MarketplaceInput::Source(MarketplaceSourceInput::Github {
                    repo: repo.to_owned(),
                    git_ref: reference.map(str::to_owned),
                })),
                "{input}"
            );
        }
        // `null` cases: no slash, leading @, and colon-bearing non-URLs.
        assert_eq!(parse_marketplace_input("just-a-name"), None);
        assert_eq!(parse_marketplace_input("@scope/pkg"), None);
        assert_eq!(parse_marketplace_input("npm:package"), None);
        // A trailing separator is not a ref (the `(.+)` group needs a char).
        assert_eq!(
            parse_marketplace_input("owner/repo#"),
            Some(MarketplaceInput::Source(MarketplaceSourceInput::Github {
                repo: "owner/repo#".to_owned(),
                git_ref: None,
            }))
        );
    }

    #[test]
    fn marketplace_input_stats_local_paths_like_the_legacy_resolver() {
        let root = tempfile::tempdir().unwrap();
        let marketplace = root.path().join("marketplace.json");
        fs::write(&marketplace, "{}").unwrap();
        let directory = root.path().join("plugins");
        fs::create_dir_all(&directory).unwrap();
        let text = root.path().join("notes.txt");
        fs::write(&text, "nope").unwrap();

        assert_eq!(
            parse_marketplace_input(&marketplace.to_string_lossy()),
            Some(MarketplaceInput::Source(MarketplaceSourceInput::File {
                path: resolve_lexical(&marketplace),
            }))
        );
        assert_eq!(
            parse_marketplace_input(&directory.to_string_lossy()),
            Some(MarketplaceInput::Source(
                MarketplaceSourceInput::Directory {
                    path: resolve_lexical(&directory),
                }
            ))
        );
        let error = parse_marketplace_input(&text.to_string_lossy()).unwrap();
        let MarketplaceInput::Error(message) = error else {
            panic!("a non-JSON file is an error result: {error:?}");
        };
        assert!(message.contains("must point to a .json file"), "{message}");

        let missing = root.path().join("missing");
        let error = parse_marketplace_input(&missing.to_string_lossy()).unwrap();
        let MarketplaceInput::Error(message) = error else {
            panic!("a missing path is an error result: {error:?}");
        };
        assert!(message.starts_with("Path does not exist: "), "{message}");

        // Windows-only local spellings are recognized (this port is win32-only).
        assert!(matches!(
            parse_marketplace_input(".\\relative-dir"),
            Some(MarketplaceInput::Error(_)) | Some(MarketplaceInput::Source(_))
        ));
    }

    // -----------------------------------------------------------------------
    // R1167: pluginVersioning path helpers
    // -----------------------------------------------------------------------

    #[test]
    fn version_path_helpers_match_the_legacy_string_rule() {
        assert_eq!(
            get_version_from_path(Path::new("/home/u/.doge/plugins/cache/tools/demo/1.2.3")),
            Some("1.2.3".to_owned())
        );
        assert_eq!(
            get_version_from_path(Path::new("/x/plugins/cache/m/p//2.0.0/")),
            Some("2.0.0".to_owned()),
            "empty string components are filtered"
        );
        assert_eq!(
            get_version_from_path(Path::new("/x/plugins/other/cache/m/p/1.0.0")),
            None,
            "`cache` must follow `plugins` directly"
        );
        assert_eq!(
            get_version_from_path(Path::new("/x/plugins/cache/m/p")),
            None,
            "a version needs three components after cache"
        );
        assert_eq!(
            get_version_from_path(Path::new("/x/plugins/cache/m/p/")),
            None
        );
        assert!(is_versioned_path(Path::new("/x/plugins/cache/m/p/3.0.0")));
        assert!(!is_versioned_path(Path::new("/x/plugins/cache/m/p")));
        // Verbatim `split('/')`: backslash spellings find no `plugins/cache`
        // pair, exactly as the TypeScript returns null on Windows.
        assert_eq!(
            get_version_from_path(Path::new(r"C:\Users\u\.doge\plugins\cache\m\p\1.0.0")),
            None
        );
    }

    // -----------------------------------------------------------------------
    // R1168: MCPB bundle CRC-32 verification
    // -----------------------------------------------------------------------

    #[test]
    fn crc32_matches_the_standard_vector() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_ieee(b""), 0);
        assert_eq!(fixture_crc32(b"123456789"), crc32_ieee(b"123456789"));
    }

    #[test]
    fn mcpb_bundle_rejects_a_payload_with_a_bad_crc() {
        let manifest = mcpb_manifest("crc", r#"{"command":"node","args":["server.js"]}"#, "");
        let mut archive = zip_bundle(&[("manifest.json", manifest.clone().into_bytes(), false)]);
        // Stored entry: flipping one payload byte keeps decodable length and
        // JSON shape, so only the CRC check can catch the corruption.
        let start = archive
            .windows(manifest.len())
            .position(|window| window == manifest.as_bytes())
            .expect("stored manifest payload");
        archive[start] ^= 0x01;
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("bundle.mcpb"), &archive).unwrap();
        let error = load_mcpb_bundle(root.path(), "bundle.mcpb", None)
            .expect_err("a corrupted payload must fail");
        assert!(
            error.to_string().contains("CRC-32"),
            "expected a CRC-32 failure, got: {error}"
        );

        // And the intact bundle still loads: the fixture writer now emits the
        // real checksum, so this is the matching positive control.
        let archive = zip_bundle(&[("manifest.json", manifest.into_bytes(), false)]);
        fs::write(root.path().join("bundle.mcpb"), &archive).unwrap();
        assert!(load_mcpb_bundle(root.path(), "bundle.mcpb", None).is_ok());
    }

    // -----------------------------------------------------------------------
    // R1169: a missing manifest hook path is skipped, not fatal
    // -----------------------------------------------------------------------

    #[test]
    fn missing_manifest_hook_paths_are_skipped_not_fatal() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".claude-plugin")).unwrap();
        fs::create_dir_all(root.path().join("hooks")).unwrap();
        fs::write(
            root.path().join(".claude-plugin/plugin.json"),
            r#"{"name":"stale","hooks":["./hooks/missing.json","./hooks/extra.json"]}"#,
        )
        .unwrap();
        fs::write(
            root.path().join("hooks/extra.json"),
            r#"{"PreToolUse":[{"hooks":[{"type":"command","command":"echo present"}]}]}"#,
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let hooks = load_plugin_hooks(&plugin).expect("a stale path is not a load failure");
        assert_eq!(
            hooks
                .commands_for(crate::hooks::HookEvent::PreToolUse)
                .len(),
            1,
            "the present file still contributes"
        );

        // The single-string form takes the same rule.
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".claude-plugin")).unwrap();
        fs::write(
            root.path().join(".claude-plugin/plugin.json"),
            r#"{"name":"stale2","hooks":"./hooks/missing.json"}"#,
        )
        .unwrap();
        let plugin = load(root.path()).unwrap();
        let hooks = load_plugin_hooks(&plugin).expect("a missing sole source is skipped");
        assert!(
            hooks
                .commands_for(crate::hooks::HookEvent::PreToolUse)
                .is_empty()
        );
    }

    // -----------------------------------------------------------------------
    // R1170: policy and delisting entry points
    // -----------------------------------------------------------------------

    #[test]
    fn policy_helpers_match_managed_settings_rules() {
        let policy = serde_json::json!({
            "enabledPlugins": {
                "blocked@tools": false,
                "allowed@tools": true,
                "bare": false,
                "array@tools": ["owner/repo"],
                "numeric@tools": 0
            }
        });
        assert!(is_plugin_blocked_by_policy(Some(&policy), "blocked@tools"));
        // `=== false` only: the policy check does not require an `@`.
        assert!(is_plugin_blocked_by_policy(Some(&policy), "bare"));
        assert!(!is_plugin_blocked_by_policy(Some(&policy), "allowed@tools"));
        assert!(!is_plugin_blocked_by_policy(Some(&policy), "array@tools"));
        assert!(!is_plugin_blocked_by_policy(Some(&policy), "numeric@tools"));
        assert!(!is_plugin_blocked_by_policy(Some(&policy), "missing@tools"));
        assert!(!is_plugin_blocked_by_policy(None, "blocked@tools"));

        // getManagedPluginNames: boolean entries with `@` only, names not ids.
        assert_eq!(
            managed_plugin_names(Some(&policy)),
            Some(BTreeSet::from(["allowed".to_owned(), "blocked".to_owned()]))
        );
        assert_eq!(managed_plugin_names(None), None);
        assert_eq!(
            managed_plugin_names(Some(&serde_json::json!({"enabledPlugins": {}}))),
            None
        );
        assert_eq!(
            managed_plugin_names(Some(&serde_json::json!({"enabledPlugins": {
                "no-at": true
            }}))),
            None
        );
    }

    #[test]
    fn delisted_detection_names_only_absent_marketplace_members() {
        let manifest = MarketplaceManifest {
            name: "tools".to_owned(),
            owner: None,
            plugins: vec![MarketplacePlugin {
                name: "kept".to_owned(),
                source: Value::String("./kept".to_owned()),
                description: None,
                version: None,
                category: None,
                tags: Vec::new(),
                strict: false,
                dependencies: Vec::new(),
            }],
            force_remove_deleted_plugins: true,
            plugin_root: None,
            description: None,
            allow_cross_marketplace_dependencies_on: Vec::new(),
            root: PathBuf::from("."),
            manifest_path: PathBuf::from("marketplace.json"),
        };
        let installed = InstalledPlugins {
            plugins: BTreeMap::from([
                ("kept@tools".to_owned(), Vec::new()),
                ("gone@tools".to_owned(), Vec::new()),
                ("kept@other".to_owned(), Vec::new()),
                ("other@other".to_owned(), Vec::new()),
            ]),
        };
        assert_eq!(
            detect_delisted_plugins(&installed, &manifest, "tools"),
            vec!["gone@tools".to_owned()]
        );
    }

    // -----------------------------------------------------------------------
    // R1171: git availability memo
    // -----------------------------------------------------------------------

    #[test]
    fn git_availability_is_memoized_and_can_be_forced_unavailable() {
        clear_git_availability_cache();
        let probed = command_on_path("git");
        assert_eq!(check_git_available(), probed, "first call probes PATH");
        // A process-visible `git` on PATH makes the positive arm meaningful;
        // the negative arm is forced and must win over the probe.
        mark_git_unavailable();
        assert!(!check_git_available(), "markGitUnavailable short-circuits");
        clear_git_availability_cache();
        assert_eq!(
            check_git_available(),
            probed,
            "clearing re-probes instead of keeping the forced value"
        );
        clear_git_availability_cache();
    }

    // -----------------------------------------------------------------------
    // R1172: lspRecommendation inline extraction
    // -----------------------------------------------------------------------

    #[test]
    fn lsp_recommendation_reads_only_inline_server_records() {
        let inline = serde_json::json!({
            "typescript": {
                "command": "typescript-language-server",
                "extensionToLanguage": {".TS": "typescript", ".tsx": "typescriptreact"}
            }
        });
        let info = extract_lsp_info_from_manifest(Some(&inline)).expect("inline record");
        assert_eq!(info.command, "typescript-language-server");
        assert_eq!(
            info.extensions,
            BTreeSet::from([".ts".to_owned(), ".tsx".to_owned()]),
            "extensions are lowercased"
        );

        // Separate `.lsp.json` paths are not readable before install.
        assert_eq!(
            extract_lsp_info_from_manifest(Some(&serde_json::json!("./.lsp.json"))),
            None
        );
        // Array form: string entries skipped, first usable object wins.
        let array = serde_json::json!([
            "./.lsp.json",
            {"first": {"command": "first-cmd", "extensionToLanguage": {".a": "a"}}},
            {"second": {"command": "second-cmd", "extensionToLanguage": {".b": "b"}}}
        ]);
        let info = extract_lsp_info_from_manifest(Some(&array)).expect("array record");
        assert_eq!(info.command, "first-cmd");
        assert_eq!(info.extensions, BTreeSet::from([".a".to_owned()]));

        // Both halves are required.
        assert_eq!(
            extract_lsp_info_from_manifest(Some(&serde_json::json!({
                "a": {"command": "c"}
            }))),
            None
        );
        assert_eq!(
            extract_lsp_info_from_manifest(Some(&serde_json::json!({
                "a": {"extensionToLanguage": {".x": "x"}}
            }))),
            None
        );
        assert_eq!(extract_lsp_info_from_manifest(None), None);
    }

    // -----------------------------------------------------------------------
    // R1171: fetchTelemetry / performStartupChecks / headless install
    // -----------------------------------------------------------------------

    #[test]
    fn plugin_fetch_telemetry_buckets_hosts_and_classifies_errors() {
        assert_eq!(
            plugin_fetch_host("https://github.com/anthropics/claude-plugins-official"),
            "github.com"
        );
        assert_eq!(
            plugin_fetch_host("https://GitLab.com/owner/repo"),
            "gitlab.com",
            "hosts are compared lowercased"
        );
        assert_eq!(
            plugin_fetch_host("git@github.com:anthropics/claude-plugins-official.git"),
            "github.com",
            "scp-style specs take the host before the colon"
        );
        assert_eq!(
            plugin_fetch_host("ssh://git@github.com/owner/repo"),
            "github.com",
            "userinfo and scheme do not leak into the bucket"
        );
        assert_eq!(
            plugin_fetch_host("https://git.mycorp.internal/owner/repo"),
            "other",
            "a parseable private host is not reported by name"
        );
        assert_eq!(plugin_fetch_host("./plugins/demo"), "unknown");
        assert_eq!(plugin_fetch_host(""), "unknown");
        assert_eq!(
            plugin_fetch_host("file:///tmp/demo"),
            "other",
            "file URL has an empty hostname, which is not allowlisted"
        );

        assert!(plugin_fetch_is_official_repo(
            "https://github.com/anthropics/claude-plugins-official"
        ));
        assert!(plugin_fetch_is_official_repo(
            "git@github.com:anthropics/claude-plugins-official.git"
        ));
        assert!(!plugin_fetch_is_official_repo(
            "https://github.com/other/plugins"
        ));

        let event = plugin_fetch_event(
            PluginFetchSource::MarketplaceClone,
            Some("https://github.com/anthropics/claude-plugins-official"),
            PluginFetchOutcome::Success,
            12.6,
            None,
        );
        assert_eq!(event["source"], "marketplace_clone");
        assert_eq!(event["host"], "github.com");
        assert_eq!(event["is_official"], true);
        assert_eq!(event["outcome"], "success");
        assert_eq!(event["duration_ms"], 13, "Math.round");
        assert!(
            event.get("error_kind").is_none(),
            "absent error_kind omitted"
        );

        let event = plugin_fetch_event(
            PluginFetchSource::PluginClone,
            None,
            PluginFetchOutcome::Failure,
            3.2,
            Some(classify_plugin_fetch_error("fatal: operation timed out")),
        );
        assert_eq!(event["host"], "unknown");
        assert_eq!(event["is_official"], false);
        assert_eq!(event["error_kind"], "timeout");

        // DNS is checked before timeout because gitClone rewrites DNS errors
        // to include the word "timeout".
        assert_eq!(
            classify_plugin_fetch_error("Could not resolve host: git.mycorp.internal (timeout)"),
            "dns_or_refused"
        );
        assert_eq!(
            classify_plugin_fetch_error("getaddrinfo ENOTFOUND github.com"),
            "dns_or_refused"
        );
        assert_eq!(classify_plugin_fetch_error("fatal: timed out"), "timeout");
        assert_eq!(
            classify_plugin_fetch_error("fatal: Connection reset by peer"),
            "conn_reset"
        );
        assert_eq!(classify_plugin_fetch_error("HTTP 403 Forbidden"), "auth");
        assert_eq!(
            classify_plugin_fetch_error("ERROR: Repository not found"),
            "not_found"
        );
        assert_eq!(
            classify_plugin_fetch_error(
                "SSL certificate problem: unable to get local issuer certificate"
            ),
            "tls"
        );
        assert_eq!(
            classify_plugin_fetch_error("Invalid response format"),
            "invalid_schema"
        );
        assert_eq!(classify_plugin_fetch_error("something else"), "other");
    }

    #[test]
    fn startup_checks_gate_on_trust_and_a_changed_seed_registration() {
        assert_eq!(
            plan_startup_plugin_checks(false, true, false),
            StartupPluginPlan::default(),
            "an untrusted directory installs nothing and clears nothing"
        );

        let plan = plan_startup_plugin_checks(true, false, false);
        assert!(plan.install_in_background);
        assert!(!plan.clear_caches);
        assert!(!plan.mark_needs_refresh);

        let plan = plan_startup_plugin_checks(true, true, false);
        assert!(plan.install_in_background);
        assert!(plan.clear_caches);
        assert!(plan.mark_needs_refresh, "the refresh signal is raised once");

        let plan = plan_startup_plugin_checks(true, true, true);
        assert!(plan.clear_caches);
        assert!(
            !plan.mark_needs_refresh,
            "the AppState updater returns prev unchanged when already set"
        );
    }

    #[test]
    fn headless_install_decision_tracks_each_changed_source() {
        assert_eq!(
            headless_install_outcome(false, 0, 0, 0, 0),
            HeadlessInstallOutcome::default(),
            "nothing declared, installed or delisted is a no-op"
        );

        let outcome = headless_install_outcome(false, 2, 1, 1, 0);
        assert!(outcome.plugins_changed);
        assert!(outcome.clear_marketplaces_cache);
        assert!(outcome.clear_plugin_cache);
        assert_eq!(outcome.metrics.marketplaces_installed, 2);
        assert_eq!(outcome.metrics.delisted_count, 0);

        let outcome = headless_install_outcome(false, 0, 0, 0, 3);
        assert!(outcome.plugins_changed, "delisting alone changes state");
        assert!(!outcome.clear_marketplaces_cache);
        assert!(outcome.clear_plugin_cache);
        assert_eq!(outcome.metrics.delisted_count, 3);

        let outcome = headless_install_outcome(true, 0, 0, 0, 0);
        assert!(outcome.plugins_changed);
        assert!(
            outcome.clear_marketplaces_cache,
            "seed registration clears both"
        );
        assert!(outcome.clear_plugin_cache);
        assert_eq!(outcome.metrics, HeadlessInstallMetrics::default());

        let failed = headless_install_error_outcome(HeadlessInstallMetrics {
            marketplaces_installed: 4,
            delisted_count: 1,
        });
        assert!(!failed.plugins_changed, "the catch arm reports false");
        assert!(!failed.clear_plugin_cache);
        assert_eq!(failed.metrics.marketplaces_installed, 4, "metrics survive");
    }

    // -----------------------------------------------------------------------
    // R1170: delisting enforcement across marketplaces
    // -----------------------------------------------------------------------

    fn install_entry(scope: PluginScope) -> PluginInstallationEntry {
        PluginInstallationEntry {
            scope,
            project_path: None,
            install_path: PathBuf::from("/plugins/cache/tools/gone/1.0.0"),
            version: Some("1.0.0".into()),
            installed_at: None,
            last_updated: None,
            git_commit_sha: None,
        }
    }

    fn manifest_with(force_remove: bool, names: &[&str]) -> MarketplaceManifest {
        MarketplaceManifest {
            name: "tools".into(),
            owner: None,
            plugins: names
                .iter()
                .map(|name| MarketplacePlugin {
                    name: (*name).into(),
                    source: serde_json::json!("./plugins/demo"),
                    description: None,
                    version: None,
                    category: None,
                    tags: Vec::new(),
                    strict: false,
                    dependencies: Vec::new(),
                })
                .collect(),
            force_remove_deleted_plugins: force_remove,
            plugin_root: None,
            description: None,
            allow_cross_marketplace_dependencies_on: Vec::new(),
            root: PathBuf::from("/marketplaces/tools"),
            manifest_path: PathBuf::from("/marketplaces/tools/marketplace.json"),
        }
    }

    #[test]
    fn delisted_actions_skip_flagged_managed_and_non_purging_marketplaces() {
        let installed = InstalledPlugins {
            plugins: BTreeMap::from([
                (
                    "gone@tools".to_owned(),
                    vec![
                        install_entry(PluginScope::User),
                        install_entry(PluginScope::Local),
                    ],
                ),
                (
                    "managed@tools".to_owned(),
                    vec![install_entry(PluginScope::Managed)],
                ),
                (
                    "flagged@tools".to_owned(),
                    vec![install_entry(PluginScope::User)],
                ),
                (
                    "kept@tools".to_owned(),
                    vec![install_entry(PluginScope::User)],
                ),
                (
                    "other@other".to_owned(),
                    vec![install_entry(PluginScope::User)],
                ),
            ]),
        };
        let marketplaces = vec![
            ("tools".to_owned(), manifest_with(true, &["kept"])),
            ("other".to_owned(), manifest_with(false, &["kept"])),
        ];
        let flagged = BTreeSet::from(["flagged@tools".to_owned()]);

        assert_eq!(
            plan_delisted_plugin_uninstalls(&installed, &marketplaces, &flagged),
            vec![DelistedPluginAction {
                plugin_id: "gone@tools".to_owned(),
                scopes: vec![PluginScope::User, PluginScope::Local],
            }],
            "flagged, managed-only and non-purging marketplaces are all skipped"
        );

        assert!(
            plan_delisted_plugin_uninstalls(
                &installed,
                &[("other".to_owned(), manifest_with(false, &["kept"]))],
                &BTreeSet::new(),
            )
            .is_empty(),
            "forceRemoveDeletedPlugins gates the whole marketplace"
        );
    }

    // -----------------------------------------------------------------------
    // R1172: lspRecommendation matching, filtering and ordering
    // -----------------------------------------------------------------------

    fn lsp_candidate(
        plugin_id: &str,
        marketplace: &str,
        extensions: &[&str],
        command: &str,
    ) -> LspRecommendationCandidate {
        LspRecommendationCandidate {
            plugin_id: plugin_id.into(),
            plugin_name: plugin_id.split('@').next().unwrap_or(plugin_id).into(),
            marketplace_name: marketplace.into(),
            description: Some(format!("{plugin_id} description")),
            extensions: extensions.iter().map(|ext| (*ext).to_owned()).collect(),
            command: command.into(),
        }
    }

    #[test]
    fn lsp_recommendations_filter_and_put_official_marketplaces_first() {
        let candidates = vec![
            lsp_candidate(
                "ts@claude-plugins-official",
                "claude-plugins-official",
                &[".ts", ".tsx"],
                "typescript-language-server",
            ),
            lsp_candidate("ts-community@tools", "tools", &[".ts"], "tsserver"),
            lsp_candidate(
                "installed@tools",
                "tools",
                &[".ts"],
                "typescript-language-server",
            ),
            lsp_candidate(
                "never@tools",
                "tools",
                &[".ts"],
                "typescript-language-server",
            ),
            lsp_candidate("nobin@tools", "tools", &[".ts"], "missing-ls"),
            lsp_candidate("py@tools", "tools", &[".py"], "pyright"),
        ];
        let installed = InstalledPlugins {
            plugins: BTreeMap::from([(
                "installed@tools".to_owned(),
                vec![install_entry(PluginScope::User)],
            )]),
        };
        let never = vec!["never@tools".to_owned()];
        let binary_installed = |command: &str| command != "missing-ls";

        let recommendations = lsp_recommendations_for_file(
            "src/App.TS",
            &candidates,
            &installed,
            &never,
            false,
            0,
            binary_installed,
        );
        let ids = recommendations
            .iter()
            .map(|recommendation| recommendation.plugin_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec!["ts@claude-plugins-official", "ts-community@tools"],
            "official first, then input order; installed, never and missing binaries drop"
        );
        assert!(recommendations[0].is_official);
        assert!(!recommendations[1].is_official);
        assert_eq!(
            recommendations[0].extensions,
            vec![".ts".to_owned(), ".tsx".to_owned()]
        );
        assert_eq!(
            recommendations[0].description.as_deref(),
            Some("ts@claude-plugins-official description")
        );

        assert!(
            lsp_recommendations_for_file(
                "src/App.TS",
                &candidates,
                &installed,
                &never,
                true,
                0,
                binary_installed,
            )
            .is_empty(),
            "an explicit disable wins"
        );
        assert!(
            lsp_recommendations_for_file(
                "src/App.TS",
                &candidates,
                &installed,
                &never,
                false,
                MAX_IGNORED_LSP_RECOMMENDATIONS,
                binary_installed,
            )
            .is_empty(),
            "the ignored-count threshold disables recommendations"
        );
        assert!(
            lsp_recommendations_for_file(
                "Makefile",
                &candidates,
                &installed,
                &never,
                false,
                0,
                binary_installed,
            )
            .is_empty(),
            "no extension means no recommendation"
        );
        assert!(
            lsp_recommendations_for_file(
                ".gitignore",
                &candidates,
                &installed,
                &never,
                false,
                0,
                binary_installed,
            )
            .is_empty(),
            "a leading-dot basename has no extname"
        );
    }

    #[test]
    fn lsp_recommendation_config_helpers_match_the_legacy_updates() {
        let mut never = Vec::new();
        assert!(add_lsp_never_plugin(&mut never, "a@tools"));
        assert!(!add_lsp_never_plugin(&mut never, "a@tools"));
        assert!(add_lsp_never_plugin(&mut never, "b@tools"));
        assert_eq!(never, vec!["a@tools".to_owned(), "b@tools".to_owned()]);

        assert!(!is_lsp_recommendations_disabled(false, 4));
        assert!(is_lsp_recommendations_disabled(
            false,
            increment_lsp_ignored_count(4)
        ));
        assert!(is_lsp_recommendations_disabled(true, 0));
    }

    // -----------------------------------------------------------------------
    // official marketplace startup auto-install — offline, injected transport
    // -----------------------------------------------------------------------

    use anyhow::anyhow;
    use serde_json::json;

    const STARTUP_NOW_MS: u64 = 1_700_000_000_000;
    const STARTUP_HOUR_MS: u64 = 60 * 60 * 1000;

    #[derive(Debug)]
    struct FakeStartupHost {
        now_ms: u64,
        auto_install_disabled: bool,
        known: BTreeMap<String, KnownMarketplace>,
        cache_dir: PathBuf,
        policy_allowed: bool,
        gcs_sha: Option<String>,
        git_fallback: bool,
        git: bool,
        add_error: Option<String>,
        save_config_error: Option<String>,
        debug: Vec<(String, OfficialMarketplaceLogLevel)>,
        errors: Vec<String>,
        events: Vec<OfficialMarketplaceInstallEvent>,
        saved_configs: Vec<Value>,
        saved_marketplaces: Vec<BTreeMap<String, KnownMarketplace>>,
        marked_git_unavailable: bool,
        gcs_calls: usize,
        git_checks: usize,
        add_calls: usize,
    }

    impl Default for FakeStartupHost {
        fn default() -> Self {
            Self {
                now_ms: STARTUP_NOW_MS,
                auto_install_disabled: false,
                known: BTreeMap::new(),
                cache_dir: PathBuf::from("C:/config/plugins/marketplaces"),
                policy_allowed: true,
                gcs_sha: None,
                git_fallback: true,
                git: true,
                add_error: None,
                save_config_error: None,
                debug: Vec::new(),
                errors: Vec::new(),
                events: Vec::new(),
                saved_configs: Vec::new(),
                saved_marketplaces: Vec::new(),
                marked_git_unavailable: false,
                gcs_calls: 0,
                git_checks: 0,
                add_calls: 0,
            }
        }
    }

    impl OfficialMarketplaceStartupHost for FakeStartupHost {
        fn auto_install_disabled(&mut self) -> bool {
            self.auto_install_disabled
        }

        fn load_known_marketplaces(&mut self) -> Result<BTreeMap<String, KnownMarketplace>> {
            Ok(self.known.clone())
        }

        fn save_known_marketplaces(
            &mut self,
            marketplaces: &BTreeMap<String, KnownMarketplace>,
        ) -> Result<()> {
            self.known = marketplaces.clone();
            self.saved_marketplaces.push(marketplaces.clone());
            Ok(())
        }

        fn marketplaces_cache_dir(&mut self) -> PathBuf {
            self.cache_dir.clone()
        }

        fn is_source_allowed_by_policy(&mut self) -> bool {
            self.policy_allowed
        }

        fn fetch_from_gcs(
            &mut self,
            _install_location: &Path,
            _cache_dir: &Path,
        ) -> Option<String> {
            self.gcs_calls += 1;
            self.gcs_sha.clone()
        }

        fn git_fallback_enabled(&mut self) -> bool {
            self.git_fallback
        }

        fn git_available(&mut self) -> bool {
            self.git_checks += 1;
            self.git
        }

        fn add_marketplace_source(&mut self) -> Result<()> {
            self.add_calls += 1;
            match &self.add_error {
                Some(message) => Err(anyhow!(message.clone())),
                None => Ok(()),
            }
        }

        fn mark_git_unavailable(&mut self) {
            self.marked_git_unavailable = true;
        }

        fn save_config(&mut self, config: &Value) -> Result<()> {
            self.saved_configs.push(config.clone());
            match &self.save_config_error {
                Some(message) => Err(anyhow!(message.clone())),
                None => Ok(()),
            }
        }

        fn log_debug(&mut self, message: &str, level: OfficialMarketplaceLogLevel) {
            self.debug.push((message.to_owned(), level));
        }

        fn log_error(&mut self, message: &str) {
            self.errors.push(message.to_owned());
        }

        fn log_install_event(&mut self, event: OfficialMarketplaceInstallEvent) {
            self.events.push(event);
        }

        fn now_ms(&mut self) -> u64 {
            self.now_ms
        }

        fn now_iso8601(&mut self) -> String {
            "2026-11-21T00:00:00.000Z".to_owned()
        }
    }

    fn startup_known(name: &str, auto_update: Option<bool>) -> KnownMarketplace {
        KnownMarketplace {
            name: name.to_owned(),
            source: official_marketplace_source(),
            install_location: PathBuf::from(format!("C:/config/plugins/marketplaces/{name}")),
            last_updated: None,
            auto_update,
        }
    }

    fn startup_installation(scope: PluginScope, project: Option<&str>) -> PluginInstallationEntry {
        PluginInstallationEntry {
            scope,
            project_path: project.map(PathBuf::from),
            install_path: PathBuf::from("C:/config/plugins/cache/x/1.0.0"),
            version: None,
            installed_at: None,
            last_updated: None,
            git_commit_sha: None,
        }
    }

    #[test]
    fn official_marketplace_backoff_matches_legacy_curve() {
        assert_eq!(calculate_next_retry_delay(0), STARTUP_HOUR_MS);
        assert_eq!(calculate_next_retry_delay(1), 2 * STARTUP_HOUR_MS);
        assert_eq!(calculate_next_retry_delay(2), 4 * STARTUP_HOUR_MS);
        assert_eq!(calculate_next_retry_delay(3), 8 * STARTUP_HOUR_MS);
        assert_eq!(calculate_next_retry_delay(7), 128 * STARTUP_HOUR_MS);
        assert_eq!(
            calculate_next_retry_delay(8),
            OFFICIAL_MARKETPLACE_RETRY_MAX_DELAY_MS,
            "2^8 hours exceeds the one-week cap"
        );
        assert_eq!(
            calculate_next_retry_delay(64),
            OFFICIAL_MARKETPLACE_RETRY_MAX_DELAY_MS
        );
        assert_eq!(
            calculate_next_retry_delay(u64::MAX),
            OFFICIAL_MARKETPLACE_RETRY_MAX_DELAY_MS,
            "a corrupt retry count must not overflow"
        );
        assert_eq!(
            OFFICIAL_MARKETPLACE_RETRY_MAX_DELAY_MS,
            7 * 24 * STARTUP_HOUR_MS
        );
    }

    #[test]
    fn official_marketplace_retry_gate_matches_legacy() {
        assert!(should_retry_official_marketplace_install(
            &json!({}),
            STARTUP_NOW_MS
        ));
        assert!(should_retry_official_marketplace_install(
            &json!({
                "officialMarketplaceAutoInstallAttempted": true,
                "officialMarketplaceAutoInstallFailReason": "unknown",
                "officialMarketplaceAutoInstallRetryCount": 2,
                "officialMarketplaceAutoInstallNextRetryTime": STARTUP_NOW_MS - 1,
            }),
            STARTUP_NOW_MS
        ));
        assert!(!should_retry_official_marketplace_install(
            &json!({
                "officialMarketplaceAutoInstallAttempted": true,
                "officialMarketplaceAutoInstallFailReason": "unknown",
                "officialMarketplaceAutoInstallNextRetryTime": STARTUP_NOW_MS + 1,
            }),
            STARTUP_NOW_MS
        ));
        assert!(!should_retry_official_marketplace_install(
            &json!({
                "officialMarketplaceAutoInstallAttempted": true,
                "officialMarketplaceAutoInstalled": true,
            }),
            STARTUP_NOW_MS
        ));
        assert!(!should_retry_official_marketplace_install(
            &json!({
                "officialMarketplaceAutoInstallAttempted": true,
                "officialMarketplaceAutoInstallFailReason": "policy_blocked",
            }),
            STARTUP_NOW_MS
        ));
        assert!(!should_retry_official_marketplace_install(
            &json!({
                "officialMarketplaceAutoInstallAttempted": true,
                "officialMarketplaceAutoInstallFailReason": "unknown",
                "officialMarketplaceAutoInstallRetryCount": OFFICIAL_MARKETPLACE_RETRY_MAX_ATTEMPTS,
            }),
            STARTUP_NOW_MS
        ));
        assert!(!should_retry_official_marketplace_install(
            &json!({
                "officialMarketplaceAutoInstallAttempted": true,
                "officialMarketplaceAutoInstallFailReason": "already_installed",
            }),
            STARTUP_NOW_MS
        ));
        for reason in ["git_unavailable", "gcs_unavailable"] {
            assert!(should_retry_official_marketplace_install(
                &json!({
                    "officialMarketplaceAutoInstallAttempted": true,
                    "officialMarketplaceAutoInstallFailReason": reason,
                }),
                STARTUP_NOW_MS
            ));
        }
        assert!(
            should_retry_official_marketplace_install(
                &json!({
                    "officialMarketplaceAutoInstallAttempted": true,
                    "officialMarketplaceAutoInstallRetryCount": 1,
                }),
                STARTUP_NOW_MS
            ),
            "a legacy attempt with no failReason is retried"
        );
    }

    #[test]
    fn official_marketplace_skips_when_config_says_stop() {
        let mut host = FakeStartupHost::default();
        let mut config = json!({
            "officialMarketplaceAutoInstallAttempted": true,
            "officialMarketplaceAutoInstallFailReason": "already_attempted",
        });
        let result = check_and_install_official_marketplace(&mut host, &mut config);
        assert_eq!(
            result,
            OfficialMarketplaceCheckResult {
                installed: false,
                skipped: true,
                reason: Some(OfficialMarketplaceSkipReason::AlreadyAttempted),
                config_save_failed: false,
            }
        );
        assert_eq!(
            host.debug,
            vec![(
                "Official marketplace auto-install skipped: already_attempted".to_owned(),
                OfficialMarketplaceLogLevel::Debug
            )]
        );
        assert!(host.saved_configs.is_empty());
        assert!(host.events.is_empty());
        assert_eq!(host.gcs_calls, 0, "the gate runs before any transport");

        let mut host = FakeStartupHost::default();
        let mut config = json!({
            "officialMarketplaceAutoInstallAttempted": true,
            "officialMarketplaceAutoInstalled": true,
        });
        let result = check_and_install_official_marketplace(&mut host, &mut config);
        assert_eq!(
            result.reason,
            Some(OfficialMarketplaceSkipReason::AlreadyAttempted),
            "the reason falls back to already_attempted when no failure was recorded"
        );
        assert_eq!(
            host.debug[0].0,
            "Official marketplace auto-install skipped: already_attempted"
        );
    }

    #[test]
    fn official_marketplace_env_kill_switch_records_policy_blocked() {
        let mut host = FakeStartupHost {
            auto_install_disabled: true,
            ..FakeStartupHost::default()
        };
        let mut config = json!({ "theme": "dark" });
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(
            result,
            OfficialMarketplaceCheckResult {
                installed: false,
                skipped: true,
                reason: Some(OfficialMarketplaceSkipReason::PolicyBlocked),
                config_save_failed: false,
            }
        );
        assert_eq!(
            host.debug[0].0,
            "Official marketplace auto-install disabled via env var, skipping"
        );
        assert_eq!(
            config["theme"],
            json!("dark"),
            "the rest of the config survives"
        );
        assert_eq!(
            config["officialMarketplaceAutoInstallAttempted"],
            json!(true)
        );
        assert_eq!(config["officialMarketplaceAutoInstalled"], json!(false));
        assert_eq!(
            config["officialMarketplaceAutoInstallFailReason"],
            json!("policy_blocked")
        );
        assert_eq!(
            host.events,
            vec![OfficialMarketplaceInstallEvent {
                skipped: true,
                policy_blocked: true,
                ..OfficialMarketplaceInstallEvent::default()
            }]
        );
        assert_eq!(
            host.events[0].metadata(),
            json!({"installed": false, "skipped": true, "policy_blocked": true})
        );
        assert!(
            official_marketplace_startup_notifications(&result).is_empty(),
            "policy_blocked is silent"
        );
    }

    #[test]
    fn official_marketplace_already_installed_skips_without_an_event() {
        let mut host = FakeStartupHost::default();
        host.known.insert(
            OFFICIAL_MARKETPLACE_NAME.to_owned(),
            startup_known(OFFICIAL_MARKETPLACE_NAME, None),
        );
        let mut config = json!({});
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(
            result.reason,
            Some(OfficialMarketplaceSkipReason::AlreadyInstalled)
        );
        assert_eq!(
            host.debug[0].0,
            "Official marketplace 'claude-plugins-official' already installed, skipping"
        );
        assert_eq!(
            config["officialMarketplaceAutoInstallAttempted"],
            json!(true)
        );
        assert_eq!(config["officialMarketplaceAutoInstalled"], json!(true));
        assert!(
            config
                .get("officialMarketplaceAutoInstallFailReason")
                .is_none(),
            "this branch does not write a failure reason"
        );
        assert!(host.events.is_empty(), "already-installed logs no event");
        assert!(host.saved_marketplaces.is_empty());
        assert!(official_marketplace_startup_notifications(&result).is_empty());
    }

    #[test]
    fn official_marketplace_policy_block_is_recorded_and_silent() {
        let mut host = FakeStartupHost {
            policy_allowed: false,
            ..FakeStartupHost::default()
        };
        let mut config = json!({});
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(
            result.reason,
            Some(OfficialMarketplaceSkipReason::PolicyBlocked)
        );
        assert_eq!(
            host.debug[0].0,
            "Official marketplace blocked by enterprise policy, skipping"
        );
        assert_eq!(
            config["officialMarketplaceAutoInstallFailReason"],
            json!("policy_blocked")
        );
        assert_eq!(host.events[0].policy_blocked, true);
        assert_eq!(host.gcs_calls, 0, "policy runs before the GCS fetch");
        assert!(official_marketplace_startup_notifications(&result).is_empty());
    }

    #[test]
    fn official_marketplace_gcs_success_registers_the_marketplace() {
        let mut host = FakeStartupHost {
            gcs_sha: Some("0123456789abcdef".to_owned()),
            ..FakeStartupHost::default()
        };
        let mut config = json!({
            "officialMarketplaceAutoInstallAttempted": true,
            "officialMarketplaceAutoInstallFailReason": "gcs_unavailable",
            "officialMarketplaceAutoInstallRetryCount": 4,
            "officialMarketplaceAutoInstallLastAttemptTime": 1,
            "officialMarketplaceAutoInstallNextRetryTime": 2,
        });
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(
            result,
            OfficialMarketplaceCheckResult {
                installed: true,
                skipped: false,
                reason: None,
                config_save_failed: false,
            }
        );
        assert_eq!(host.gcs_calls, 1);
        assert_eq!(host.git_checks, 0, "GCS success skips git entirely");
        assert_eq!(host.add_calls, 0);
        assert_eq!(
            config["officialMarketplaceAutoInstallAttempted"],
            json!(true)
        );
        assert_eq!(config["officialMarketplaceAutoInstalled"], json!(true));
        for key in [
            "officialMarketplaceAutoInstallFailReason",
            "officialMarketplaceAutoInstallRetryCount",
            "officialMarketplaceAutoInstallLastAttemptTime",
            "officialMarketplaceAutoInstallNextRetryTime",
        ] {
            assert!(config.get(key).is_none(), "{key} is cleared on success");
        }

        assert_eq!(host.saved_marketplaces.len(), 1);
        let entry = &host.saved_marketplaces[0][OFFICIAL_MARKETPLACE_NAME];
        assert_eq!(entry.source, official_marketplace_source());
        assert_eq!(
            entry.install_location,
            host.cache_dir.join(OFFICIAL_MARKETPLACE_NAME)
        );
        assert_eq!(
            entry.last_updated.as_deref(),
            Some("2026-11-21T00:00:00.000Z")
        );
        assert_eq!(entry.auto_update, None);
        assert_eq!(
            host.events[0].metadata(),
            json!({"installed": true, "skipped": false, "via_gcs": true})
        );
        assert_eq!(
            official_marketplace_startup_notifications(&result)[0].text,
            MARKETPLACE_INSTALLED_TEXT
        );
    }

    #[test]
    fn official_marketplace_gcs_failure_with_flag_off_records_backoff() {
        let mut host = FakeStartupHost {
            git_fallback: false,
            git: false,
            ..FakeStartupHost::default()
        };
        let mut config = json!({});
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(
            result.reason,
            Some(OfficialMarketplaceSkipReason::GcsUnavailable)
        );
        assert_eq!(
            host.debug[0].0,
            "Official marketplace GCS failed; git fallback disabled by flag — skipping install"
        );
        assert_eq!(host.git_checks, 0, "the kill switch skips the git probe");
        assert_eq!(
            config["officialMarketplaceAutoInstallFailReason"],
            json!("gcs_unavailable")
        );
        assert_eq!(config["officialMarketplaceAutoInstallRetryCount"], json!(1));
        assert_eq!(
            config["officialMarketplaceAutoInstallLastAttemptTime"],
            json!(STARTUP_NOW_MS)
        );
        assert_eq!(
            config["officialMarketplaceAutoInstallNextRetryTime"],
            json!(STARTUP_NOW_MS + 2 * STARTUP_HOUR_MS),
            "the first retry is two hours out, not one"
        );
        assert_eq!(
            host.events[0].metadata(),
            json!({
                "installed": false,
                "skipped": true,
                "gcs_unavailable": true,
                "retry_count": 1,
            })
        );
        assert!(official_marketplace_startup_notifications(&result).is_empty());
    }

    #[test]
    fn official_marketplace_git_unavailable_reports_a_config_save_failure() {
        let mut host = FakeStartupHost {
            git: false,
            save_config_error: Some("disk full".to_owned()),
            ..FakeStartupHost::default()
        };
        let mut config = json!({});
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(
            result,
            OfficialMarketplaceCheckResult {
                installed: false,
                skipped: true,
                reason: Some(OfficialMarketplaceSkipReason::GitUnavailable),
                config_save_failed: true,
            }
        );
        assert_eq!(
            host.debug[0].0,
            "Git not available, skipping official marketplace auto-install"
        );
        assert_eq!(
            host.debug[1],
            (
                "Failed to save marketplace auto-install git_unavailable state: Error: disk full"
                    .to_owned(),
                OfficialMarketplaceLogLevel::Error
            )
        );
        assert_eq!(host.errors, vec!["disk full".to_owned()]);
        assert_eq!(
            config["officialMarketplaceAutoInstallFailReason"],
            json!("git_unavailable")
        );
        assert_eq!(config["officialMarketplaceAutoInstallRetryCount"], json!(1));
        assert_eq!(
            config["officialMarketplaceAutoInstallNextRetryTime"],
            json!(STARTUP_NOW_MS + 2 * STARTUP_HOUR_MS)
        );
        assert_eq!(
            host.events[0],
            OfficialMarketplaceInstallEvent {
                skipped: true,
                git_unavailable: true,
                retry_count: Some(1),
                ..OfficialMarketplaceInstallEvent::default()
            }
        );
        assert_eq!(
            official_marketplace_startup_notifications(&result),
            vec![MarketplaceStartupNotification {
                key: "marketplace-config-save-failed",
                text: MARKETPLACE_CONFIG_SAVE_FAILED_TEXT,
                priority: "immediate",
                timeout_ms: 10_000,
            }],
            "git_unavailable alone is silent; the save failure is not"
        );
    }

    #[test]
    fn official_marketplace_git_install_clears_retry_metadata() {
        let mut host = FakeStartupHost::default();
        let mut config = json!({
            "theme": "dark",
            "officialMarketplaceAutoInstallAttempted": true,
            "officialMarketplaceAutoInstallFailReason": "git_unavailable",
            "officialMarketplaceAutoInstallRetryCount": 3,
            "officialMarketplaceAutoInstallLastAttemptTime": 1,
            "officialMarketplaceAutoInstallNextRetryTime": STARTUP_NOW_MS - 1,
        });
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(result, OfficialMarketplaceCheckResult::installed());
        assert_eq!(host.add_calls, 1);
        assert_eq!(
            host.debug
                .iter()
                .map(|(message, _)| message.as_str())
                .collect::<Vec<_>>(),
            vec![
                "Attempting to auto-install official marketplace",
                "Successfully auto-installed official marketplace",
            ]
        );
        assert_eq!(config["theme"], json!("dark"));
        assert_eq!(
            config["officialMarketplaceAutoInstallAttempted"],
            json!(true)
        );
        assert_eq!(config["officialMarketplaceAutoInstalled"], json!(true));
        for key in [
            "officialMarketplaceAutoInstallFailReason",
            "officialMarketplaceAutoInstallRetryCount",
            "officialMarketplaceAutoInstallLastAttemptTime",
            "officialMarketplaceAutoInstallNextRetryTime",
        ] {
            assert!(config.get(key).is_none(), "{key} is cleared on success");
        }
        assert_eq!(
            host.events[0],
            OfficialMarketplaceInstallEvent {
                installed: true,
                retry_count: Some(3),
                ..OfficialMarketplaceInstallEvent::default()
            },
            "the event reports the retry count read at entry"
        );
    }

    #[test]
    fn official_marketplace_add_source_failure_retries_with_unknown() {
        let mut host = FakeStartupHost {
            add_error: Some("clone failed".to_owned()),
            ..FakeStartupHost::default()
        };
        let mut config = json!({
            "officialMarketplaceAutoInstallAttempted": true,
            "officialMarketplaceAutoInstallFailReason": "unknown",
            "officialMarketplaceAutoInstallRetryCount": 2,
            "officialMarketplaceAutoInstallNextRetryTime": STARTUP_NOW_MS - 1,
        });
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(result.reason, Some(OfficialMarketplaceSkipReason::Unknown));
        assert!(!result.config_save_failed);
        assert_eq!(
            host.debug.last().unwrap().0,
            "Failed to auto-install official marketplace: clone failed"
        );
        assert_eq!(host.errors, vec!["clone failed".to_owned()]);
        assert_eq!(
            config["officialMarketplaceAutoInstallRetryCount"],
            json!(3),
            "the snapshot's count is incremented once"
        );
        assert_eq!(
            config["officialMarketplaceAutoInstallFailReason"],
            json!("unknown")
        );
        assert_eq!(
            config["officialMarketplaceAutoInstallNextRetryTime"],
            json!(STARTUP_NOW_MS + 8 * STARTUP_HOUR_MS),
            "retryCount 3 backoff is eight hours"
        );
        assert_eq!(
            host.events[0],
            OfficialMarketplaceInstallEvent {
                skipped: true,
                failed: true,
                retry_count: Some(3),
                ..OfficialMarketplaceInstallEvent::default()
            }
        );
        assert_eq!(
            official_marketplace_startup_notifications(&result)[0].text,
            MARKETPLACE_INSTALL_FAILED_TEXT
        );
    }

    #[test]
    fn official_marketplace_xcrun_shim_marks_git_unavailable_without_state() {
        let mut host = FakeStartupHost {
            add_error: Some("xcrun: error: invalid active developer path".to_owned()),
            ..FakeStartupHost::default()
        };
        let mut config = json!({});
        let result = check_and_install_official_marketplace(&mut host, &mut config);

        assert_eq!(
            result,
            OfficialMarketplaceCheckResult {
                installed: false,
                skipped: true,
                reason: Some(OfficialMarketplaceSkipReason::GitUnavailable),
                config_save_failed: false,
            }
        );
        assert!(host.marked_git_unavailable);
        assert!(
            config.as_object().is_some_and(|object| object.is_empty()),
            "the xcrun arm records no attempt state"
        );
        assert!(host.saved_configs.is_empty());
        assert_eq!(
            host.events[0],
            OfficialMarketplaceInstallEvent {
                skipped: true,
                git_unavailable: true,
                macos_xcrun_shim: true,
                ..OfficialMarketplaceInstallEvent::default()
            }
        );
        assert_eq!(
            host.debug.last().unwrap().0,
            "Official marketplace auto-install: git is a non-functional macOS xcrun shim, treating as git_unavailable"
        );
        assert!(official_marketplace_startup_notifications(&result).is_empty());
    }

    #[test]
    fn official_marketplace_notifications_match_the_repl_copy() {
        let installed = OfficialMarketplaceCheckResult {
            installed: true,
            skipped: false,
            reason: None,
            config_save_failed: true,
        };
        assert_eq!(
            official_marketplace_startup_notifications(&installed),
            vec![
                MarketplaceStartupNotification {
                    key: "marketplace-config-save-failed",
                    text: "Failed to save marketplace retry info · Check ~/.claude.json permissions",
                    priority: "immediate",
                    timeout_ms: 10_000,
                },
                MarketplaceStartupNotification {
                    key: "marketplace-installed",
                    text: "✓ Anthropic marketplace installed · /plugin to see available plugins",
                    priority: "immediate",
                    timeout_ms: 7_000,
                },
            ]
        );

        let unknown = OfficialMarketplaceCheckResult {
            installed: false,
            skipped: true,
            reason: Some(OfficialMarketplaceSkipReason::Unknown),
            config_save_failed: false,
        };
        assert_eq!(
            official_marketplace_startup_notifications(&unknown),
            vec![MarketplaceStartupNotification {
                key: "marketplace-install-failed",
                text: "Failed to install Anthropic marketplace · Will retry on next startup",
                priority: "immediate",
                timeout_ms: 8_000,
            }]
        );

        for reason in [
            OfficialMarketplaceSkipReason::AlreadyAttempted,
            OfficialMarketplaceSkipReason::AlreadyInstalled,
            OfficialMarketplaceSkipReason::PolicyBlocked,
            OfficialMarketplaceSkipReason::GitUnavailable,
            OfficialMarketplaceSkipReason::GcsUnavailable,
        ] {
            let silent = OfficialMarketplaceCheckResult {
                installed: false,
                skipped: true,
                reason: Some(reason),
                config_save_failed: false,
            };
            assert!(
                official_marketplace_startup_notifications(&silent).is_empty(),
                "{reason:?} shows no notification"
            );
        }
    }

    #[test]
    fn official_marketplace_policy_matches_blocklist_and_allowlist() {
        assert!(official_marketplace_allowed_by_policy(None));
        assert!(official_marketplace_allowed_by_policy(Some(&json!({}))));

        let official = OFFICIAL_MARKETPLACE_REPO;
        assert!(!official_marketplace_allowed_by_policy(Some(&json!({
            "blockedMarketplaces": [{ "source": "github", "repo": official }],
        }))));
        assert!(!official_marketplace_allowed_by_policy(Some(&json!({
            "blockedMarketplaces": [{
                "source": "git",
                "url": "git@github.com:anthropics/claude-plugins-official.git",
            }],
        }))));
        assert!(official_marketplace_allowed_by_policy(Some(&json!({
            "blockedMarketplaces": [{ "source": "github", "repo": "anthropics/other" }],
        }))));
        assert!(
            official_marketplace_allowed_by_policy(Some(&json!({
                "blockedMarketplaces": [{
                    "source": "github",
                    "repo": official,
                    "ref": "main",
                }],
            }))),
            "a ref-specific block does not match the ref-less official source"
        );

        assert!(
            !official_marketplace_allowed_by_policy(Some(&json!({
                "strictKnownMarketplaces": [],
            }))),
            "an empty allowlist denies everything"
        );
        assert!(official_marketplace_allowed_by_policy(Some(&json!({
            "strictKnownMarketplaces": [{ "source": "github", "repo": official }],
        }))));
        assert!(!official_marketplace_allowed_by_policy(Some(&json!({
            "strictKnownMarketplaces": [{ "source": "github", "repo": "anthropics/other" }],
        }))));
        assert!(official_marketplace_allowed_by_policy(Some(&json!({
            "strictKnownMarketplaces": [{ "source": "hostPattern", "hostPattern": "^github\\.com$" }],
        }))));
        assert!(!official_marketplace_allowed_by_policy(Some(&json!({
            "strictKnownMarketplaces": [{ "source": "hostPattern", "hostPattern": "^gitlab\\.com$" }],
        }))));
        assert!(!official_marketplace_allowed_by_policy(Some(&json!({
            "strictKnownMarketplaces": [{ "source": "hostPattern", "hostPattern": "[" }],
        }))));
        assert!(!official_marketplace_allowed_by_policy(Some(&json!({
            "strictKnownMarketplaces": { "source": "github", "repo": official },
        }))));
    }

    #[test]
    fn marketplace_auto_update_defaults_follow_the_official_lists() {
        assert!(is_marketplace_auto_update("claude-plugins-official", None));
        assert!(is_marketplace_auto_update("CLAUDE-PLUGINS-OFFICIAL", None));
        assert!(is_marketplace_auto_update("agent-skills", None));
        assert!(!is_marketplace_auto_update("knowledge-work-plugins", None));
        assert!(!is_marketplace_auto_update("tools", None));
        assert!(is_marketplace_auto_update("tools", Some(true)));
        assert!(!is_marketplace_auto_update(
            "claude-plugins-official",
            Some(false)
        ));
        assert!(!is_marketplace_auto_update(
            "knowledge-work-plugins",
            Some(false)
        ));
    }

    #[test]
    fn auto_update_marketplace_selection_honours_declared_and_stored_values() {
        let known = BTreeMap::from([
            (
                "claude-plugins-official".to_owned(),
                startup_known("claude-plugins-official", None),
            ),
            ("tools".to_owned(), startup_known("tools", None)),
            ("third".to_owned(), startup_known("third", Some(true))),
            ("off".to_owned(), startup_known("off", Some(true))),
            (
                "agent-skills".to_owned(),
                startup_known("agent-skills", None),
            ),
            ("Tools".to_owned(), startup_known("Tools", None)),
        ]);
        let declared = BTreeMap::from([
            ("claude-plugins-official".to_owned(), Some(false)),
            ("tools".to_owned(), Some(true)),
            ("off".to_owned(), Some(false)),
            ("Tools".to_owned(), Some(true)),
        ]);
        let enabled = auto_update_enabled_marketplaces(&known, &declared);
        assert_eq!(
            enabled,
            BTreeSet::from([
                "tools".to_owned(),
                "third".to_owned(),
                "agent-skills".to_owned(),
            ]),
            "declared intent wins; stored true survives; official default applies; names lowercase"
        );
        assert_eq!(
            auto_update_enabled_marketplaces(&BTreeMap::new(), &declared).len(),
            0
        );
    }

    #[test]
    fn declared_marketplace_auto_update_reads_settings_intent() {
        assert!(declared_marketplace_auto_update(None).is_empty());
        assert!(declared_marketplace_auto_update(Some(&json!({}))).is_empty());
        let declared = declared_marketplace_auto_update(Some(&json!({
            "extraKnownMarketplaces": {
                "tools": { "source": {"source": "github", "repo": "a/tools"}, "autoUpdate": false },
                "other": { "source": {"source": "github", "repo": "a/other"} },
            },
        })));
        assert_eq!(declared.get("tools"), Some(&Some(false)));
        assert_eq!(declared.get("other"), Some(&None));
        assert_eq!(declared.len(), 2);
    }

    #[test]
    fn auto_update_targets_filter_marketplace_scope_and_project() {
        let current = Path::new("C:/project/current");
        let installed = InstalledPlugins {
            plugins: BTreeMap::from([
                (
                    "a@claude-plugins-official".to_owned(),
                    vec![
                        startup_installation(PluginScope::User, None),
                        startup_installation(PluginScope::Local, Some("C:/project/other")),
                    ],
                ),
                (
                    "b@tools".to_owned(),
                    vec![startup_installation(PluginScope::User, None)],
                ),
                (
                    "c@claude-plugins-official".to_owned(),
                    vec![startup_installation(
                        PluginScope::Project,
                        Some("C:/project/current"),
                    )],
                ),
                (
                    "d@claude-plugins-official".to_owned(),
                    vec![startup_installation(
                        PluginScope::Project,
                        Some("C:/project/other"),
                    )],
                ),
                ("e@claude-plugins-official".to_owned(), Vec::new()),
                (
                    "f@CLAUDE-PLUGINS-OFFICIAL".to_owned(),
                    vec![startup_installation(PluginScope::User, None)],
                ),
                (
                    "malformed".to_owned(),
                    vec![startup_installation(PluginScope::User, None)],
                ),
            ]),
        };
        let marketplaces = BTreeSet::from(["claude-plugins-official".to_owned()]);
        let targets = auto_update_plugin_targets(&installed, &marketplaces, current);

        assert_eq!(
            targets
                .iter()
                .map(|target| target.plugin_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "a@claude-plugins-official",
                "c@claude-plugins-official",
                "f@CLAUDE-PLUGINS-OFFICIAL",
            ]
        );
        assert_eq!(
            targets[0].installations.len(),
            1,
            "the other project's local install is filtered out"
        );
        assert_eq!(targets[0].installations[0].scope, PluginScope::User);
        assert_eq!(targets[1].installations[0].scope, PluginScope::Project);
        assert_eq!(
            targets[1].installations[0].project_path.as_deref(),
            Some(current)
        );
    }

    #[test]
    fn known_marketplaces_round_trip_preserves_auto_update() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(plugins_directory(root.path())).unwrap();
        fs::write(
            known_marketplaces_path(root.path()),
            serde_json::to_string(&json!({
                "tools": {
                    "source": {"source": "directory", "path": "C:/mq/tools"},
                    "installLocation": "C:/mq/tools",
                    "autoUpdate": false,
                },
                "other": {
                    "source": {"source": "directory", "path": "C:/mq/other"},
                    "installLocation": "C:/mq/other",
                },
            }))
            .unwrap(),
        )
        .unwrap();

        let known = read_known_marketplaces(root.path()).unwrap();
        assert_eq!(known["tools"].auto_update, Some(false));
        assert_eq!(known["other"].auto_update, None);

        write_known_marketplaces(root.path(), &known).unwrap();
        let written = fs::read_to_string(known_marketplaces_path(root.path())).unwrap();
        let written: Value = serde_json::from_str(&written).unwrap();
        assert_eq!(written["tools"]["autoUpdate"], json!(false));
        assert!(
            written["other"].get("autoUpdate").is_none(),
            "an unrecorded choice writes no key, so the official default still applies"
        );
    }

    // -- production marketplace mounts (§D: GCS fetch + git/url registration) --

    /// A loopback HTTP server that answers `responses` in order, one
    /// connection each, and hands back every request it received.
    ///
    /// Precedent: `rust/voice/tests.rs` drives its WebSocket client against a
    /// bound loopback listener, and `rust/api.rs`'s `*_over_loopback` tests do
    /// the same for plain HTTP. Serving over a real socket is the point here —
    /// the assertion is about the *production* `ReqwestMarketplaceGcsTransport`
    /// and `cache_marketplace_from_url`, not about a hand-written fake, so the
    /// request line, the status mapping and the body read are all real.
    fn spawn_http_server(
        responses: Vec<Vec<u8>>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let address = listener.local_addr().expect("local address");
        let join = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().expect("accept loopback");
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).expect("read request");
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                requests.push(String::from_utf8_lossy(&request).into_owned());
                stream.write_all(&response).expect("write response");
                stream.flush().expect("flush response");
            }
            requests
        });
        (format!("http://{address}"), join)
    }

    fn http_response(status_line: &str, body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }

    /// The one-entry archive the mirror publishes, arc paths seed-dir-relative
    /// as `ARC_PREFIX` requires.
    fn gcs_marketplace_zip(body: &str) -> Vec<u8> {
        zip_bundle(&[(
            "marketplaces/claude-plugins-official/.claude-plugin/marketplace.json",
            body.as_bytes().to_vec(),
            true,
        )])
    }

    /// DISCRIMINATES: the production transport is driven end to end over a real
    /// socket. The `.gcs-sha` sentinel and the extracted tree land at the
    /// install location, the pre-existing stale file is gone (the atomic swap
    /// replaced the tree rather than merging into it), and the two request
    /// lines are `GET <base>/latest` then `GET <base>/<sha>.zip`.
    #[test]
    fn gcs_fetch_uses_the_production_transport_and_swaps_the_tree_in() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let manifest =
            r#"{"name":"claude-plugins-official","owner":{"name":"anthropic"},"plugins":[]}"#;
        let zip = gcs_marketplace_zip(manifest);
        let (base_url, server) = spawn_http_server(vec![
            http_response("200 OK", format!("{sha}\n").as_bytes()),
            http_response("200 OK", &zip),
        ]);

        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("marketplaces");
        let install = cache_dir.join(OFFICIAL_MARKETPLACE_NAME);
        fs::create_dir_all(install.join("stale")).unwrap();
        fs::write(install.join("stale").join("old.txt"), "stale").unwrap();

        let mut transport = ReqwestMarketplaceGcsTransport::with_base_url(&base_url).unwrap();
        let mut debug = Vec::new();
        let fetch = fetch_official_marketplace_from_gcs(
            &install,
            &cache_dir,
            &mut transport,
            &mut |message, level| debug.push((message.to_owned(), level)),
        );

        assert_eq!(fetch.outcome, MarketplaceGcsOutcome::Updated);
        assert_eq!(fetch.sha.as_deref(), Some(sha));
        assert_eq!(fetch.bytes, Some(zip.len() as u64));
        assert!(fetch.succeeded());
        assert_eq!(
            fs::read_to_string(install.join(GCS_MARKETPLACE_SENTINEL)).unwrap(),
            sha,
            "the sentinel records the fetched SHA"
        );
        assert_eq!(
            fs::read_to_string(install.join(".claude-plugin").join("marketplace.json")).unwrap(),
            manifest,
            "the zip's arc prefix is stripped on extraction"
        );
        assert!(
            !install.join("stale").exists(),
            "the swap replaces the tree instead of merging into it"
        );
        assert!(
            !PathBuf::from(format!("{}.staging", install.display())).exists(),
            "a completed swap leaves no staging tree behind"
        );
        assert_eq!(
            fetch.event().get("outcome"),
            Some(&json!("updated")),
            "the telemetry record travels with the fetch"
        );

        let requests = server.join().expect("server thread");
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0].starts_with("GET /latest HTTP/1.1"),
            "first request was {:?}",
            requests[0]
        );
        assert!(
            requests[1].starts_with(&format!("GET /{sha}.zip HTTP/1.1")),
            "second request was {:?}",
            requests[1]
        );
        assert!(debug.is_empty(), "a clean fetch logs nothing at warn/error");
    }

    /// DISCRIMINATES: a matching sentinel short-circuits before the zip is
    /// requested — the idempotency guarantee that keeps the ~3.5 MB download
    /// off every startup. One request means the second leg never ran.
    #[test]
    fn gcs_fetch_noop_when_the_sentinel_matches() {
        let sha = "feedfacefeedfacefeedfacefeedfacefeedface";
        let (base_url, server) = spawn_http_server(vec![http_response(
            "200 OK",
            format!("  {sha}  \n").as_bytes(),
        )]);

        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("marketplaces");
        let install = cache_dir.join(OFFICIAL_MARKETPLACE_NAME);
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join(GCS_MARKETPLACE_SENTINEL), sha).unwrap();

        let mut transport = ReqwestMarketplaceGcsTransport::with_base_url(&base_url).unwrap();
        let fetch = fetch_official_marketplace_from_gcs(
            &install,
            &cache_dir,
            &mut transport,
            &mut |_, _| {},
        );

        assert_eq!(fetch.outcome, MarketplaceGcsOutcome::Noop);
        assert_eq!(fetch.sha.as_deref(), Some(sha));
        assert_eq!(fetch.bytes, None, "no zip was downloaded");
        assert_eq!(fetch.event()["outcome"], json!("noop"));
        let requests = server.join().expect("server thread");
        assert_eq!(requests.len(), 1, "the zip leg must not run on a no-op");
    }

    /// DISCRIMINATES: the failure classification buckets the way legacy's
    /// `classifyGcsError` does — a 404 is `http_404`, not `network` — and a
    /// failed fetch leaves the previous install untouched, so a transient
    /// outage cannot destroy a working marketplace.
    #[test]
    fn gcs_fetch_classifies_http_failure_and_leaves_the_tree_alone() {
        let (base_url, server) =
            spawn_http_server(vec![http_response("404 Not Found", b"no such pointer")]);

        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("marketplaces");
        let install = cache_dir.join(OFFICIAL_MARKETPLACE_NAME);
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join("keep.txt"), "keep").unwrap();

        let mut transport = ReqwestMarketplaceGcsTransport::with_base_url(&base_url).unwrap();
        let mut debug = Vec::new();
        let fetch = fetch_official_marketplace_from_gcs(
            &install,
            &cache_dir,
            &mut transport,
            &mut |message, level| debug.push((message.to_owned(), level)),
        );

        assert_eq!(fetch.outcome, MarketplaceGcsOutcome::Failed);
        assert_eq!(fetch.error_kind, Some(MarketplaceGcsFailureKind::Http(404)));
        assert_eq!(fetch.sha, None, "a failure reports no SHA");
        assert!(!fetch.succeeded());
        assert_eq!(fetch.event()["error_kind"], json!("http_404"));
        assert_eq!(debug.len(), 1);
        assert_eq!(debug[0].1, OfficialMarketplaceLogLevel::Warn);
        assert!(fs::read_to_string(install.join("keep.txt")).unwrap() == "keep");
        assert!(
            fetch.duration_ms < 60_000,
            "the 404 must not wait out the zip timeout"
        );
        server.join().expect("server thread");
    }

    /// DISCRIMINATES: `installLocation` outside the cache dir is refused before
    /// any request, which is the gh-32793 guard (a corrupted
    /// `known_marketplaces.json` naming the user's project must never be `rm`d
    /// by the swap).
    #[test]
    fn gcs_fetch_refuses_a_location_outside_the_cache_dir_without_asking() {
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("marketplaces");
        let outside = root.path().join("project");
        fs::create_dir_all(&cache_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precious.txt"), "keep").unwrap();

        let mut transport =
            ReqwestMarketplaceGcsTransport::with_base_url("http://127.0.0.1:1").unwrap();
        let mut debug = Vec::new();
        let fetch = fetch_official_marketplace_from_gcs(
            &outside,
            &cache_dir,
            &mut transport,
            &mut |message, level| debug.push((message.to_owned(), level)),
        );

        assert_eq!(fetch.outcome, MarketplaceGcsOutcome::Failed);
        assert_eq!(fetch.error_kind, None, "no request was classified");
        assert_eq!(debug.len(), 1);
        assert_eq!(debug[0].1, OfficialMarketplaceLogLevel::Error);
        assert!(
            debug[0]
                .0
                .starts_with("fetchOfficialMarketplaceFromGcs: refusing path outside cache dir:")
        );
        assert!(outside.join("precious.txt").is_file());
    }

    #[test]
    fn stale_gcs_staging_dirs_are_swept_but_fresh_ones_and_files_survive() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path();
        let old = parent.join(format!("{GCS_MARKETPLACE_STAGING_PREFIX}old"));
        let fresh = parent.join(format!("{GCS_MARKETPLACE_STAGING_PREFIX}fresh"));
        let other = parent.join(OFFICIAL_MARKETPLACE_NAME);
        for path in [&old, &fresh, &other] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("file"), "x").unwrap();
        }
        // A plain file carrying the prefix is not a staging tree and must be
        // skipped rather than treated as a crash leftover.
        let decoy = parent.join(format!("{GCS_MARKETPLACE_STAGING_PREFIX}file"));
        fs::write(&decoy, "x").unwrap();

        let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
        filetime::set_file_mtime(&old, filetime::FileTime::from_system_time(stale)).unwrap();

        let removed = cleanup_stale_gcs_staging_dirs(parent, GCS_MARKETPLACE_STAGING_MAX_AGE);
        assert_eq!(removed, 1, "only the aged staging directory is removed");
        assert!(!old.exists());
        assert!(fresh.is_dir(), "a concurrent fetch's fresh tree survives");
        assert!(other.is_dir(), "non-staging cache entries survive");
        assert!(
            decoy.is_file(),
            "a prefixed file is not a staging directory"
        );
    }

    #[cfg(windows)]
    fn create_dir_symlink_for_test(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }

    #[cfg(unix)]
    fn create_dir_symlink_for_test(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(not(any(windows, unix)))]
    fn create_dir_symlink_for_test(_target: &Path, _link: &Path) -> bool {
        false
    }

    /// A link named like a staging tree must never be followed. `file_type`
    /// (unlike `metadata`) reports the link itself, so it is skipped; following
    /// it would let cleanup walk out of the cache directory. `older_than` is
    /// zero so age cannot be what saves the link.
    #[test]
    fn stale_gcs_staging_cleanup_never_follows_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path();
        let target = parent.join("live-target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), "keep").unwrap();
        let link = parent.join(format!("{GCS_MARKETPLACE_STAGING_PREFIX}link"));
        if !create_dir_symlink_for_test(&target, &link) {
            // Windows without the symlink privilege (or a filesystem without
            // links): the behaviour is unreachable on this host.
            return;
        }
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "fixture must be a link"
        );

        let removed = cleanup_stale_gcs_staging_dirs(parent, Duration::ZERO);
        assert_eq!(removed, 0, "a symlink is not a staging directory");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link itself survives"
        );
        assert_eq!(
            fs::read_to_string(target.join("keep.txt")).unwrap(),
            "keep",
            "the link target is never walked or removed"
        );
    }

    /// Several cleaners race over the same directory. Aged trees are reaped,
    /// fresh ones (a concurrent fetch's staging tree) survive the age gate, and
    /// no cleaner errors out. The return value may over-count because
    /// [`remove_tree`] treats a tree another cleaner just removed as success;
    /// the filesystem outcome is what matters.
    #[test]
    fn concurrent_stale_gcs_staging_cleanups_reap_only_aged_trees() {
        use std::sync::{Arc, Barrier};

        let root = tempfile::tempdir().unwrap();
        let parent = root.path();
        let stale_age = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        let mut aged = Vec::new();
        let mut fresh = Vec::new();
        for index in 0..8 {
            let old = parent.join(format!("{GCS_MARKETPLACE_STAGING_PREFIX}old{index}"));
            let new = parent.join(format!("{GCS_MARKETPLACE_STAGING_PREFIX}fresh{index}"));
            for path in [&old, &new] {
                fs::create_dir_all(path).unwrap();
                fs::write(path.join("partial"), "x").unwrap();
            }
            filetime::set_file_mtime(&old, filetime::FileTime::from_system_time(stale_age))
                .unwrap();
            aged.push(old);
            fresh.push(new);
        }

        let barrier = Arc::new(Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let parent = parent.to_path_buf();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    cleanup_stale_gcs_staging_dirs(&parent, GCS_MARKETPLACE_STAGING_MAX_AGE)
                })
            })
            .collect();
        let removed: usize = handles
            .into_iter()
            .map(|handle| handle.join().expect("cleaner thread"))
            .sum();

        assert!(
            removed >= aged.len(),
            "every aged tree is reported at least once, got {removed}"
        );
        for path in aged {
            assert!(!path.exists(), "an aged tree is gone: {}", path.display());
        }
        for path in fresh {
            assert!(
                path.is_dir(),
                "a concurrent fetch's fresh tree survives: {}",
                path.display()
            );
        }
    }

    #[test]
    fn gcs_fetch_sweeps_aged_staging_trees_even_when_the_fetch_fails() {
        struct OfflineTransport;
        impl MarketplaceGcsTransport for OfflineTransport {
            fn get_text(
                &mut self,
                _url: &str,
                _timeout: Duration,
            ) -> MarketplaceGcsTransportResult<String> {
                Err(MarketplaceGcsTransportError::new(
                    MarketplaceGcsFailureKind::Network,
                    "offline",
                ))
            }
            fn get_bytes(
                &mut self,
                _url: &str,
                _timeout: Duration,
            ) -> MarketplaceGcsTransportResult<Vec<u8>> {
                unreachable!("the latest pointer fails before the zip leg")
            }
        }

        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("marketplaces");
        let install = cache_dir.join(OFFICIAL_MARKETPLACE_NAME);
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join("keep.txt"), "keep").unwrap();
        let stale = cache_dir.join(format!("{GCS_MARKETPLACE_STAGING_PREFIX}crashed"));
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join("partial"), "x").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
        filetime::set_file_mtime(&stale, filetime::FileTime::from_system_time(old)).unwrap();

        let fetch = fetch_official_marketplace_from_gcs(
            &install,
            &cache_dir,
            &mut OfflineTransport,
            &mut |_, _| {},
        );
        assert_eq!(fetch.outcome, MarketplaceGcsOutcome::Failed);
        assert!(!stale.exists(), "the aged staging tree is swept");
        assert_eq!(
            fs::read_to_string(install.join("keep.txt")).unwrap(),
            "keep",
            "cleanup does not touch the live install"
        );
    }

    /// A local git repository holding a marketplace manifest, cloned through a
    /// `file://` URL so the test needs no network. `git` is on `PATH` on this
    /// host (and is the same binary the production path would use), so this is
    /// a real clone rather than a mocked one.
    fn local_git_marketplace(name: &str) -> (tempfile::TempDir, String) {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("repo");
        fs::create_dir_all(work.join(".claude-plugin")).unwrap();
        fs::write(
            work.join(".claude-plugin/marketplace.json"),
            format!(r#"{{"name":"{name}","owner":{{"name":"tester"}},"plugins":[]}}"#),
        )
        .unwrap();
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&work)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_ASKPASS", "")
                .output()
                .expect("git must be runnable for this test");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        run(&["init"]);
        run(&["add", "."]);
        run(&[
            "-c",
            "user.email=test@example.test",
            "-c",
            "user.name=Tester",
            "commit",
            "-m",
            "marketplace fixture",
        ]);
        let url = format!("file:///{}", work.to_string_lossy().replace('\\', "/"));
        (root, url)
    }

    /// DISCRIMINATES: `materialize_marketplace_source` clones a `git` source
    /// into a temporary name and renames it to the marketplace's **own** name
    /// from the manifest (`getCachePathForSource` + the `:1709` rename), so the
    /// recorded `installLocation` is the directory every later reader looks in.
    #[test]
    fn materialize_git_marketplace_renames_the_clone_to_the_manifest_name() {
        if !command_on_path("git") {
            return;
        }
        let (_repo, url) = local_git_marketplace("demo-tools");
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("marketplaces");

        let location =
            materialize_marketplace_source(&cache_dir, &json!({"source": "git", "url": url}), None)
                .expect("local git source materializes");

        assert_eq!(location, cache_dir.join("demo-tools"));
        assert!(location.join(".claude-plugin/marketplace.json").is_file());
        assert!(
            load_marketplace_manifest(&location).is_ok(),
            "the materialized tree passes the same reader every consumer uses"
        );
        let leftovers: Vec<_> = fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("temp_"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "the temporary clone is renamed, not copied: {leftovers:?}"
        );
    }

    /// DISCRIMINATES: the `url` kind is fetched over HTTP and validated before
    /// anything is registered; an invalid document leaves no cache entry
    /// behind, which is what stops a broken marketplace from being recorded
    /// and then failing on every later read.
    #[test]
    fn materialize_url_marketplace_validates_before_caching() {
        let (base_url, server) = spawn_http_server(vec![http_response(
            "200 OK",
            b"{\"name\":\"demo\",\"plugins\":\"not-an-array\"}",
        )]);
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("marketplaces");
        let error = materialize_marketplace_source(
            &cache_dir,
            &json!({"source": "url", "url": format!("{base_url}/marketplace.json")}),
            None,
        )
        .expect_err("a marketplace without a plugins array must not materialize");
        assert!(
            format!("{error:#}").contains("Invalid marketplace schema"),
            "unexpected error: {error:#}"
        );
        let requests = server.join().expect("server thread");
        assert!(requests[0].starts_with("GET /marketplace.json HTTP/1.1"));
        assert!(
            requests[0]
                .to_ascii_lowercase()
                .contains("user-agent: claude-code-plugin-manager"),
            "legacy's plugin-manager User-Agent is sent: {:?}",
            requests[0]
        );
        let entries = fs::read_dir(&cache_dir)
            .map(|entries| entries.filter_map(|entry| entry.ok()).count())
            .unwrap_or(0);
        assert_eq!(entries, 0, "a rejected document leaves no cache file");
    }

    /// DISCRIMINATES: a `url` source materializes to `{cache}/{name}` (the
    /// extensionless file legacy's own rename produces) and a later refresh
    /// rewrites that same path in place rather than creating a second file.
    #[test]
    fn materialize_url_marketplace_then_refresh_rewrites_in_place() {
        let first = br#"{"name":"demo","owner":{"name":"t"},"plugins":[]}"#.to_vec();
        let second =
            br#"{"name":"demo","owner":{"name":"t"},"description":"v2","plugins":[]}"#.to_vec();
        let (base_url, server) = spawn_http_server(vec![
            http_response("200 OK", &first),
            http_response("200 OK", &second),
        ]);
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("marketplaces");
        let source = json!({"source": "url", "url": format!("{base_url}/marketplace.json")});

        let location =
            materialize_marketplace_source(&cache_dir, &source, None).expect("first fetch");
        assert_eq!(location, cache_dir.join("demo"));
        assert!(location.is_file(), "a url marketplace caches as one file");

        refresh_marketplace_source(&source, &location, true, None, &mut |_, _| {})
            .expect("refresh rewrites in place");
        let written: Value = serde_json::from_str(&fs::read_to_string(&location).unwrap()).unwrap();
        assert_eq!(written["description"], json!("v2"));
        assert_eq!(
            fs::read_dir(&cache_dir)
                .unwrap()
                .filter_map(Result::ok)
                .count(),
            1,
            "refresh does not leave a second cache file"
        );
        server.join().expect("server thread");
    }

    /// DISCRIMINATES: registering a materialized marketplace writes the entry
    /// the startup check would write — name, source object, install location
    /// and a `lastUpdated` stamp — so the git fallback lands in the same state
    /// the GCS branch produces.
    #[test]
    fn registering_a_materialized_marketplace_records_the_gcs_shape() {
        let root = tempfile::tempdir().unwrap();
        let config_root = root.path().join("config");
        let cache_dir = marketplace_cache_dir(&config_root);
        let source = json!({"source": "git", "url": "https://example.test/demo.git"});
        let install_location = cache_dir.join("demo");
        fs::create_dir_all(install_location.join(".claude-plugin")).unwrap();
        fs::write(
            install_location.join(".claude-plugin/marketplace.json"),
            r#"{"name":"demo","owner":{"name":"t"},"plugins":[]}"#,
        )
        .unwrap();

        register_materialized_marketplace(&config_root, &source, &install_location).unwrap();

        let known = read_known_marketplaces(&config_root).unwrap();
        let entry = &known["demo"];
        assert_eq!(entry.source, source);
        assert_eq!(entry.install_location, install_location);
        assert!(entry.last_updated.is_some());
        assert_eq!(
            entry.auto_update, None,
            "a materialized entry records no autoUpdate, so the official default applies"
        );
    }
}
