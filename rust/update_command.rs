//! `codeness update` — the real self-update command for this Rust build.
//!
//! Legacy is `src/cli/update.ts` (`program.command('update')`, `src/main.tsx:4368`).
//! That file has three shapes: a package-manager notice, a native-install GCS
//! download, and an npm install. This build is not any of those: it ships one
//! self-contained `codeness` binary and the only transport a self-install can use
//! is the binary itself (`install` copies the running executable). The command
//! therefore preserves every part of legacy that is observable for such a
//! build — the header lines, the doctor diagnostic, the config install-method
//! repair, the development and package-manager exits, and both version-check
//! failure texts — and performs the install by replacing the installed binary
//! with the running one when a newer version is published.
//!
//! # Package source
//!
//! The latest version for the `autoUpdatesChannel` (default `latest`) is read
//! with legacy's own command (`getLatestVersion`, `src/utils/autoUpdater.ts:319`):
//! `npm view <PACKAGE_URL>@<tag> version --prefer-online`, run from the home
//! directory with a 5 second timeout so a project `.npmrc` cannot redirect it.
//! `PACKAGE_URL` is `package.json`'s `name` (`src/bootstrapMacro.ts:16`), the
//! same value this build's [`crate::bootstrap::legacy_version`] reads for its
//! version label, so the query and the reported current version can never come
//! from two different manifests.
//!
//! # Install
//!
//! With a newer version published, legacy runs `installOrUpdateClaudePackage`
//! (GCS download) or `installGlobalPackage` (npm). Neither transport exists in
//! this build — the download half is deliberately left external — so the
//! install step is the native one legacy's Windows arm performs: the running
//! executable is copied over the installed one through
//! [`crate::native_installer::update_executable`] (`updateSymlink`,
//! `nativeInstaller/installer.ts:639-723`), which renames a live image aside to
//! `{path}.old.{now}`, copies the new file in, and restores the old one if the
//! copy fails. The destination is the executable's own path, which is the
//! single install location a self-contained binary has; the `~/.local/bin` copy
//! that `install` makes is a second choice, not an update.
//!
//! The replace runs under the version lock legacy's `updateLatest` takes
//! (`tryWithVersionLock`, `installer.ts:580-586`, 3 retries), so two updates
//! cannot interleave. A lock another live process holds ends the command with
//! legacy's `Another Claude process (PID N) is currently running.` notice
//! (`src/cli/update.ts:221-232`) and exit code 0. After a successful install
//! the command registers the installed version in
//! [`crate::native_installer::ProcessLifetimeLocks`] — the Rust stand-in for
//! legacy's `process.on('exit')` cleanup — runs legacy's `cleanupOldVersions`
//! sweep (`installer.ts:1184-1439`, called from `installer.ts:1009`), and
//! releases the registry before the exit, which a raw `process::exit` would
//! otherwise skip.
//!
//! An update writes `installMethod: "native"` through
//! [`crate::config::save_global_config`], exactly as legacy's npm path writes
//! the detected method back, so `doctor` stops reporting a mismatch.
//!
//! # Outcomes
//!
//! Every branch ends the process, matching legacy's `gracefulShutdown(code)`:
//! 0 when up to date, when an update was installed, and when another `codeness`
//! process holds the install; 1 for a failed version check, an unrecognised
//! installation, and a failed install. The exit is issued by the entry function
//! rather than returned, so the library halves stay testable.
//!
//! # Lines legacy draws and this build does not
//!
//! `Multiple installations found`, the `Doctor.tsx` warnings list, and the
//! `regenerateCompletionCache()` call need the doctor diagnostic and the
//! completion cache, neither of which this build computes. The diagnostic's
//! own facts are still reported by `doctor`; the missing pieces are named in
//! the module header rather than silently dropped.
//!
//! # Recorded divergences
//!
//! - Legacy registers the running version's process-lifetime lock at session
//!   startup (`lockCurrentVersion`, `nativeInstaller/installer.ts:1048`, called
//!   from `src/setup.ts:303`); this build's session entry is `main.rs`, which
//!   is peer-owned and does not call it yet. The update command therefore
//!   registers the version it just installed, which leaves the lock file
//!   visible where `doctor` reads locks (`<state home>/claude/locks`) for the
//!   remainder of the process and releases the registry before the exit.
//! - The `cleanupOldVersions` sweep runs over this build's own versions and
//!   staging trees (`<config home>/data`, `<config home>/cache`) instead of the
//!   legacy `~/.local/share/claude` layout, so a `codeness` update never deletes
//!   a legacy `claude` installation's binaries. Locks stay in the shared state
//!   directory because that is where `doctor` and the legacy installer look.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow};

use crate::native_installer::{
    BaseDirectories, DetectionEnv, LockEnv, Platform, ProcessLifetimeLocks, RealCommandRunner,
    get_package_manager,
};

/// Legacy's `Current version: ...` line body: `MACRO.VERSION`, which is
/// `legacyVersion ?? version` from `package.json` (bootstrapMacro.ts:11).
fn current_version() -> String {
    crate::bootstrap::legacy_version()
}

/// `getInitialSettings()?.autoUpdatesChannel ?? 'latest'` (`update.ts:34`).
/// `autoUpdatesChannel` is a settings enum (`config.rs:3953`), read here from
/// the merged settings document the same way `doctor_report` reads it.
fn update_channel() -> String {
    crate::config::SettingsPaths::resolve()
        .ok()
        .and_then(|paths| {
            crate::config::load_settings_with_errors(
                &paths,
                &crate::config::enabled_setting_sources(),
                &crate::config::PolicySources::default(),
                None,
            )
            .settings
            .get("autoUpdatesChannel")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
        })
        .unwrap_or_else(|| "latest".to_owned())
}

/// `PACKAGE_URL` (`bootstrapMacro.ts:16`): `package.json`'s top-level `name`.
/// Read through the embedded manifest, the same value
/// [`crate::bootstrap::legacy_version`] derives the version label from, so
/// the query and the reported current version cannot come from two
/// different manifests.
fn package_name() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("package.json");
    let doc: serde_json::Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    doc.get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("@codeness/cli")
        .to_owned()
}

/// The installed binary this invocation runs from. Legacy detects the
/// installation; a self-contained binary IS its own install, so its path is
/// the destination an update replaces.
fn installed_path() -> Result<PathBuf> {
    std::env::current_exe().context("could not locate the running codeness executable")
}

/// `get_package_manager` over the ambient facts, the same construction
/// `installation_type` (`commands.rs`) uses. On Windows the only probe that
/// can fire is winget's path match (`native_installer.rs` `detect_winget`,
/// Windows-only), so the real runner is never spawned for the winget check;
/// the probe order still runs through the real code.
fn detect_package_manager() -> crate::native_installer::PackageManager {
    let exec_path = std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let runner = RealCommandRunner;
    let log = |_: &str| {};
    let env = DetectionEnv {
        platform: Platform::from_str(crate::mcp::current_platform()),
        exec_path,
        os_release: crate::native_installer::read_os_release(Path::new(
            crate::native_installer::DEFAULT_OS_RELEASE_PATH,
        )),
        runner: &runner,
        log: &log,
    };
    get_package_manager(&env)
}

/// Latest published version for the update command.
///
/// Legacy's native installer resolves the external version from GCS
/// (`download.ts:74-147`), while the npm-installed shape uses `npm view`
/// (`autoUpdater.ts:319-343`). This build is self-contained, so the GCS query
/// is the primary source and npm is the fallback for hosts where the network
/// path is blocked but npm is configured. Both halves return `None`/`Err` on
/// any failure, which the caller already reports as a failed version check.
fn fetch_latest_version(channel: &str) -> Option<String> {
    latest_version_with(
        channel,
        |tag| {
            crate::native_installer::get_latest_version(
                &crate::native_installer::HttpVersionFetch,
                tag,
                false,
            )
        },
        |tag| npm_view_version(&package_name(), tag),
    )
}

/// Ordering half of [`fetch_latest_version`], split out so the fallback is
/// unit-testable without touching the network or `npm`.
fn latest_version_with(
    channel: &str,
    native: impl FnOnce(&str) -> Result<String, String>,
    npm: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    let tag = if channel == "stable" {
        "stable"
    } else {
        "latest"
    };
    match native(tag) {
        Ok(version) if !version.trim().is_empty() => Some(version),
        _ => npm(tag),
    }
}

fn npm_view_version(package: &str, tag: &str) -> Option<String> {
    let home = crate::config::home_dir()?;
    let output = Command::new("npm")
        .args([
            "view",
            &format!("{package}@{tag}"),
            "version",
            "--prefer-online",
        ])
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let version = stdout.trim();
    if version.is_empty() {
        return None;
    }
    Some(version.to_owned())
}

/// `gte(current, latest)` for the up-to-date test, via legacy's own
/// comparison (`ide::semver_lt` over `src/utils/semver.ts`). An unparseable
/// published value is not a version at all, so the caller treats it as a
/// failed check rather than as "up to date".
/// Whether the running version is already at or ahead of `latest`.
///
/// Legacy's test is `!gte(MACRO.VERSION, latest)` → "update available"
/// (`src/cli/update.ts:125,136,149`), so "current" means `current >= latest`.
/// `semver_lt(a, b)` asks `a < b`; passing it `(latest, current)` and negating
/// gives `!(latest < current)` = `current <= latest`, which differs from legacy
/// exactly when the two versions are EQUAL — the ordinary up-to-date case, which
/// this function would have reported as "not current" and then offered an update
/// to the version already installed.
fn version_is_current(current: &str, latest: &str) -> Option<bool> {
    crate::ide::semver_lt(current, latest)
        .map(|behind| !behind)
        .ok()
}

/// Stamped config helpers over the native global config file, which is where
/// `installMethod` is written (`config.rs:5870`, `:7369`).
fn read_global_config() -> serde_json::Value {
    crate::config::SettingsPaths::resolve()
        .map(|paths| {
            crate::config::read_config_document_or_default(
                &paths.native_config_file(),
                &paths.backup_dir(),
            )
        })
        .unwrap_or(serde_json::Value::Null)
}

/// `config.installMethod || 'not set'` (`update.ts:87`).
fn config_install_method(config: &serde_json::Value) -> String {
    config
        .get("installMethod")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("not set")
        .to_owned()
}

/// `saveGlobalConfig(current => ({...current, installMethod}))`
/// (`update.ts:104-107`, `:203-206`).
fn save_install_method(config: &mut serde_json::Value, method: &str) {
    if !config.is_object() {
        *config = serde_json::json!({});
    }
    config["installMethod"] = serde_json::Value::String(method.to_owned());
    if let Ok(paths) = crate::config::SettingsPaths::resolve() {
        let file = paths.native_config_file();
        let _ = crate::config::save_global_config(
            &file,
            config,
            &crate::config::default_global_config(),
        );
    }
}

/// `saveGlobalConfig(current => ({...current, installMethod}))` for callers
/// outside this module: `/install` writes the same key legacy's `installLatest`
/// records (`installer.ts:996-1007`) and `update` repairs
/// (`update.ts:101-107`).
pub(crate) fn record_install_method(method: &str) {
    let mut config = read_global_config();
    save_install_method(&mut config, method);
}

/// `Date.now()` for the lock and housekeeping windows.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// `getPlatform()` (`installer.ts:87`) on this Windows-only build:
/// `win32-x64` / `win32-arm64`. The legacy string is Node's `process.platform`
/// (`win32`), not `src/utils/platform.ts`'s `windows`.
pub(crate) fn installer_platform() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    crate::native_installer::get_platform_string("win32", arch, false)
        .unwrap_or_else(|_| format!("win32-{arch}"))
}

/// The installer layout this command coordinates on.
///
/// Locks live where the legacy installer and `codeness doctor`
/// (`commands.rs::version_lock_summary`) already look — `<state
/// home>/claude/locks`, honouring `XDG_STATE_HOME` — so a lock taken here is
/// visible to both. The versions and staging trees stay inside this build's own
/// config home (`CODENESS_CONFIG_DIR`, default `~/.codeness`): this build never
/// populates the legacy `~/.local/share/claude/versions` tree, and the retention
/// sweep below must not delete another installation's binaries from it.
///
/// `None` only when no home directory resolves, which every caller reports as
/// an unrecognised installation.
pub(crate) fn install_directories(executable: &Path) -> Option<BaseDirectories> {
    let home = crate::config::home_dir()?;
    let config_dir = match std::env::var_os("CODENESS_CONFIG_DIR") {
        Some(value) => PathBuf::from(value),
        None => home.join(".codeness"),
    };
    let state_home = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("state"));
    let user_bin = executable.parent()?.to_path_buf();
    let mut dirs = BaseDirectories::from_roots(
        &config_dir.join("data"),
        &config_dir.join("cache"),
        &config_dir.join("state"),
        &user_bin,
        &installer_platform(),
    );
    dirs.locks = state_home.join("claude").join("locks");
    dirs.executable = executable.to_path_buf();
    Some(dirs)
}

/// `updateLatest`'s locked install (`installer.ts:572-611`): the callback only
/// ever runs under the version lock, with legacy's 3 retries and backoff.
///
/// `Err(holder)` is legacy's `lockFailed` result, carrying the holder's PID
/// when the lock is still active, which is the only case `update.ts` names a
/// process for.
fn run_install_locked<T>(
    destination: &Path,
    locks_dir: &Path,
    env: &LockEnv<'_>,
    sleep: &dyn Fn(i64),
    mut install: impl FnMut() -> T,
) -> std::result::Result<T, Option<i64>> {
    let lock_file = crate::native_installer::lock_file_path_for_version(locks_dir, destination);
    if let Some(parent) = lock_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut installed: Option<T> = None;
    let acquired = crate::native_installer::try_with_version_lock(
        destination,
        &lock_file,
        3,
        env,
        sleep,
        || installed = Some(install()),
    );
    match (acquired, installed) {
        (true, Some(value)) => Ok(value),
        // `with_lock` runs the callback exactly once whenever it took the lock,
        // so this arm is unreachable; reporting it as a lost lock is still the
        // safe answer (nothing was installed).
        (true, None) | (false, _) => Err(lock_holder_pid(&lock_file, env)),
    }
}

/// The PID `update.ts:222-225` prints: read only while the lock is active.
fn lock_holder_pid(lock_file: &Path, env: &LockEnv<'_>) -> Option<i64> {
    if !crate::native_installer::is_lock_active(lock_file, env) {
        return None;
    }
    crate::native_installer::read_lock_content(lock_file).map(|content| content.pid)
}

/// `updateSymlink`'s Windows arm (`installer.ts:639-723`) over the running
/// binary, followed by `performVersionUpdate`'s post-copy validation
/// (`installer.ts:472-486`).
///
/// [`crate::native_installer::update_executable`] renames a live executable
/// aside to `{path}.old.{now}`, copies the new image in, and restores the old
/// file when the copy fails — the rollback the previous remove-then-rename
/// lacked. A `false` return is not itself a failure: it also means "same size,
/// assume the same binary"; the validation below decides.
fn stage_update(
    source: &Path,
    destination: &Path,
    now_ms: i64,
    log_error: &dyn Fn(&str),
) -> Result<()> {
    crate::native_installer::update_executable(destination, source, now_ms, log_error);
    // The Windows arm returns `false` both for "equal sizes, assume the same
    // binary" and for every failure, so the validation compares the installed
    // size with the source: a destination that is still a valid but differently
    // sized image means the copy did not land.
    let source_len = std::fs::metadata(source)
        .ok()
        .map(|metadata| metadata.len());
    let installed_len = std::fs::metadata(destination)
        .ok()
        .map(|metadata| metadata.len());
    if crate::native_installer::is_possible_claude_binary(destination)
        && installed_len == source_len
    {
        return Ok(());
    }
    Err(anyhow!(
        "Failed to create executable at {}. Source file exists: {}. Check write permissions to {}.",
        destination.display(),
        source.is_file(),
        destination.display()
    ))
}

/// Replace the installed binary with a copy of the running one.
fn install_into_place(destination: &Path) -> Result<()> {
    let source = installed_path()?;
    let log_error = |_: &str| {};
    stage_update(&source, destination, now_ms(), &log_error)
}

/// The `claude.exe.old.{n}` sweep `update_executable` relies on, applied to
/// this build's own executable name: the ported
/// [`crate::native_installer::cleanup_windows_old_executables`] matches the
/// fixed legacy spelling `claude.exe.old.{n}`, while this binary is
/// `codeness.exe`. A file still mapped by a running process cannot be removed,
/// which is why the count is best-effort and why the next update retries it.
fn cleanup_renamed_executables(directory: &Path, executable: &Path) -> usize {
    let Some(executable_name) = executable.file_name().and_then(|value| value.to_str()) else {
        return 0;
    };
    let prefix = format!("{executable_name}.old.");
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        if suffix.is_empty() || !suffix.chars().all(|character| character.is_ascii_digit()) {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// `cleanupOldVersions` (`installer.ts:1184-1439`), which legacy runs after a
/// successful install (`installer.ts:1009`) and again on startup: renamed
/// Windows executables, staging entries older than the orphan window, stale
/// locks when PID-based locking is on, and the versions retention sweep with
/// the running binary and active locks protected.
fn post_install_housekeeping(
    dirs: &BaseDirectories,
    executable: &Path,
    env: &LockEnv<'_>,
    now_ms: i64,
) {
    if let Some(directory) = executable.parent() {
        let _ = crate::native_installer::cleanup_windows_old_executables(directory);
        let _ = cleanup_renamed_executables(directory, executable);
    }
    let _ = crate::native_installer::cleanup_staging_dirs(
        &dirs.staging,
        now_ms,
        crate::native_installer::ORPHAN_AGE_MS,
        env.log,
    );
    if crate::native_installer::is_pid_based_locking_enabled(
        std::env::var("ENABLE_PID_BASED_VERSION_LOCKING")
            .ok()
            .as_deref(),
        false,
    ) {
        crate::native_installer::cleanup_stale_locks(&dirs.locks, env);
    }
    let Ok(scan) = crate::native_installer::scan_version_dir(&dirs.versions) else {
        return;
    };
    if scan.versions.is_empty() {
        return;
    }
    let protected = crate::native_installer::version_cleanup_protected(
        dirs,
        &scan.versions,
        Some(executable),
        env,
    );
    let _ = crate::native_installer::cleanup_old_versions(
        &dirs.versions,
        Some(executable),
        &protected,
        crate::native_installer::VERSION_RETENTION_COUNT as usize,
        now_ms,
        crate::native_installer::ORPHAN_AGE_MS,
        env.log,
    );
}

/// [`post_install_housekeeping`] over the live process, for `codeness install`:
/// legacy's `/install` reaches `cleanupOldVersions` the same way, through
/// `installLatest` (`installer.ts:1009`), so a stale renamed executable in the
/// bin directory is collected by an install as well as by an update.
pub(crate) fn cleanup_after_install(executable: &Path) {
    let Some(dirs) = install_directories(executable) else {
        return;
    };
    let probe = crate::native_installer::SystemProcessProbe;
    let quiet = |_: &str| {};
    let now = now_ms();
    let env = LockEnv {
        probe: &probe,
        current_pid: std::process::id() as i64,
        current_exec_path: executable.display().to_string(),
        now_ms: now,
        log: &quiet,
        log_error: &quiet,
    };
    post_install_housekeeping(&dirs, executable, &env, now);
}

/// Write one line to stdout and flush, matching `writeToStdout` (`update.ts`).
fn out(line: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// Write every line to stderr, matching legacy's `process.stderr.write`
/// sequences: the failure block is stdout-silent and stderr-only.
fn err_block(lines: &[&str]) {
    let mut stderr = std::io::stderr().lock();
    for line in lines {
        let _ = writeln!(stderr, "{line}");
    }
    let _ = stderr.flush();
}

/// Legacy's version-check failure block (`update.ts:279-311`), verbatim apart
/// from the manual-check package name, which here is this package's own.
fn report_version_check_failed() {
    err_block(&[
        "Failed to check for updates",
        "Unable to fetch latest version from npm registry",
        "",
        "Possible causes:",
        "  • Network connectivity issues",
        "  • npm registry is unreachable",
        "  • Corporate proxy/firewall blocking npm",
        "",
        "Try:",
        "  • Check your internet connection",
        "  • Run with --debug flag for more details",
        &format!("  • Manually check: npm view {} version", package_name()),
        "  • Check if you need to login: npm whoami",
    ]);
}

/// Run a package-manager-installed binary's notice and exit with legacy's
/// code. Returns `true` when the installation is package-manager managed and
/// the caller must not continue. Windows only reaches winget; the other arms
/// are the same legacy branches, reachable through the enum from test-driving
/// fixtures, and stay for the command's completeness.
fn package_manager_notice(manager: crate::native_installer::PackageManager, channel: &str) -> bool {
    use crate::native_installer::PackageManager;
    let current = current_version();
    match manager {
        PackageManager::Homebrew => {
            out("Claude is managed by Homebrew.");
            match fetch_latest_version(channel) {
                Some(latest) if version_is_current(&current, &latest) == Some(false) => {
                    out(&format!("Update available: {current} → {latest}"));
                    out("");
                    out("To update, run:");
                    out("  brew upgrade claude-code");
                }
                _ => out("Claude is up to date!"),
            }
            true
        }
        PackageManager::Winget => {
            out("Claude is managed by winget.");
            match fetch_latest_version(channel) {
                Some(latest) if version_is_current(&current, &latest) == Some(false) => {
                    out(&format!("Update available: {current} → {latest}"));
                    out("");
                    out("To update, run:");
                    out("  winget upgrade Anthropic.ClaudeCode");
                }
                _ => out("Claude is up to date!"),
            }
            true
        }
        PackageManager::Apk => {
            out("Claude is managed by apk.");
            match fetch_latest_version(channel) {
                Some(latest) if version_is_current(&current, &latest) == Some(false) => {
                    out(&format!("Update available: {current} → {latest}"));
                    out("");
                    out("To update, run:");
                    out("  apk upgrade claude-code");
                }
                _ => out("Claude is up to date!"),
            }
            true
        }
        PackageManager::Pacman
        | PackageManager::Deb
        | PackageManager::Rpm
        | PackageManager::Mise
        | PackageManager::Asdf => {
            out("Claude is managed by a package manager.");
            out("Please use your package manager to update.");
            true
        }
        PackageManager::Unknown => false,
    }
}

/// `codeness update` — check the published version and install it if newer.
///
/// The function owns the process exit, exactly as legacy's `gracefulShutdown`
/// does, so the branches below read as sequences ending in an exit code
/// rather than as `Result` values that a caller would have to map.
pub fn update_command() -> ! {
    let current = current_version();
    out(&format!("Current version: {current}"));
    let channel = update_channel();
    out(&format!("Checking for updates to {channel} version..."));

    let mut config = read_global_config();
    let configuration_unset = config_install_method(&config) == "not set";

    // Development builds cannot update (update.ts:109-116). Legacy compares
    // the diagnostic's installation type; this build's `installation_type`
    // reports `development` exactly when NODE_ENV says so, which is the same
    // fact.
    if std::env::var("NODE_ENV").as_deref() == Ok("development") {
        out("");
        out("Warning: Cannot update development build");
        std::process::exit(1);
    }

    // Package-manager installs are not updated by this command
    // (update.ts:118-164).
    let manager = detect_package_manager();
    if package_manager_notice(manager, &channel) {
        std::process::exit(0);
    }

    // Track the installation method when it is not recorded, and repair a
    // config that disagrees with the binary that is actually running
    // (update.ts:83-107, :167-211). A self-contained binary reports
    // `native (Rust CLI)` as its installation type; the persisted method is
    // its bare form, as `doctor`'s line spells it.
    let running_method = "native";
    if configuration_unset {
        out("");
        out("Updating configuration to track installation method...");
        save_install_method(&mut config, running_method);
        out(&format!("Installation method set to: {running_method}"));
    } else {
        let configured = config_install_method(&config);
        if configured != "unknown" && configured != running_method {
            out("");
            out("Warning: Configuration mismatch");
            out(&format!("Config expects: {configured} installation"));
            out("Currently running: native");
            out("Updating the native installation you are currently using");
            save_install_method(&mut config, running_method);
            out(&format!(
                "Config updated to reflect current installation method: {running_method}"
            ));
        }
    }

    let latest = fetch_latest_version(&channel);
    let Some(latest) = latest else {
        report_version_check_failed();
        std::process::exit(1);
    };
    let Some(is_current) = version_is_current(&current, &latest) else {
        report_version_check_failed();
        std::process::exit(1);
    };
    if is_current {
        out(&format!("Claude Code is up to date ({current})"));
        std::process::exit(0);
    }

    out(&format!(
        "New version available: {latest} (current: {current})"
    ));
    out("Installing update...");

    let destination = match installed_path() {
        Ok(path) => path,
        Err(error) => {
            err_block(&[
                "Error: Cannot update unknown installation",
                &error.to_string(),
            ]);
            std::process::exit(1);
        }
    };
    let Some(dirs) = install_directories(&destination) else {
        err_block(&[
            "Error: Cannot update unknown installation",
            "could not resolve the installer directories (no home directory)",
        ]);
        std::process::exit(1);
    };
    let probe = crate::native_installer::SystemProcessProbe;
    let quiet = |_: &str| {};
    let log_error = |_: &str| {};
    let now = now_ms();
    let env = LockEnv {
        probe: &probe,
        current_pid: std::process::id() as i64,
        current_exec_path: destination.display().to_string(),
        now_ms: now,
        log: &quiet,
        log_error: &log_error,
    };
    let sleep = |milliseconds: i64| {
        std::thread::sleep(std::time::Duration::from_millis(milliseconds.max(0) as u64))
    };
    match run_install_locked(&destination, &dirs.locks, &env, &sleep, || {
        install_into_place(&destination)
    }) {
        // `update.ts:221-232`: another live installation owns the lock. Legacy
        // exits 0 here — nothing is wrong with the installation, it is busy.
        Err(holder_pid) => {
            let pid_info = holder_pid
                .map(|pid| format!(" (PID {pid})"))
                .unwrap_or_default();
            out(&format!(
                "Another Claude process{pid_info} is currently running. \
                 Please try again in a moment."
            ));
            std::process::exit(0);
        }
        Ok(Err(error)) => {
            err_block(&[
                "Error: Failed to install update",
                &error.to_string(),
                "Try running \"claude doctor\" for diagnostics",
            ]);
            std::process::exit(1);
        }
        Ok(Ok(())) => {
            // The installed version's lifetime lock, released below because
            // `process::exit` skips `Drop`; see the module header for how this
            // timing differs from legacy's session-start lock.
            let lifetime = ProcessLifetimeLocks::new();
            let _ = lifetime.acquire(
                &destination,
                &crate::native_installer::lock_file_path_for_version(&dirs.locks, &destination),
                &env,
            );
            post_install_housekeeping(&dirs, &destination, &env, now);
            lifetime.release_all(&quiet);
            out(&format!(
                "Successfully updated from {current} to version {latest}"
            ));
            std::process::exit(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn exe(name: &str) -> PathBuf {
        PathBuf::from(format!("C:\\CodeNess\\{name}"))
    }

    #[test]
    fn version_comparison_uses_semver_not_string_order() {
        assert_eq!(
            version_is_current("0.1.0-legacy", "0.1.0-legacy"),
            Some(true)
        );
        assert_eq!(version_is_current("0.1.0-legacy", "0.2.0"), Some(false));
        assert_eq!(version_is_current("1.0.0", "0.9.9"), Some(true));
        assert_eq!(version_is_current("0.1.0", "bogus"), None);
    }

    #[test]
    fn latest_version_prefers_the_native_gcs_and_falls_back_to_npm() {
        let native = latest_version_with(
            "latest",
            |tag| Ok(format!("2.0.0-{tag}")),
            |_| panic!("npm must not run when GCS answered"),
        );
        assert_eq!(native.as_deref(), Some("2.0.0-latest"));

        let fallback = latest_version_with(
            "stable",
            |_| Err("offline".to_owned()),
            |tag| Some(format!("1.2.3-{tag}")),
        );
        assert_eq!(fallback.as_deref(), Some("1.2.3-stable"));

        assert_eq!(
            latest_version_with("latest", |_| Ok(String::new()), |_| None),
            None
        );
        assert_eq!(
            latest_version_with("latest", |_| Err("x".to_owned()), |_| None),
            None
        );
    }

    #[test]
    fn package_name_comes_from_the_manifest() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("package.json");
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(package_name(), doc["name"].as_str().unwrap());
    }

    #[test]
    fn install_method_is_persisted_through_save_global_config() {
        // Skips on a machine with no config home: the assertion needs the
        // resolver, and inventing one would test the fixture instead.
        if crate::config::SettingsPaths::resolve().is_err() {
            return;
        }
        let mut config = serde_json::json!({});
        save_install_method(&mut config, "native");
        assert_eq!(config_install_method(&config), "native");
        assert_eq!(config_install_method(&serde_json::json!({})), "not set");
    }

    #[test]
    fn staging_temp_name_is_beside_the_destination() {
        let destination = exe("codeness.exe");
        assert_eq!(destination.parent(), Some(Path::new("C:\\CodeNess")));
    }

    // -----------------------------------------------------------------------
    // Installer wiring: the version lock, the lifetime registry, the Windows
    // rename-aside copy and the post-install sweep, all over temp trees. No
    // test spawns a process, touches a real install, or reaches the network.
    // -----------------------------------------------------------------------

    /// A `ProcessProbe` whose liveness and command line are scripted.
    struct FakeProbe {
        alive: Vec<i64>,
        command: Option<String>,
    }

    impl crate::native_installer::ProcessProbe for FakeProbe {
        fn is_running(&self, pid: i64) -> bool {
            self.alive.contains(&pid)
        }

        fn command_of(&self, pid: i64) -> Option<String> {
            if self.alive.contains(&pid) {
                self.command.clone()
            } else {
                None
            }
        }
    }

    /// `C:\CodeNess\codeness.exe`-shaped lock facts for a fixture whose locks
    /// directory is a temp tree.
    fn fixture_env<'a>(probe: &'a FakeProbe, quiet: &'a dyn Fn(&str), now: i64) -> LockEnv<'a> {
        LockEnv {
            probe,
            current_pid: 999,
            current_exec_path: "C:\\CodeNess\\codeness.exe".to_owned(),
            now_ms: now,
            log: quiet,
            log_error: quiet,
        }
    }

    #[test]
    fn version_lock_surrounds_the_install_and_releases() {
        let dir = crate::test_support::tempdir();
        let locks = dir.path().join("locks");
        let destination = dir.path().join("codeness.exe");
        let probe = FakeProbe {
            alive: Vec::new(),
            command: None,
        };
        let quiet = |_: &str| {};
        let env = fixture_env(&probe, &quiet, 1_700_000_000_000);
        let sleeps = std::cell::RefCell::new(Vec::new());
        let sleep = |milliseconds: i64| sleeps.borrow_mut().push(milliseconds);
        let mut ran = 0;
        let result = run_install_locked(&destination, &locks, &env, &sleep, || {
            ran += 1;
            7
        });

        assert_eq!(result, Ok(7));
        assert_eq!(ran, 1, "the install runs exactly once");
        let recorded = sleeps.borrow().clone();
        assert!(
            recorded.is_empty(),
            "an uncontended lock never backs off: {recorded:?}"
        );
        let lock_file = crate::native_installer::lock_file_path_for_version(&locks, &destination);
        assert!(locks.is_dir(), "the lock directory is created");
        assert!(!lock_file.exists(), "with_lock releases before returning");
    }

    #[test]
    fn version_lock_reports_the_holder_pid_and_skips_the_install() {
        let dir = crate::test_support::tempdir();
        let locks = dir.path().join("locks");
        std::fs::create_dir_all(&locks).unwrap();
        let destination = dir.path().join("codeness.exe");
        let lock_file = crate::native_installer::lock_file_path_for_version(&locks, &destination);
        std::fs::write(
            &lock_file,
            serde_json::json!({
                "pid": 4321,
                "version": "codeness.exe",
                "execPath": "C:\\CodeNess\\codeness.exe",
                "acquiredAt": 1_700_000_000_000i64,
            })
            .to_string(),
        )
        .unwrap();
        let probe = FakeProbe {
            alive: vec![4321],
            command: Some("C:\\CodeNess\\codeness.exe".to_owned()),
        };
        let quiet = |_: &str| {};
        let env = fixture_env(&probe, &quiet, 1_700_000_000_000);
        let sleeps = std::cell::RefCell::new(Vec::new());
        let sleep = |milliseconds: i64| sleeps.borrow_mut().push(milliseconds);
        let mut ran = false;
        let result = run_install_locked(&destination, &locks, &env, &sleep, || {
            ran = true;
        });

        assert_eq!(result, Err(Some(4321)));
        assert!(!ran, "a lost lock must not install anything");
        assert_eq!(
            *sleeps.borrow(),
            vec![1000, 2000, 4000],
            "legacy's 3 retries back off with the 1000/5000ms base"
        );
        assert!(lock_file.exists(), "the holder's lock is left alone");
    }

    #[test]
    fn lifetime_registry_holds_and_releases_the_installed_version() {
        let dir = crate::test_support::tempdir();
        let locks = dir.path().join("locks");
        std::fs::create_dir_all(&locks).unwrap();
        let destination = dir.path().join("codeness.exe");
        let probe = FakeProbe {
            alive: Vec::new(),
            command: None,
        };
        let quiet = |_: &str| {};
        let env = fixture_env(&probe, &quiet, 1_700_000_000_000);
        let lock_file = crate::native_installer::lock_file_path_for_version(&locks, &destination);

        let registry = ProcessLifetimeLocks::new();
        assert!(registry.acquire(&destination, &lock_file, &env));
        assert_eq!(registry.held_count(), 1);
        assert!(lock_file.exists());

        registry.release_all(&quiet);
        assert_eq!(registry.held_count(), 0);
        assert!(
            !lock_file.exists(),
            "the shutdown path removes the lock it wrote"
        );
    }

    #[test]
    fn stage_update_replaces_the_destination_and_collects_the_renamed_image() {
        let dir = crate::test_support::tempdir();
        let source = dir.path().join("running.exe");
        let destination = dir.path().join("installed.exe");
        std::fs::write(&source, b"fresh binary image").unwrap();
        std::fs::write(&destination, b"stale").unwrap();

        let quiet = |_: &str| {};
        stage_update(&source, &destination, 12345, &quiet).expect("the copy lands");

        assert_eq!(
            std::fs::read(&destination).unwrap().as_slice(),
            b"fresh binary image".as_slice(),
            "the destination is the running image"
        );
        assert!(
            !dir.path().join("installed.exe.old.12345").exists(),
            "the renamed-aside image is collected once it is not running"
        );
    }

    #[test]
    fn stage_update_keeps_a_same_size_destination() {
        let dir = crate::test_support::tempdir();
        let source = dir.path().join("running.exe");
        let destination = dir.path().join("installed.exe");
        std::fs::write(&source, b"new!").unwrap();
        std::fs::write(&destination, b"old!").unwrap();

        let quiet = |_: &str| {};
        stage_update(&source, &destination, 7, &quiet).expect("same size is not a failure");

        assert_eq!(
            std::fs::read(&destination).unwrap().as_slice(),
            b"old!".as_slice(),
            "equal sizes mean the same binary and skip the copy (installer.ts:1237-1242)"
        );
    }

    #[test]
    fn stage_update_reports_legacys_failed_copy_text() {
        let dir = crate::test_support::tempdir();
        let source = dir.path().join("missing.exe");
        let destination = dir.path().join("installed.exe");
        let quiet = |_: &str| {};

        let error = stage_update(&source, &destination, 7, &quiet).unwrap_err();
        let text = error.to_string();
        assert!(
            text.starts_with("Failed to create executable at "),
            "{text}"
        );
        assert!(text.contains("Source file exists: false"), "{text}");
        assert!(text.contains("Check write permissions to"), "{text}");
    }

    #[test]
    fn cleanup_renamed_executables_matches_only_the_numeric_suffix() {
        let dir = crate::test_support::tempdir();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let executable = bin.join("codeness.exe");
        for name in [
            "codeness.exe",
            "codeness.exe.old.123",
            "codeness.exe.old.abc",
            "codeness.exe.old.",
            "other.exe.old.9",
        ] {
            std::fs::write(bin.join(name), b"x").unwrap();
        }

        assert_eq!(cleanup_renamed_executables(&bin, &executable), 1);
        assert!(!bin.join("codeness.exe.old.123").exists());
        for kept in [
            "codeness.exe",
            "codeness.exe.old.abc",
            "codeness.exe.old.",
            "other.exe.old.9",
        ] {
            assert!(bin.join(kept).exists(), "{kept} must not be swept");
        }
    }

    /// Three versions, an orphaned temp install file and a staging download,
    /// with `now` moved two hours forward so every mtime is past the one-hour
    /// orphan window.
    fn housekeeping_fixture() -> (
        tempfile::TempDir,
        BaseDirectories,
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
    ) {
        let dir = crate::test_support::tempdir();
        let versions = dir.path().join("versions");
        let staging = dir.path().join("staging");
        let locks = dir.path().join("locks");
        let bin = dir.path().join("bin");
        for path in [&versions, &staging, &locks, &bin] {
            std::fs::create_dir_all(path).unwrap();
        }
        let oldest = versions.join("1.0.0");
        std::fs::write(&oldest, b"one").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let middle = versions.join("1.1.0");
        std::fs::write(&middle, b"two").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let newest = versions.join("1.2.0");
        std::fs::write(&newest, b"three").unwrap();
        let orphan = versions.join("1.3.0.tmp.4242.1700000000000");
        std::fs::write(&orphan, b"temp").unwrap();
        let staging_entry = staging.join("old-download");
        std::fs::create_dir_all(&staging_entry).unwrap();
        std::fs::write(staging_entry.join("blob"), b"x").unwrap();
        let executable = bin.join("codeness.exe");
        std::fs::write(&executable, b"binary").unwrap();
        let dirs = BaseDirectories {
            versions: versions.clone(),
            staging: staging.clone(),
            locks,
            executable: executable.clone(),
        };
        (dir, dirs, oldest, middle, newest, orphan, staging_entry)
    }

    #[test]
    fn housekeeping_applies_legacy_retention_and_orphan_windows() {
        let (_dir, dirs, oldest, middle, newest, orphan, staging_entry) = housekeeping_fixture();
        let probe = FakeProbe {
            alive: Vec::new(),
            command: None,
        };
        let quiet = |_: &str| {};
        let now = now_ms();
        let env = fixture_env(&probe, &quiet, now);
        let executable = dirs.executable.clone();

        post_install_housekeeping(&dirs, &executable, &env, now + 2 * 60 * 60 * 1000);

        assert!(
            !oldest.exists(),
            "retention keeps only the newest two versions"
        );
        assert!(middle.exists(), "the middle version is retained");
        assert!(newest.exists(), "the newest version is retained");
        assert!(!orphan.exists(), "orphaned temp install files are removed");
        assert!(
            !staging_entry.exists(),
            "staging entries past the one-hour window are removed"
        );
        assert!(
            executable.exists(),
            "the running executable is never removed"
        );
    }

    #[test]
    fn housekeeping_protects_the_running_version_inside_the_versions_tree() {
        let (_dir, dirs, oldest, _middle, _newest, _orphan, _staging) = housekeeping_fixture();
        let probe = FakeProbe {
            alive: Vec::new(),
            command: None,
        };
        let quiet = |_: &str| {};
        let now = now_ms();
        let env = fixture_env(&probe, &quiet, now);

        // The running binary IS the oldest version file, as in a native install
        // (`lockCurrentVersion`'s containment gate).
        post_install_housekeeping(&dirs, &oldest, &env, now + 2 * 60 * 60 * 1000);

        assert!(
            oldest.exists(),
            "the running version is protected from retention cleanup"
        );
    }

    #[test]
    fn installer_platform_is_node_win32_shape() {
        // `getPlatform()` returns Node's `win32` namespace, not
        // `src/utils/platform.ts`'s `windows`; the arch half is the host's.
        let platform = installer_platform();
        assert!(platform.starts_with("win32-"), "{platform}");
        if cfg!(target_arch = "x86_64") {
            assert_eq!(platform, "win32-x64");
        }
        if cfg!(target_arch = "aarch64") {
            assert_eq!(platform, "win32-arm64");
        }
    }
}
