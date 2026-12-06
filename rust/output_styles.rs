//! Output-style selection. The caller supplies effective settings and active
//! plugin paths; this loader never changes either store.
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde_json::Value;
use walkdir::WalkDir;

/// Output styles are short prompt fragments. A user/project/plugin tree must
/// not be able to inject an unbounded file into the system prompt.
const MAX_OUTPUT_STYLE_BYTES: u64 = 1024 * 1024;
const MAX_OUTPUT_STYLE_FILES: usize = 10_000;

use crate::config::{SettingSource, SettingsPaths};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputStyle {
    pub name: String,
    pub prompt: String,
    pub keep_coding_instructions: bool,
}

struct LoadedStyle {
    style: OutputStyle,
    forced_plugin: bool,
}

pub fn load(
    selected: &str,
    paths: &SettingsPaths,
    enabled: &[SettingSource],
    plugin_dirs: &[PathBuf],
) -> Result<Option<OutputStyle>> {
    load_with_home(
        selected,
        paths,
        enabled,
        plugin_dirs,
        crate::config::home_dir().as_deref(),
    )
}

/// Injectable home boundary so fixtures never depend on the operator's home.
pub fn load_with_home(
    selected: &str,
    paths: &SettingsPaths,
    enabled: &[SettingSource],
    plugin_dirs: &[PathBuf],
    home: Option<&Path>,
) -> Result<Option<OutputStyle>> {
    let mut styles = collect_styles(paths, enabled, plugin_dirs, home)?;
    if let Some(style) = styles
        .iter_mut()
        .filter_map(|(_, entry)| entry.as_mut())
        .find(|entry| entry.forced_plugin)
    {
        return Ok(Some(style.style.clone()));
    }
    let name = if selected.is_empty() {
        "default"
    } else {
        selected
    };
    Ok(styles
        .into_iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, style)| style.map(|entry| entry.style)))
}

/// The shared collection behind [`load_with_home`] and [`available_names`]:
/// built-ins first, then plugin styles, then managed/user/project in legacy's
/// assignment order. Insertion order is the object-key order `getAllOutputStyles`
/// exposes, and assigning an existing name keeps its original position, which is
/// also what a JavaScript object does.
fn collect_styles(
    paths: &SettingsPaths,
    enabled: &[SettingSource],
    plugin_dirs: &[PathBuf],
    home: Option<&Path>,
) -> Result<Vec<(String, Option<LoadedStyle>)>> {
    let mut styles = vec![("default".to_owned(), None)];
    for name in ["Explanatory", "Learning"] {
        let style = builtin(name, unicode_supported(&|name| std::env::var(name).ok()))?
            .context("built-in output style is missing")?;
        assign(
            &mut styles,
            LoadedStyle {
                style,
                forced_plugin: false,
            },
        );
    }
    for style in plugin_styles(plugin_dirs) {
        assign(&mut styles, style);
    }

    // Identity priority is managed > user > project, before name precedence.
    // User read-through is a migration extension: legacy first, native last.
    let mut seen = HashSet::new();
    let managed = read_directory(
        &paths.managed_dir.join(".claude/output-styles"),
        None,
        &mut seen,
    );
    let mut user = Vec::new();
    if enabled.contains(&SettingSource::User) {
        for root in [&paths.legacy_home, &paths.codeness_home] {
            user.extend(read_directory(&root.join("output-styles"), None, &mut seen));
        }
    }
    let mut project = Vec::new();
    if enabled.contains(&SettingSource::Project) {
        for directory in project_directories(&paths.cwd, home) {
            project.extend(read_directory(&directory, None, &mut seen));
        }
    }
    // The source's comment is stale: the actual groups end with managed.
    // Project directories arrive near-first, so a later ancestor wins a name.
    for style in user.into_iter().chain(project).chain(managed) {
        assign(&mut styles, style);
    }
    Ok(styles)
}

/// `Object.keys(getAllOutputStyles(...))` (`src/cli/print.ts:4468`): every
/// selectable style name in legacy's insertion order, including `default`.
pub fn available_names(
    paths: &SettingsPaths,
    enabled: &[SettingSource],
    plugin_dirs: &[PathBuf],
    home: Option<&Path>,
) -> Result<Vec<String>> {
    Ok(collect_styles(paths, enabled, plugin_dirs, home)?
        .into_iter()
        .map(|(name, _)| name)
        .collect())
}

/// `hasCustomOutputStyle` (`outputStyles.ts:213-216`): an explicit settings
/// value that is not the default name. `None` (no setting) is not custom; any
/// other string — including one this loader cannot find — is.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn has_custom_output_style(selected: Option<&str>) -> bool {
    selected.is_some_and(|name| name != "default")
}

fn assign(styles: &mut Vec<(String, Option<LoadedStyle>)>, style: LoadedStyle) {
    if let Some((_, entry)) = styles
        .iter_mut()
        .find(|(name, _)| name == &style.style.name)
    {
        *entry = Some(style);
    } else {
        styles.push((style.style.name.clone(), Some(style)));
    }
}

fn builtin(name: &str, unicode: bool) -> Result<Option<OutputStyle>> {
    let assets: Value = serde_json::from_str(include_str!("prompts/output_styles.json"))?;
    let entry = &assets[if unicode { "main" } else { "fallback" }][name];
    if entry.is_null() {
        return Ok(None);
    }
    Ok(Some(OutputStyle {
        name: entry["name"]
            .as_str()
            .context("invalid built-in style name")?
            .to_owned(),
        prompt: entry["prompt"]
            .as_str()
            .context("invalid built-in style prompt")?
            .to_owned(),
        keep_coding_instructions: entry["keepCodingInstructions"].as_bool().unwrap_or(false),
    }))
}

fn unicode_supported(env: &impl Fn(&str) -> Option<String>) -> bool {
    let term = env("TERM");
    ["WT_SESSION", "TERMINUS_SUBLIME"]
        .iter()
        .any(|name| env(name).is_some_and(|value| !value.is_empty()))
        || env("ConEmuTask").as_deref() == Some("{cmd::Cmder}")
        || matches!(
            env("TERM_PROGRAM").as_deref(),
            Some("Terminus-Sublime" | "vscode")
        )
        || matches!(
            term.as_deref(),
            Some("xterm-256color" | "alacritty" | "rxvt-unicode" | "rxvt-unicode-256color")
        )
        || env("TERMINAL_EMULATOR").as_deref() == Some("JetBrains-JediTerm")
}

fn same_path(left: &Path, right: &Path) -> bool {
    let key = |path: &Path| {
        path.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .replace('/', "\\")
            .to_lowercase()
    };
    key(left) == key(right)
}

/// Project config directories that may carry an `output-styles/` tree.
///
/// `.codeness` is this product's own home and must win the same way it does for
/// project skills, commands and settings (`skills::PROJECT_CONFIG_DIRS`). The
/// legacy `.claude` generation stays readable, and its entries are assigned
/// first so a `.codeness` style of the same name replaces it.
const PROJECT_STYLE_CONFIG_DIRS: [&str; 2] = [".claude", ".codeness"];

fn project_directories(cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let git_root = crate::tools::find_git_root(cwd);
    let mut directories = Vec::new();
    for current in cwd.ancestors() {
        if home.is_some_and(|home| same_path(current, home)) {
            break;
        }
        for config_dir in PROJECT_STYLE_CONFIG_DIRS {
            let directory = current.join(config_dir).join("output-styles");
            if directory.is_dir() {
                directories.push(directory);
            }
        }
        if git_root
            .as_ref()
            .is_some_and(|root| same_path(current, root))
        {
            break;
        }
    }
    if let Some(root) = git_root {
        let canonical = canonical_git_root(&root);
        if !same_path(&canonical, &root) {
            for config_dir in PROJECT_STYLE_CONFIG_DIRS {
                if root.join(config_dir).join("output-styles").is_dir() {
                    continue;
                }
                let fallback = canonical.join(config_dir).join("output-styles");
                if !directories.contains(&fallback) {
                    directories.push(fallback);
                }
            }
        }
    }
    directories
}

fn canonical_git_root(root: &Path) -> PathBuf {
    // Callers pass a directory returned by `find_git_root`, so the delegate's
    // additional ancestor walk finds the same root. Keep the old contract for
    // an arbitrary input: no `.git` here means the input is its own fallback.
    if !root.join(".git").exists() {
        return root.to_path_buf();
    }
    // `git_state` owns the worktree `.git` → `gitdir:` → `commondir` walk and
    // its attacker-controlled-pointer validation; this function only supplies
    // the legacy `PathBuf` (not `Option`) fallback shape.
    crate::git_state::find_canonical_git_root(root).unwrap_or_else(|| root.to_path_buf())
}

fn read_directory(
    directory: &Path,
    plugin: Option<&str>,
    seen: &mut HashSet<(u64, u64)>,
) -> Vec<LoadedStyle> {
    let Ok(boundary) = directory.canonicalize() else {
        return Vec::new();
    };
    let mut files = WalkDir::new(directory)
        .follow_links(plugin.is_none())
        .max_depth(16)
        .sort_by_file_name()
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    if plugin.is_some() {
                        name.to_lowercase().ends_with(".md")
                    } else {
                        name.ends_with(".md")
                    }
                })
        })
        .collect::<Vec<_>>();
    files.sort();
    files.truncate(MAX_OUTPUT_STYLE_FILES);
    files
        .into_iter()
        .filter_map(|path| {
            let canonical = path.canonicalize().ok()?;
            if !canonical.starts_with(&boundary) {
                return None;
            }
            if let Some(identity) = file_identity(&path)
                && !seen.insert(identity)
            {
                return None;
            }
            read_style(&canonical, plugin)
        })
        .collect()
}

fn read_style(path: &Path, plugin: Option<&str>) -> Option<LoadedStyle> {
    if fs::metadata(path).ok()?.len() > MAX_OUTPUT_STYLE_BYTES {
        return None;
    }
    let raw = String::from_utf8(fs::read(path).ok()?).ok()?;
    if raw.len() as u64 > MAX_OUTPUT_STYLE_BYTES {
        return None;
    }
    // The shared memory parser strips BOMs, while output-style source does not
    // recognize frontmatter preceded by a BOM.
    let (fields, body) = if raw.starts_with('\u{feff}') {
        (Default::default(), raw)
    } else {
        crate::agents::parse_memory_frontmatter(&raw)
    };
    let filename = path.file_name()?.to_str()?;
    let filename = filename.strip_suffix(".md").unwrap_or(filename);
    let name = fields
        .get("name")
        .and_then(|value| string_scalar(value))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| filename.to_owned());
    let name = plugin.map_or_else(|| name.clone(), |plugin| format!("{plugin}:{name}"));
    Some(LoadedStyle {
        style: OutputStyle {
            name,
            prompt: body
                .trim_matches(|character: char| {
                    character.is_whitespace() || character == '\u{feff}'
                })
                .to_owned(),
            // Actual plugin loader ignores this flag even if frontmatter sets it.
            keep_coding_instructions: plugin.is_none()
                && fields
                    .get("keep-coding-instructions")
                    .is_some_and(|raw| true_flag(raw)),
        },
        forced_plugin: plugin.is_some()
            && fields
                .get("force-for-plugin")
                .is_some_and(|raw| true_flag(raw)),
    })
}

fn string_scalar(raw: &str) -> Option<String> {
    let raw = scalar_without_comment(raw.trim());
    if raw.starts_with('"') {
        return serde_json::from_str::<String>(raw).ok();
    }
    if let Some(value) = raw
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
    {
        return Some(value.replace("''", "'"));
    }
    // Existing parser is flat, not a full YAML interpreter. Block/collection/
    // anchor/tag names cannot be faithfully represented by this shared helper.
    if raw.is_empty()
        || matches!(raw, "null" | "Null" | "NULL" | "~")
        || raw.starts_with(['[', '{', '&', '*', '!', '|', '>'])
    {
        return None;
    }
    Some(raw.to_owned())
}

fn true_flag(raw: &str) -> bool {
    let raw = scalar_without_comment(raw.trim());
    if raw.starts_with(['"', '\'']) {
        return string_scalar(raw).as_deref() == Some("true");
    }
    matches!(raw, "true" | "True" | "TRUE")
}

fn scalar_without_comment(raw: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    let mut whitespace = true;
    for (index, character) in raw.char_indices() {
        if escaped {
            escaped = false;
        } else if quote == Some('"') && character == '\\' {
            escaped = true;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && matches!(character, '"' | '\'') {
            quote = Some(character);
        } else if quote.is_none() && character == '#' && whitespace {
            return raw[..index].trim_end();
        }
        whitespace = character.is_whitespace();
    }
    raw
}

fn plugin_styles(directories: &[PathBuf]) -> Vec<LoadedStyle> {
    let mut styles = Vec::new();
    let mut seen_plugins = HashSet::new();
    for directory in directories {
        for candidate in crate::plugins::plugin_candidates(directory) {
            let Ok(plugin) = crate::plugins::load(&candidate) else {
                continue;
            };
            let Ok(root) = plugin.root.canonicalize() else {
                continue;
            };
            if !seen_plugins.insert(root.clone()) {
                continue;
            }
            let manifest = fs::read_to_string(&plugin.manifest)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or(Value::Null);
            let paths = match manifest.get("outputStyles") {
                None | Some(Value::Null) | Some(Value::Bool(false)) => {
                    vec![root.join("output-styles")]
                }
                Some(Value::String(value)) if value.is_empty() => vec![root.join("output-styles")],
                Some(Value::String(value)) => safe_component(&root, value).into_iter().collect(),
                Some(Value::Array(values)) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(|value| safe_component(&root, value))
                    .collect(),
                _ => Vec::new(),
            };
            let mut loaded_paths = HashSet::new();
            for path in paths {
                let files = if path.is_dir() {
                    WalkDir::new(&path)
                        .sort_by_file_name()
                        .into_iter()
                        .filter_map(std::result::Result::ok)
                        .filter(|entry| entry.file_type().is_file())
                        .map(|entry| entry.into_path())
                        .filter(|path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| name.to_lowercase().ends_with(".md"))
                        })
                        .collect::<Vec<_>>()
                } else if path.to_string_lossy().ends_with(".md") {
                    vec![path]
                } else {
                    Vec::new()
                };
                for file in files {
                    let Ok(canonical) = file.canonicalize() else {
                        continue;
                    };
                    if !canonical.starts_with(&root) || !loaded_paths.insert(canonical) {
                        continue;
                    }
                    if let Some(style) = read_style(&file, Some(&plugin.name)) {
                        styles.push(style);
                    }
                }
            }
        }
    }
    styles
}

fn safe_component(root: &Path, relative: &str) -> Option<PathBuf> {
    if relative.is_empty()
        || Path::new(relative).is_absolute()
        || relative.contains("://")
        || relative.split(['/', '\\']).any(|part| part == "..")
    {
        return None;
    }
    let canonical = root.join(relative).canonicalize().ok()?;
    canonical.starts_with(root).then_some(canonical)
}

#[cfg(windows)]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    #[repr(C)]
    #[derive(Default)]
    struct FileInformation {
        attributes: u32,
        creation_time: [u32; 2],
        access_time: [u32; 2],
        write_time: [u32; 2],
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(
            handle: *mut std::ffi::c_void,
            info: *mut FileInformation,
        ) -> i32;
    }
    // Metadata-only access; OPEN_REPARSE_POINT matches source lstat identity.
    let file = fs::OpenOptions::new()
        .read(true)
        .access_mode(0)
        .share_mode(7)
        .custom_flags(0x0020_0000)
        .open(path)
        .ok()?;
    let mut info = FileInformation::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let identity = (
        u64::from(info.volume_serial),
        (u64::from(info.index_high) << 32) | u64::from(info.index_low),
    );
    (identity != (0, 0)).then_some(identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn paths(root: &Path) -> SettingsPaths {
        SettingsPaths::from_parts(
            root.join("home/.codeness"),
            root.join("home/.doge"),
            root.join("repo/child"),
            root.join("managed"),
        )
    }
    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    fn get(
        selected: &str,
        paths: &SettingsPaths,
        sources: &[SettingSource],
        plugins: &[PathBuf],
    ) -> Option<OutputStyle> {
        load_with_home(
            selected,
            paths,
            sources,
            plugins,
            paths.legacy_home.parent(),
        )
        .unwrap()
    }
    fn plugin(root: &Path, name: &str, extra: Option<Value>) -> PathBuf {
        let directory = root.join(name);
        let mut manifest = serde_json::json!({"name": name});
        if let Some(extra) = extra {
            manifest["outputStyles"] = extra;
        }
        write(
            &directory.join(".claude-plugin/plugin.json"),
            &manifest.to_string(),
        );
        directory
    }

    #[test]
    fn builtins_match_actual_main_and_fallback_source_prompt_receipts() {
        for (unicode, name, expected) in [
            (
                true,
                "Explanatory",
                "38c26db0713e1b354c38879c7af9fdddfe248739fd885ead9e80e75e279365c6",
            ),
            (
                true,
                "Learning",
                "0db090852b77bcd94ceea43b64e33a40acf126cf58d0c8499710917a339659bd",
            ),
            (
                false,
                "Explanatory",
                "ce22a65853d79296294596a0dd92b955add3018157fe85715d97cf18530271f3",
            ),
            (
                false,
                "Learning",
                "a37aa3c37a06b5bb8c80fc5135e5523418743528ab75c9b8369a8e06b6163954",
            ),
        ] {
            let style = builtin(name, unicode).unwrap().unwrap();
            assert_eq!(style.name, name);
            assert!(style.keep_coding_instructions);
            assert_eq!(
                format!("{:x}", Sha256::digest(style.prompt.as_bytes())),
                expected
            );
        }
    }

    #[test]
    fn figures_variant_tracks_source_terminal_environment_gate() {
        assert!(!unicode_supported(&|_| None));
        for (name, value) in [
            ("WT_SESSION", "fixture"),
            ("TERM_PROGRAM", "vscode"),
            ("TERM", "xterm-256color"),
            ("ConEmuTask", "{cmd::Cmder}"),
        ] {
            assert!(unicode_supported(&|key| (key == name).then(|| value.into())));
        }
    }

    #[test]
    fn default_unknown_and_empty_names_are_absent_but_custom_default_can_override() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        for name in ["default", "", "missing", "explanatory"] {
            assert!(get(name, &paths, &[], &[]).is_none());
        }
        write(
            &paths.legacy_home.join("output-styles/default.md"),
            "custom default",
        );
        assert_eq!(
            get("", &paths, &[SettingSource::User], &[]).unwrap().prompt,
            "custom default"
        );
    }

    #[test]
    fn managed_wins_and_remains_enabled_with_no_user_project_sources() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        for (file, text) in [
            (paths.legacy_home.join("output-styles/s.md"), "user"),
            (paths.cwd.join(".claude/output-styles/s.md"), "project"),
            (
                paths.managed_dir.join(".claude/output-styles/s.md"),
                "managed",
            ),
        ] {
            write(&file, text);
        }
        assert_eq!(
            get(
                "s",
                &paths,
                &[SettingSource::User, SettingSource::Project],
                &[]
            )
            .unwrap()
            .prompt,
            "managed"
        );
        assert_eq!(get("s", &paths, &[], &[]).unwrap().prompt, "managed");
    }

    #[test]
    fn ancestor_project_wins_near_directory_and_git_boundary_excludes_outer_styles() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        write(&root.path().join("repo/.git"), "fixture");
        write(&paths.cwd.join(".claude/output-styles/s.md"), "near");
        write(
            &root.path().join("repo/.claude/output-styles/s.md"),
            "ancestor",
        );
        write(
            &root.path().join(".claude/output-styles/outside.md"),
            "must not load",
        );
        assert_eq!(
            get("s", &paths, &[SettingSource::Project], &[])
                .unwrap()
                .prompt,
            "ancestor"
        );
        assert!(get("outside", &paths, &[SettingSource::Project], &[]).is_none());
    }

    #[test]
    fn codeness_project_styles_load_and_win_over_claude_in_the_same_directory() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        write(&paths.cwd.join(".claude/output-styles/s.md"), "claude");
        write(&paths.cwd.join(".codeness/output-styles/s.md"), "codeness");
        assert_eq!(
            get("s", &paths, &[SettingSource::Project], &[])
                .unwrap()
                .prompt,
            "codeness"
        );
        // A style only the legacy generation defines stays readable.
        write(&paths.cwd.join(".claude/output-styles/legacy.md"), "legacy");
        assert_eq!(
            get("legacy", &paths, &[SettingSource::Project], &[])
                .unwrap()
                .prompt,
            "legacy"
        );
    }

    #[test]
    fn home_is_not_loaded_as_project_and_native_user_read_through_wins_legacy() {
        let root = tempfile::tempdir().unwrap();
        let mut paths = paths(root.path());
        paths.cwd = root.path().join("home/project/nested");
        write(
            &root.path().join("home/.claude/output-styles/project.md"),
            "not project",
        );
        write(&paths.legacy_home.join("output-styles/s.md"), "legacy");
        write(&paths.codeness_home.join("output-styles/s.md"), "native");
        assert!(get("project", &paths, &[SettingSource::Project], &[]).is_none());
        assert_eq!(
            get("s", &paths, &[SettingSource::User], &[])
                .unwrap()
                .prompt,
            "native"
        );
    }

    #[test]
    fn scalar_frontmatter_flags_and_names_match_source_booleans() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("style.md");
        for (raw, expected) in [
            ("true", true),
            ("\"true\"", true),
            ("TRUE", true),
            ("\"TRUE\"", false),
            ("false", false),
            ("\"false\"", false),
            ("yes", false),
            ("1", false),
        ] {
            write(
                &file,
                &format!(
                    "---\nname: 'Named style'\nkeep-coding-instructions: {raw}\n---\n  prompt  \n"
                ),
            );
            let style = read_style(&file, None).unwrap().style;
            assert_eq!(style.name, "Named style");
            assert_eq!(style.prompt, "prompt");
            assert_eq!(style.keep_coding_instructions, expected, "{raw}");
        }
    }

    #[test]
    fn quoted_scalar_comments_do_not_change_flags_or_split_hashes_inside_names() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("style.md");
        write(
            &file,
            "---\nname: \"Hash # name\" # ignored\nkeep-coding-instructions: \"true\"\t# ignored\n---\nbody",
        );
        let style = read_style(&file, None).unwrap().style;
        assert_eq!(style.name, "Hash # name");
        assert!(style.keep_coding_instructions);
        assert!(true_flag("true\t# ignored"));
        assert!(!true_flag("\"TRUE\" # ignored"));
    }

    #[test]
    fn empty_prompt_and_unterminated_frontmatter_are_not_rejected() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("style.md");
        write(&file, "---\nname: Empty\n---\n");
        assert_eq!(read_style(&file, None).unwrap().style.prompt, "");
        write(&file, "---\nname: Broken\nbody");
        let style = read_style(&file, None).unwrap().style;
        assert_eq!(style.name, "style");
        assert_eq!(style.prompt, "---\nname: Broken\nbody");
    }

    #[test]
    fn bom_prevents_output_style_frontmatter_recognition_like_source() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("style.md");
        write(&file, "\u{feff}---\nname: NotApplied\n---\nbody");
        let style = read_style(&file, None).unwrap().style;
        assert_eq!(style.name, "style");
        assert!(style.prompt.starts_with("---\nname: NotApplied"));
    }

    #[test]
    fn plugins_namespace_names_ignore_keep_and_first_active_forced_plugin_wins() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let first = plugin(root.path(), "z-first", None);
        let second = plugin(root.path(), "a-second", None);
        for directory in [&first, &second] {
            write(
                &directory.join("output-styles/style.md"),
                "---\nname: Forced\nkeep-coding-instructions: true\nforce-for-plugin: true\n---\nplugin",
            );
        }
        let selected = get("default", &paths, &[], &[first, second]).unwrap();
        assert_eq!(selected.name, "z-first:Forced");
        assert!(!selected.keep_coding_instructions);
    }

    #[test]
    fn custom_shadow_of_plugin_name_removes_force_and_nonplugin_force_is_ignored() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let plugin = plugin(root.path(), "fixture", None);
        write(
            &plugin.join("output-styles/forced.md"),
            "---\nforce-for-plugin: true\n---\nplugin",
        );
        write(
            &paths.legacy_home.join("output-styles/custom.md"),
            "---\nname: fixture:forced\nforce-for-plugin: true\nkeep-coding-instructions: true\n---\nuser override",
        );
        assert!(
            get(
                "default",
                &paths,
                &[SettingSource::User],
                std::slice::from_ref(&plugin)
            )
            .is_none()
        );
        let style = get("fixture:forced", &paths, &[SettingSource::User], &[plugin]).unwrap();
        assert_eq!(style.prompt, "user override");
        assert!(style.keep_coding_instructions);
    }

    #[test]
    fn manifest_paths_replace_default_and_duplicate_files_load_once() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let plugin = plugin(
            root.path(),
            "fixture",
            Some(serde_json::json!(["./extra.md", "./extra.md"])),
        );
        write(
            &plugin.join("output-styles/default.md"),
            "not enabled by manifest",
        );
        write(
            &plugin.join("extra.md"),
            "---\nforce-for-plugin: true\n---\nextra",
        );
        assert_eq!(plugin_styles(std::slice::from_ref(&plugin)).len(), 1);
        assert!(
            get(
                "fixture:default",
                &paths,
                &[],
                std::slice::from_ref(&plugin)
            )
            .is_some_and(|style| style.name == "fixture:extra")
        );
        assert_eq!(
            get("default", &paths, &[], &[plugin]).unwrap().name,
            "fixture:extra"
        );
    }

    #[test]
    fn markdown_extension_is_case_sensitive_for_custom_but_not_plugin_directory_walk() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        write(
            &paths.legacy_home.join("output-styles/UPPER.MD"),
            "custom ignored",
        );
        let plugin = plugin(root.path(), "fixture", None);
        write(&plugin.join("output-styles/UPPER.MD"), "plugin accepted");
        assert!(get("UPPER.MD", &paths, &[SettingSource::User], &[]).is_none());
        assert_eq!(
            get("fixture:UPPER.MD", &paths, &[], &[plugin])
                .unwrap()
                .prompt,
            "plugin accepted"
        );
    }

    #[test]
    fn physical_duplicate_file_keeps_managed_identity_priority_before_name_override() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let managed = paths.managed_dir.join(".claude/output-styles/s.md");
        let user = paths.legacy_home.join("output-styles/s.md");
        write(&managed, "same physical body");
        fs::create_dir_all(user.parent().unwrap()).unwrap();
        fs::hard_link(&managed, &user).unwrap();
        assert_eq!(file_identity(&managed), file_identity(&user));
        let mut seen = HashSet::new();
        assert_eq!(
            read_directory(managed.parent().unwrap(), None, &mut seen).len(),
            1
        );
        assert!(read_directory(user.parent().unwrap(), None, &mut seen).is_empty());
        assert_eq!(
            get("s", &paths, &[SettingSource::User], &[])
                .unwrap()
                .prompt,
            "same physical body"
        );
    }

    #[test]
    fn validated_worktree_fallback_only_when_worktree_output_directory_is_absent() {
        let root = tempfile::tempdir().unwrap();
        let mut paths = paths(root.path());
        let main = root.path().join("main");
        let worktree = root.path().join("worktree");
        let git_dir = main.join(".git/worktrees/fixture");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        write(
            &worktree.join(".git"),
            &format!("gitdir: {}", git_dir.display()),
        );
        write(&git_dir.join("commondir"), "../..");
        write(
            &git_dir.join("gitdir"),
            &worktree.join(".git").to_string_lossy(),
        );
        write(&main.join(".claude/output-styles/s.md"), "main fallback");
        paths.cwd = worktree.clone();
        assert_eq!(
            get("s", &paths, &[SettingSource::Project], &[])
                .unwrap()
                .prompt,
            "main fallback"
        );
        fs::create_dir_all(worktree.join(".claude/output-styles")).unwrap();
        assert!(get("s", &paths, &[SettingSource::Project], &[]).is_none());
        write(
            &git_dir.join("gitdir"),
            &root.path().join("wrong.git").to_string_lossy(),
        );
        assert_eq!(canonical_git_root(&worktree), worktree);
    }

    #[test]
    fn available_names_lists_builtins_then_custom_styles_in_assignment_order() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        write(
            &paths.codeness_home.join("output-styles/mine.md"),
            "---\nname: mine\ndescription: custom\n---\nbody",
        );
        let names = available_names(
            &paths,
            &[SettingSource::User],
            &[],
            paths.legacy_home.parent(),
        )
        .unwrap();
        assert_eq!(names, vec!["default", "Explanatory", "Learning", "mine"]);
    }

    #[test]
    fn custom_output_style_is_any_explicit_non_default_name() {
        assert!(!has_custom_output_style(None));
        assert!(!has_custom_output_style(Some("default")));
        assert!(has_custom_output_style(Some("Explanatory")));
        // Legacy does not require the named style to exist: the predicate is
        // only `value !== undefined && value !== 'default'`.
        assert!(has_custom_output_style(Some("missing-style")));
        assert!(has_custom_output_style(Some("")));
    }

    #[test]
    fn oversized_and_non_utf8_styles_are_not_loaded() {
        let root = tempfile::tempdir().unwrap();
        let oversize = root.path().join("oversize.md");
        fs::write(&oversize, vec![b'x'; MAX_OUTPUT_STYLE_BYTES as usize + 1]).unwrap();
        assert!(read_style(&oversize, None).is_none());

        let invalid = root.path().join("invalid.md");
        fs::write(&invalid, [0xff, 0xfe, 0xfd]).unwrap();
        assert!(read_style(&invalid, None).is_none());
    }

    #[test]
    fn custom_style_walks_stay_inside_the_starting_directory() {
        let root = tempfile::tempdir().unwrap();
        let styles = root.path().join("styles");
        let outside = root.path().join("outside");
        fs::create_dir_all(&styles).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("escaped.md"), "---\nname: escaped\n---\nbody").unwrap();
        if std::os::windows::fs::symlink_file(outside.join("escaped.md"), styles.join("escaped.md"))
            .is_err()
        {
            return;
        }
        let loaded = read_directory(&styles, None, &mut HashSet::new());
        assert!(loaded.is_empty(), "a symlinked style escaped its root");
    }
}
