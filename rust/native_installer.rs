
//! `nativeInstaller` subsystem -- offline-testable core, ported from
//! `src/utils/nativeInstaller/pidLock.ts` (434 legacy lines) and
//! `packageManagers.ts` (336 legacy lines), plus `getBinaryName` /
//! `VERSION_RETENTION_COUNT` from `installer.ts`. Zero prior Rust owner.
//!
//! TypeScript is the specification. Every user-visible string, lock-file byte
//! shape, env-gate rule and detection order below is copied from the legacy
//! source, with the legacy file/line noted where it is subtle.
//!
//! ## What this module ports
//!
//! - `pidLock.ts` (whole file): `isPidBasedLockingEnabled` (env override wins
//!   over the GrowthBook value), `VersionLockContent` /
//!   `FALLBACK_STALE_MS` (2h), `isProcessRunning` (PID <= 1 is never running),
//!   `isClaudeProcess` (PID-reuse mitigation: trust on unknown command),
//!   `readLockContent` (JSON + `typeof pid === 'number'` validation),
//!   `isLockActive` (running check, Claude-name check, 2h fallback double
//!   check), `writeLockFile` (temp file + rename, `JSON.stringify(x, null, 2)`,
//!   fsync, temp cleanup on failure), `tryAcquireLock` (+ release closure with
//!   ownership re-check), `acquireProcessLifetimeLock`, `withLock`,
//!   `getAllLockInfo`, `cleanupStaleLocks` (legacy directory locks always
//!   removed), and `ProcessLifetimeLocks` -- the lifetime registry that stands
//!   in for legacy's `process.on('exit'|'SIGINT'|'SIGTERM')` cleanup.
//! - `packageManagers.ts` (whole file): `getOsRelease` parsing
//!   (`/etc/os-release`, `ID` + `ID_LIKE`), `isDistroFamily`, and every
//!   detection in legacy's order -- `detectHomebrew`, `detectWinget`,
//!   `detectMise`, `detectAsdf`, `detectPacman`, `detectApk`, `detectDeb`,
//!   `detectRpm` -- behind `getPackageManager`. `platform` is the
//!   `src/utils/platform.ts` string (`windows`/`macos`/`linux`/`wsl`), a
//!   different namespace from `installer.getPlatform()`'s `win32-x64` form.
//!   On this port's Windows target only the path arms fire; the Linux exec
//!   probes are gated on that string and exercised through `CommandRunner`.
//! - `installer.ts` (everything that does not need the network):
//!   `getPlatform`, `getBinaryName`, `getBaseDirectories`,
//!   `isPossibleClaudeBinary`/`versionIsAvailable`, `removeDirectoryIfEmpty`,
//!   the Windows `updateSymlink` copy/rename/rollback path,
//!   `getVersionFromSymlink`, `getLockFilePathFromVersionPath`,
//!   `lockCurrentVersion`, `tryWithVersionLock`'s PID retry/backoff arm,
//!   `forceRemoveLock`, `isNpmSymlink`/`removeInstalledSymlink`,
//!   `VERSION_RETENTION_COUNT` (= 2) and the whole `cleanupOldVersions` sweep
//!   (staging dirs, orphan temp files, Windows `.old.N` executables,
//!   active-lock protection, protected/newest-first retention), and
//!   `checkInstall`'s setup messaging.
//!
//! ## Seams (injected, not stubbed)
//!
//! - `ProcessProbe`: liveness + command lookup (`process.kill(pid, 0)` /
//!   `getProcessCommand`). `SystemProcessProbe` is the real default.
//! - `CommandRunner`: `execFileNoThrow`-shaped sync exec with timeout.
//!   `RealCommandRunner` is the real default (spawn + deadline + kill).
//! - `LockEnv` / `DetectionEnv` carry `Date.now()`, `process.pid`,
//!   `process.execPath`, the platform, the parsed `/etc/os-release` and the
//!   debug/error log callbacks, so every decision is deterministic in tests.
//!
//! ## Deferred on purpose (each needs peer-owned machinery)
//!
//! - `download.ts` transport: npm view / Artifactory / GCS manifest + binary
//!   download, stall detection, checksum verification (`getLatestVersion`
//!   excepted -- its pure routing is ported and takes a `VersionFetch` seam).
//! - `installer.ts` transport and packaging: `updateLatest`,
//!   `performVersionUpdate`, `installVersion{,FromPackage,FromBinary}`,
//!   `atomicMoveToInstallPath` (needs `downloadVersion`), `installLatest`'s
//!   singleflight promise, the `getMaxVersion`/`shouldSkipVersion` caps
//!   (`autoUpdater.ts`), and the config write that pins `installMethod:
//!   'native'` (`config.ts`).
//! - `cleanupNpmInstallations` / `manualRemoveNpmPackage` /
//!   `attemptNpmUninstall`: npm exec plus a global-prefix query.
//! - `cleanupShellAliases`: needs `src/utils/shellConfig.ts`
//!   (`getShellConfigPaths`, `filterClaudeAliases`, `readFileLines`,
//!   `writeFileLines`).
//! - Per-function `lodash memoize` caching (legacy caches each `detect*`
//!   result for the process lifetime). The debris-free subset ported here is
//!   `PackageManagerDetector`, which memoizes the final answer; call sites that
//!   need per-detector caching can wrap `detect_*` the same way.
//! - Exit/SIGINT/SIGTERM *handler registration*: Rust has no
//!   `process.on('exit')`. `ProcessLifetimeLocks` records the guards and
//!   releases them together, so the CLI's shutdown path stands in for those
//!   handlers; wiring it into the run loop is peer-owned.
//! - `logForDebugging` / `logError` renderers -- emitted through the
//!   caller-supplied callbacks.
//!
//! ## Recorded divergences (all unreachable from files this code writes)
//!
//! - `read_lock_content` requires an integral `pid` and non-empty string
//!   `version` / `execPath`. Legacy's validation is `typeof pid === 'number'`
//!   plus JS truthiness, so it would accept `pid: 1.5` or `version: 5`. The
//!   only writer of these files is `write_lock_file` itself.
//! - Log-line error text formats `io::Error` via `Display`; Node's
//!   `String(error)` produces `Error: ENOENT: ...`-shaped text. Debug/error
//!   channel only, never user-facing output.
//! - `RealCommandRunner` has no shell, kills on deadline (exit code 1 on
//!   timeout), and cannot surface Node's `error.code` strings (`ENOENT`), so a
//!   missing binary reports code 127-shaped failures as `1`.
//! - `SystemProcessProbe` on Windows uses `OpenProcess(QUERY_LIMITED)`:
//!   success = running, any failure = not running (matches Node, where libuv
//!   maps `ERROR_ACCESS_DENIED` to EPERM and `process.kill` then throws).
//!   Command lookup shells out with the exact legacy PowerShell CIM command
//!   text.
//! - Directory listings (`get_all_lock_info`, `cleanup_stale_locks`) are in
//!   OS order; legacy's `readdirSync` order is unspecified too.
//! - `read_lock_content` decodes invalid UTF-8 lossily (Node reads Buffers as
//!   UTF-8 with U+FFFD replacement).
//! - `is_npm_symlink` treats a symlink whose target cannot be resolved as *not*
//!   npm-managed, so `remove_installed_symlink` unlinks it. Legacy's `realpath`
//!   throw escapes `isNpmSymlink` into its caller, which logs and leaves the
//!   link in place. Only a dangling link differs, and removing it cannot lose
//!   data.
//! - `check_install` compares PATH entries with the lexical [`path.resolve`]
//!   equivalent above; an empty PATH entry (which Node resolves to the process
//!   cwd) never matches the bin directory here.
//! - `lock_current_version` gates on path containment; legacy uses
//!   `execPath.includes(versionsDir)`, so a sibling directory whose name merely
//!   contains the versions path would also be locked there.
//!
//! ## Verification limits
//!
//! - The real PowerShell CIM command in `SystemProcessProbe::command_of` is the
//!   same command text legacy builds, but tests drive the injected seam.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

// ---------------------------------------------------------------------------
// env-gate semantics (`src/utils/envUtils.ts`)
// ---------------------------------------------------------------------------

/// The exact set JS `String.prototype.trim` strips: WhiteSpace + LineTerminator
/// per the ECMAScript spec. Differs from Rust's `char::is_whitespace` at
/// U+0085 (Rust strips, JS keeps) and U+FEFF (JS strips, Rust keeps) -- the
/// same divergence session_memory.rs recorded for its own `js_trim`.
pub fn js_trim(s: &str) -> &str {
    fn is_js_whitespace(c: char) -> bool {
        matches!(
            c,
            '\t' | '\n'
                | '\u{000B}'
                | '\u{000C}'
                | '\r'
                | ' '
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'
                ..='\u{200A}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202F}'
                    | '\u{205F}'
                    | '\u{3000}'
                    | '\u{FEFF}'
        )
    }
    s.trim_matches(is_js_whitespace)
}

/// `envUtils.ts::isEnvTruthy` -- `1/true/yes/on` after lowercase + JS trim.
/// Empty/absent is false; there is no boolean input in Rust (`process.env`
/// values are strings).
pub fn is_env_truthy(env_var: Option<&str>) -> bool {
    let Some(value) = env_var else { return false };
    if value.is_empty() {
        return false;
    }
    let lowered = value.to_lowercase();
    let normalized = js_trim(&lowered);
    matches!(normalized, "1" | "true" | "yes" | "on")
}

/// `envUtils.ts::isEnvDefinedFalsy` -- `0/false/no/off` after lowercase + JS
/// trim. Undefined and empty string are both false (legacy checks `!envVar`
/// before normalizing).
pub fn is_env_defined_falsy(env_var: Option<&str>) -> bool {
    let Some(value) = env_var else { return false };
    if value.is_empty() {
        return false;
    }
    let lowered = value.to_lowercase();
    let normalized = js_trim(&lowered);
    matches!(normalized, "0" | "false" | "no" | "off")
}

/// `pidLock.ts:35` -- explicit env wins over the GrowthBook gate; the gate
/// value (default false) is the fallthrough.
pub fn is_pid_based_locking_enabled(env_value: Option<&str>, growthbook_value: bool) -> bool {
    if is_env_truthy(env_value) {
        return true;
    }
    if is_env_defined_falsy(env_value) {
        return false;
    }
    growthbook_value
}

// ---------------------------------------------------------------------------
// process / command seams
// ---------------------------------------------------------------------------

/// Liveness + command-line access, injectable. `SystemProcessProbe` is the
/// production implementation; tests use scripted fakes.
pub trait ProcessProbe {
    /// `process.kill(pid, 0)` equivalent. Callers go through
    /// [`is_process_running`], which applies the PID <= 1 guard.
    fn is_running(&self, pid: i64) -> bool;
    /// `getProcessCommand(pid)` equivalent: `None` models both "null" and a
    /// thrown/caught error (legacy's catch returns null).
    fn command_of(&self, pid: i64) -> Option<String>;
}

/// `execFileNoThrow`-shaped result; only `code` and `stdout` are consumed by
/// the ported detections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Sync exec seam. `timeout_ms` mirrors the legacy options (`1000` for
/// `getProcessCommand`, `5000` for package-manager probes).
pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str], timeout_ms: u64) -> ExecResult;
}

/// `pidLock.ts:82` (and the identical `genericProcessUtils.isProcessRunning`).
/// PID 0 is the current process group and PID 1 is init; neither is a lock
/// owner. EPERM-style failures count as not running (legacy catch -> false).
pub fn is_process_running(probe: &dyn ProcessProbe, pid: i64) -> bool {
    if pid <= 1 {
        return false;
    }
    probe.is_running(pid)
}

// ---------------------------------------------------------------------------
// SystemProcessProbe -- real default implementation
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        dw_process_id: u32,
    ) -> *mut core::ffi::c_void;
    fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
}

/// Best-effort process existence check. Windows: libuv's signal-0 behaviour
/// (`OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`, any failure = gone).
fn system_process_exists(pid: i64) -> bool {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    if pid <= 0 || pid > u32::MAX as i64 {
        return false;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        return false;
    }
    unsafe { CloseHandle(handle) };
    true
}

/// Production probe: real liveness, real command lookup.
pub struct SystemProcessProbe;

impl ProcessProbe for SystemProcessProbe {
    fn is_running(&self, pid: i64) -> bool {
        system_process_exists(pid)
    }

    fn command_of(&self, pid: i64) -> Option<String> {
        // `genericProcessUtils.ts::getProcessCommand` -- same command text,
        // 1000ms timeout, catch -> null. The legacy `ps -o command=` arm only
        // runs on non-Windows hosts, which this port does not build for.
        let runner = RealCommandRunner;
        let result = runner.run(
            "powershell.exe",
            &[
                "-NoProfile",
                "-Command",
                &format!("(Get-CimInstance Win32_Process -Filter \"ProcessId={pid}\").CommandLine"),
            ],
            1000,
        );
        if result.code != 0 {
            return None;
        }
        // Legacy: `result ? result.trim() : null` -- empty stdout is null,
        // whitespace-only stdout is a truthy string that trims to "".
        if result.stdout.is_empty() {
            None
        } else {
            Some(js_trim(&result.stdout).to_string())
        }
    }
}

/// Production runner: `Command` with a deadline; kill on timeout. No shell.
pub struct RealCommandRunner;

impl CommandRunner for RealCommandRunner {
    fn run(&self, program: &str, args: &[&str], timeout_ms: u64) -> ExecResult {
        let spawned = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                return ExecResult {
                    code: 1,
                    stdout: String::new(),
                    stderr: error.to_string(),
                };
            }
        };
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => {
                    return ExecResult {
                        code: 1,
                        stdout: String::new(),
                        stderr: error.to_string(),
                    };
                }
            }
        }
        match child.wait_with_output() {
            Ok(output) => ExecResult {
                code: output.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
            Err(error) => ExecResult {
                code: 1,
                stdout: String::new(),
                stderr: error.to_string(),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// pidLock.ts
// ---------------------------------------------------------------------------

/// `pidLock.ts:76` -- fallback stale timeout (2 hours), used when the PID
/// check is inconclusive.
pub const FALLBACK_STALE_MS: i64 = 2 * 60 * 60 * 1000;

/// `pidLock.ts:54` -- content stored in a version lock file. Field order
/// matters: the serializer must match `JSON.stringify(content, null, 2)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VersionLockContent {
    pub pid: i64,
    pub version: String,
    #[serde(rename = "execPath")]
    pub exec_path: String,
    /// `undefined` and absent are the same shape after legacy validation
    /// (which does not check `acquiredAt`).
    #[serde(rename = "acquiredAt", skip_serializing_if = "Option::is_none")]
    pub acquired_at: Option<i64>,
}

/// `pidLock.ts:64` -- diagnostic view of a lock. `acquiredAt: new Date(x)`
/// becomes `None` when the file lacks the field (legacy would build an
/// Invalid Date).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockInfo {
    pub version: String,
    pub pid: i64,
    pub is_process_running: bool,
    pub exec_path: String,
    pub acquired_at_ms: Option<i64>,
    pub lock_file_path: PathBuf,
}

/// Everything the lock logic needs from the ambient process/env, injected.
pub struct LockEnv<'a> {
    pub probe: &'a dyn ProcessProbe,
    pub current_pid: i64,
    /// `process.execPath`.
    pub current_exec_path: String,
    /// `Date.now()` at round start -- legacy re-reads the clock; the injected
    /// instant keeps lock writes deterministic.
    pub now_ms: i64,
    /// `logForDebugging`.
    pub log: &'a dyn Fn(&str),
    /// `logError`.
    pub log_error: &'a dyn Fn(&str),
}

/// Node's `Error` renders as `Error: <message>`; Rust's `io::Error` does not
/// carry that prefix. Debug-channel text only (see module docs).
fn io_error_text(error: &io::Error) -> String {
    format!("Error: {error}")
}

fn unix_ms(time: std::time::SystemTime) -> i64 {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_millis() as i64,
        Err(error) => -(error.duration().as_millis() as i64),
    }
}

/// `pidLock.ts:137` -- read + validate a lock file. Returns `None` for
/// unreadable files, empty/whitespace content, malformed JSON, non-object JSON,
/// a non-integral/missing `pid`, or empty/non-string `version`/`execPath`.
/// Invalid UTF-8 decodes lossily, matching Node's Buffer-as-UTF-8 read.
pub fn read_lock_content(lock_file_path: &Path) -> Option<VersionLockContent> {
    let bytes = fs::read(lock_file_path).ok()?;
    let content = String::from_utf8_lossy(&bytes);
    if content.is_empty() || content.trim().is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_str(&content).ok()?;
    let object = parsed.as_object()?;
    let pid = object.get("pid")?.as_i64()?;
    let version = object.get("version")?.as_str()?;
    if version.is_empty() {
        return None;
    }
    let exec_path = object.get("execPath")?.as_str()?;
    if exec_path.is_empty() {
        return None;
    }
    let acquired_at = object.get("acquiredAt").and_then(|value| value.as_i64());
    Some(VersionLockContent {
        pid,
        version: version.to_string(),
        exec_path: exec_path.to_string(),
        acquired_at,
    })
}

/// `pidLock.ts:101` -- PID-reuse mitigation. Trusts the PID when the command
/// is unavailable (conservative: never treat a running process as stale
/// because lookup failed). `pid == current_pid` is always trusted.
fn is_claude_process(pid: i64, expected_exec_path: &str, env: &LockEnv) -> bool {
    if !is_process_running(env.probe, pid) {
        return false;
    }
    if pid == env.current_pid {
        return true;
    }
    let Some(command) = env.probe.command_of(pid) else {
        return true;
    };
    if command.is_empty() {
        return true;
    }
    let normalized_command = command.to_lowercase();
    let normalized_exec_path = expected_exec_path.to_lowercase();
    normalized_command.contains("claude") || normalized_command.contains(&normalized_exec_path)
}

/// `pidLock.ts:164` -- a lock is active when the PID runs and looks like a
/// Claude process, with a 2h-old-mtime fallback double check.
pub fn is_lock_active(lock_file_path: &Path, env: &LockEnv) -> bool {
    let Some(content) = read_lock_content(lock_file_path) else {
        return false;
    };
    let pid = content.pid;
    let exec_path = content.exec_path.clone();

    if !is_process_running(env.probe, pid) {
        return false;
    }
    if !is_claude_process(pid, &exec_path, env) {
        (env.log)(&format!(
            "Lock PID {pid} is running but does not appear to be Claude - treating as stale"
        ));
        return false;
    }
    if let Ok(metadata) = fs::metadata(lock_file_path) {
        if let Ok(modified) = metadata.modified() {
            let age = env.now_ms - unix_ms(modified);
            if age > FALLBACK_STALE_MS {
                // Double-check that we can still see the process.
                if !is_process_running(env.probe, pid) {
                    return false;
                }
            }
        }
    }
    true
}

/// `pidLock.ts:210` -- atomic write: temp file (`.tmp.<pid>.<now>`), fsync,
/// rename over the target; temp file removed best-effort on any failure.
pub fn write_lock_file(
    lock_file_path: &Path,
    content: &VersionLockContent,
    env: &LockEnv,
) -> io::Result<()> {
    let temp_path = PathBuf::from(format!(
        "{}.tmp.{}.{}",
        lock_file_path.display(),
        env.current_pid,
        env.now_ms
    ));
    let text = match serde_json::to_string_pretty(content) {
        Ok(text) => text,
        Err(error) => return Err(io::Error::other(error)),
    };
    let written = (|| -> io::Result<()> {
        use std::io::Write;
        let mut file = fs::File::create(&temp_path)?;
        file.write_all(text.as_bytes())?;
        // `writeFileSync_DEPRECATED(..., { flush: true })`
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp_path, lock_file_path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(())
}

/// The legacy `release` closure: unlink only if the file still carries our
/// PID; every failure is a debug line, never an error.
#[derive(Debug)]
pub struct PidLockGuard {
    lock_file_path: PathBuf,
    version_name: String,
    current_pid: i64,
}

impl PidLockGuard {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn lock_file_path(&self) -> &Path {
        &self.lock_file_path
    }

    pub fn release(&self, log: &dyn Fn(&str)) {
        let current = read_lock_content(&self.lock_file_path);
        if current.map(|content| content.pid) != Some(self.current_pid) {
            return;
        }
        match fs::remove_file(&self.lock_file_path) {
            Ok(()) => log(&format!("Released PID lock for {}", self.version_name)),
            Err(error) => log(&format!(
                "Failed to release lock for {}: {}",
                self.version_name,
                io_error_text(&error)
            )),
        }
    }
}

/// Node `path.basename` semantics (win32 on Windows; the posix arm was deleted
/// with the non-Windows targets, round 120).
/// `Path::file_name` is NOT equivalent: it returns `None` for `..`/`.`/drive
/// roots, where Node returns `'..'`/`'.'`/`''`. Verified differentially
/// against live Node over the probe's adversarial table.
pub fn legacy_basename(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let bytes = path.as_bytes();
    let is_device_root = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    // Node skips a leading drive spec before scanning for the base name,
    // so `C:foo` -> `foo` and `C:` / `C:\\` -> `` (probe: case `C:foo`).
    let rest = if is_device_root { &path[2..] } else { path };
    let trimmed = rest.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    match trimmed.rfind(['/', '\\']) {
        Some(index) => trimmed[index + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// `pidLock.ts:238` -- returns the guard on success, `None` when an active
/// lock exists or the file cannot be written/verified.
pub fn try_acquire_lock(
    version_path: &Path,
    lock_file_path: &Path,
    env: &LockEnv,
) -> Option<PidLockGuard> {
    let version_name = legacy_basename(&version_path.to_string_lossy());

    if is_lock_active(lock_file_path, env) {
        let existing_pid = read_lock_content(lock_file_path).map(|content| content.pid);
        (env.log)(&format!(
            "Cannot acquire lock for {} - held by PID {}",
            version_name,
            existing_pid
                .map(|pid| pid.to_string())
                .unwrap_or_else(|| "undefined".to_string())
        ));
        return None;
    }

    let content = VersionLockContent {
        pid: env.current_pid,
        version: version_name.clone(),
        exec_path: env.current_exec_path.clone(),
        acquired_at: Some(env.now_ms),
    };

    if let Err(error) = write_lock_file(lock_file_path, &content, env) {
        (env.log)(&format!(
            "Failed to acquire lock for {}: {}",
            version_name,
            io_error_text(&error)
        ));
        return None;
    }

    // Verify we actually got the lock (race condition check). A vanished or
    // unreadable file reads as `None` and counts as losing the race.
    let verify = read_lock_content(lock_file_path);
    if verify.map(|c| c.pid) != Some(env.current_pid) {
        return None;
    }

    (env.log)(&format!(
        "Acquired PID lock for {} (PID {})",
        version_name, env.current_pid
    ));
    Some(PidLockGuard {
        lock_file_path: lock_file_path.to_path_buf(),
        version_name,
        current_pid: env.current_pid,
    })
}

/// `pidLock.ts:299` -- acquire and hold for the process lifetime. Legacy
/// registers exit/SIGINT/SIGTERM handlers; Rust has no equivalent hook, so the
/// caller keeps the guard and calls `release` during shutdown.
pub fn acquire_process_lifetime_lock(
    version_path: &Path,
    lock_file_path: &Path,
    env: &LockEnv,
) -> Option<PidLockGuard> {
    try_acquire_lock(version_path, lock_file_path, env)
}

/// `pidLock.ts:330` -- run `callback` under a lock; `false` when the lock is
/// held elsewhere, and the release always runs (including on unwind).
pub fn with_lock<F: FnOnce()>(
    version_path: &Path,
    lock_file_path: &Path,
    env: &LockEnv,
    callback: F,
) -> bool {
    let Some(guard) = try_acquire_lock(version_path, lock_file_path, env) else {
        return false;
    };
    struct Releaser<'a> {
        guard: &'a PidLockGuard,
        log: &'a dyn Fn(&str),
    }
    impl Drop for Releaser<'_> {
        fn drop(&mut self) {
            self.guard.release(self.log);
        }
    }
    let _releaser = Releaser {
        guard: &guard,
        log: env.log,
    };
    callback();
    true
}

/// `installer.ts:226-229` -- the retry backoff for a contended version lock:
/// `min(minTimeout * 2^(attempt-1), maxTimeout)`, with the legacy bases
/// (100/500ms for a plain attempt, 1000/5000ms once retries were requested).
pub fn version_lock_backoff_ms(attempt: u32, retries: u32) -> i64 {
    let (min_timeout, max_timeout) = if retries > 0 {
        (1000i64, 5000i64)
    } else {
        (100i64, 500i64)
    };
    let exponent = attempt.saturating_sub(1).min(20);
    (min_timeout.saturating_mul(1i64 << exponent)).min(max_timeout)
}

/// `installer.ts:1158` -- the non-fatal error a lost lock race produces.
fn log_lock_acquisition_error(version_path: &Path, log_error: &dyn Fn(&str)) {
    log_error(&format!(
        "NON-FATAL: Lock acquisition failed for {} (expected in multi-process scenarios)",
        version_path.display()
    ));
}

/// `installer.ts:181-298` -- `tryWithVersionLock`'s PID arm: `retries + 1`
/// attempts, exponential backoff between them, and the callback only ever runs
/// under the lock. `sleep` is injected so the schedule is testable without
/// waiting. The mtime-based (`proper-lockfile`) arm is not ported: PID-based
/// locking is the shipped path.
pub fn try_with_version_lock<F: FnMut()>(
    version_path: &Path,
    lock_file_path: &Path,
    retries: u32,
    env: &LockEnv,
    sleep: &dyn Fn(i64),
    mut callback: F,
) -> bool {
    let max_attempts = retries.saturating_add(1);
    for attempt in 1..=max_attempts {
        if with_lock(version_path, lock_file_path, env, || callback()) {
            return true;
        }
        if attempt < max_attempts {
            sleep(version_lock_backoff_ms(attempt, retries));
        }
    }
    log_lock_acquisition_error(version_path, env.log_error);
    false
}

/// `pidLock.ts:352` -- diagnostic listing; unreadable entries are skipped,
/// a missing directory is an empty list, any other readdir failure is an
/// error log plus an empty list.
pub fn get_all_lock_info(
    locks_dir: &Path,
    probe: &dyn ProcessProbe,
    log_error: &dyn Fn(&str),
) -> Vec<LockInfo> {
    let mut infos = Vec::new();
    let entries = match fs::read_dir(locks_dir) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                log_error(&io_error_text(&error));
            }
            return infos;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".lock") {
            continue;
        }
        let lock_file_path = locks_dir.join(&name);
        if let Some(content) = read_lock_content(&lock_file_path) {
            infos.push(LockInfo {
                version: content.version,
                pid: content.pid,
                is_process_running: is_process_running(probe, content.pid),
                exec_path: content.exec_path,
                acquired_at_ms: content.acquired_at,
                lock_file_path,
            });
        }
    }
    infos
}

/// `pidLock.ts:394` -- remove stale file locks and every legacy proper-lockfile
/// directory lock. Returns the number of entries removed.
pub fn cleanup_stale_locks(locks_dir: &Path, env: &LockEnv) -> i64 {
    let mut cleaned_count = 0i64;
    let entries = match fs::read_dir(locks_dir) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                (env.log_error)(&io_error_text(&error));
            }
            return 0;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".lock") {
            continue;
        }
        let lock_file_path = locks_dir.join(&name);
        let Ok(metadata) = fs::symlink_metadata(&lock_file_path) else {
            continue;
        };
        if metadata.is_dir() {
            // Legacy proper-lockfile directory lock -- always removed when
            // PID-based locking is enabled.
            if fs::remove_dir_all(&lock_file_path).is_ok() {
                cleaned_count += 1;
                (env.log)(&format!("Cleaned up legacy directory lock: {name}"));
            }
        } else if !is_lock_active(&lock_file_path, env) && fs::remove_file(&lock_file_path).is_ok()
        {
            cleaned_count += 1;
            (env.log)(&format!("Cleaned up stale lock: {name}"));
        }
    }
    cleaned_count
}

/// `pidLock.ts:299-324` -- `acquireProcessLifetimeLock` plus the
/// `process.on('exit'|'SIGINT'|'SIGTERM')` cleanup it registers. Rust has no
/// ambient exit hook, so the registration is an explicit registry: the CLI owns
/// one instance, acquires the running version through it, and calls
/// [`ProcessLifetimeLocks::release_all`] from its shutdown path. Dropping the
/// registry releases anything still held, which covers the early-return paths.
#[derive(Debug, Default)]
pub struct ProcessLifetimeLocks {
    held: std::cell::RefCell<Vec<PidLockGuard>>,
}

impl ProcessLifetimeLocks {
    pub fn new() -> Self {
        ProcessLifetimeLocks::default()
    }

    /// `false` when another process holds the lock (legacy registers nothing and
    /// logs the failure upstream).
    pub fn acquire(&self, version_path: &Path, lock_file_path: &Path, env: &LockEnv) -> bool {
        match acquire_process_lifetime_lock(version_path, lock_file_path, env) {
            Some(guard) => {
                self.held.borrow_mut().push(guard);
                true
            }
            None => false,
        }
    }

    /// Locks currently held for this process's lifetime.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn held_count(&self) -> usize {
        self.held.borrow().len()
    }

    /// The `cleanup` legacy runs on every exit signal. Each release re-checks
    /// ownership, so a lock another process has since taken is left alone, and
    /// no failure escapes shutdown.
    pub fn release_all(&self, log: &dyn Fn(&str)) {
        let held: Vec<PidLockGuard> = self.held.borrow_mut().drain(..).collect();
        for guard in held {
            guard.release(log);
        }
    }
}

impl Drop for ProcessLifetimeLocks {
    fn drop(&mut self) {
        for guard in self.held.get_mut().drain(..) {
            guard.release(&|_| {});
        }
    }
}

// ---------------------------------------------------------------------------
// installer.ts pure helpers
// ---------------------------------------------------------------------------

/// `installer.ts:74`.
pub const VERSION_RETENTION_COUNT: u32 = 2;

/// `installer.ts:111`.
pub fn get_binary_name(platform: &str) -> String {
    if platform.starts_with("win32") {
        "claude.exe".to_string()
    } else {
        "claude".to_string()
    }
}

/// `installer.ts:1186` -- orphaned staging entries and temp install files are
/// removable once their mtime is older than one hour.
pub const ORPHAN_AGE_MS: i64 = 60 * 60 * 1000;

/// `installer.ts:80` -- mtime-based stale window for version locks.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const LOCK_STALE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// `installer.ts:1197` -- `^claude\.exe\.old\.\d+$`.
pub fn is_windows_old_executable_name(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix("claude.exe.old.") else {
        return false;
    };
    !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit())
}

/// `installer.ts:1266` -- `{version}.tmp.{pid}.{timestamp}`.
pub fn is_orphaned_temp_install_name(name: &str) -> bool {
    let Some((stem, timestamp)) = name.rsplit_once('.') else {
        return false;
    };
    if timestamp.is_empty() || !timestamp.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let Some((stem, pid)) = stem.rsplit_once('.') else {
        return false;
    };
    !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()) && stem.ends_with(".tmp")
}

/// One entry in the versions directory, stat'ed once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionFile {
    pub name: String,
    pub path: PathBuf,
    pub mtime_ms: i64,
}

/// One `readdir` of the versions directory, partitioned exactly as legacy
/// does before it stats anything past the temp pattern.
#[derive(Debug, Default)]
pub struct VersionDirScan {
    pub versions: Vec<VersionFile>,
    pub temp_files: Vec<VersionFile>,
}

/// `installer.ts:1249-1316` -- readdir + stat, keeping only regular files.
/// A missing directory is an empty scan (legacy swallows ENOENT).
pub fn scan_version_dir(dir: &Path) -> io::Result<VersionDirScan> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(VersionDirScan::default());
        }
        Err(error) => return Err(error),
    };
    let mut scan = VersionDirScan::default();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = dir.join(&name);
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let file = VersionFile {
            name,
            path,
            mtime_ms: metadata.modified().map(unix_ms).unwrap_or(0),
        };
        if is_orphaned_temp_install_name(&file.name) {
            scan.temp_files.push(file);
        } else {
            scan.versions.push(file);
        }
    }
    Ok(scan)
}

fn resolved_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Path equality as the protected-set comparison sees it: the recorded path or
/// its resolved target.
pub fn version_paths_match(left: &Path, right: &Path) -> bool {
    left == right || resolved_path(left) == resolved_path(right)
}

/// `installer.ts:1345-1355` -- the running executable is protected only when it
/// lives inside the versions directory; caller-supplied paths are always
/// protected.
pub fn protected_version_paths(
    versions_dir: &Path,
    current_exe: Option<&Path>,
    extra: &[PathBuf],
) -> Vec<PathBuf> {
    let mut protected = extra.to_vec();
    if let Some(executable) = current_exe {
        let executable = resolved_path(executable);
        if executable.starts_with(resolved_path(versions_dir)) {
            protected.push(executable);
        }
    }
    protected
}

/// `installer.ts:1379-1381` -- newest first (stable on mtime ties, as the
/// legacy `Array.prototype.sort` is), protected entries removed, then the
/// first `retention` survivors are kept.
pub fn select_versions_to_delete(
    versions: &[VersionFile],
    protected: &[PathBuf],
    retention: usize,
) -> Vec<PathBuf> {
    let mut eligible: Vec<&VersionFile> = versions
        .iter()
        .filter(|file| {
            !protected
                .iter()
                .any(|path| version_paths_match(path, &file.path))
        })
        .collect();
    eligible.sort_by(|left, right| right.mtime_ms.cmp(&left.mtime_ms));
    eligible
        .into_iter()
        .skip(retention)
        .map(|file| file.path.clone())
        .collect()
}

/// `installer.ts:1184` result counters, one field per named legacy outcome.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct VersionCleanupOutcome {
    pub scanned: usize,
    pub deleted: Vec<PathBuf>,
    pub retained: Vec<PathBuf>,
    pub protected: Vec<PathBuf>,
    pub temp_files_removed: usize,
    pub failed: Vec<PathBuf>,
}

/// `installer.ts:1184-1444` -- the versions-directory half of
/// `cleanupOldVersions`: stale temp install files, protected versions
/// (running executable + caller list), retention, and per-file failures.
pub fn cleanup_old_versions(
    versions_dir: &Path,
    current_exe: Option<&Path>,
    extra_protected: &[PathBuf],
    retention: usize,
    now_ms: i64,
    orphan_age_ms: i64,
    log: &dyn Fn(&str),
) -> io::Result<VersionCleanupOutcome> {
    let scan = scan_version_dir(versions_dir)?;
    let protected = protected_version_paths(versions_dir, current_exe, extra_protected);
    let mut outcome = VersionCleanupOutcome {
        scanned: scan.versions.len(),
        protected: protected.clone(),
        ..VersionCleanupOutcome::default()
    };
    for file in &scan.temp_files {
        if file.mtime_ms >= now_ms - orphan_age_ms {
            continue;
        }
        match fs::remove_file(&file.path) {
            Ok(()) => {
                outcome.temp_files_removed += 1;
                log(&format!(
                    "Cleaned up orphaned temp install file: {}",
                    file.name
                ));
            }
            Err(_) => outcome.failed.push(file.path.clone()),
        }
    }
    for path in select_versions_to_delete(&scan.versions, &protected, retention) {
        match fs::remove_file(&path) {
            Ok(()) => outcome.deleted.push(path),
            Err(_) => outcome.failed.push(path),
        }
    }
    outcome.retained = scan
        .versions
        .iter()
        .map(|file| &file.path)
        .filter(|path| !outcome.deleted.contains(path))
        .cloned()
        .collect();
    Ok(outcome)
}

/// `installer.ts:1192-1213` -- Windows renames the old executable to
/// `claude.exe.old.{timestamp}` before copying; every such file is removed at
/// startup.
pub fn cleanup_windows_old_executables(executable_dir: &Path) -> io::Result<usize> {
    let entries = match fs::read_dir(executable_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut cleaned = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_windows_old_executable_name(&name) {
            continue;
        }
        if fs::remove_file(executable_dir.join(&name)).is_ok() {
            cleaned += 1;
        }
    }
    Ok(cleaned)
}

// ---------------------------------------------------------------------------
// installer.ts — paths, executable lifecycle, setup checks
// ---------------------------------------------------------------------------

/// `installer.ts:87` -- `{os}-{arch}` from `env.platform` + `process.arch`, with
/// the musl suffix on Linux. Only x64/arm64 are installable; any other arch is
/// the legacy `Unsupported architecture: {arch}` throw.
pub fn get_platform_string(os: &str, arch: &str, is_musl: bool) -> Result<String, String> {
    if arch != "x64" && arch != "arm64" {
        return Err(format!("Unsupported architecture: {arch}"));
    }
    if os == "linux" && is_musl {
        return Ok(format!("linux-{arch}-musl"));
    }
    Ok(format!("{os}-{arch}"))
}

/// `installer.ts:115` -- the four paths the installer owns. The XDG roots are
/// injected (`src/utils/xdg.ts`: `XDG_DATA_HOME` / `XDG_CACHE_HOME` /
/// `XDG_STATE_HOME`, defaulting under the home directory) instead of read from
/// the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseDirectories {
    pub versions: PathBuf,
    pub staging: PathBuf,
    pub locks: PathBuf,
    pub executable: PathBuf,
}

impl BaseDirectories {
    /// `installer.ts:115-132`.
    pub fn from_roots(
        data_home: &Path,
        cache_home: &Path,
        state_home: &Path,
        user_bin: &Path,
        platform: &str,
    ) -> Self {
        BaseDirectories {
            versions: data_home.join("claude").join("versions"),
            staging: cache_home.join("claude").join("staging"),
            locks: state_home.join("claude").join("locks"),
            executable: user_bin.join(get_binary_name(platform)),
        }
    }

    /// `installer.ts:832` -- `dirname(dirs.executable)`.
    pub fn local_bin_dir(&self) -> PathBuf {
        self.executable
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }
}

/// `installer.ts:134` -- a version file or the installed executable only counts
/// when it is a non-empty regular file. Legacy then calls `access(X_OK)`, which
/// on Windows passes for any readable file (executability is the `.exe`
/// extension), so type + size is the whole Windows rule.
pub fn is_possible_claude_binary(file_path: &Path) -> bool {
    match fs::metadata(file_path) {
        Ok(metadata) => metadata.is_file() && metadata.len() > 0,
        Err(_) => false,
    }
}

/// `installer.ts:490` -- `versionIsAvailable` is the same check on the version
/// file, which exists as a 0-byte placeholder before the download lands.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn version_is_available(install_path: &Path) -> bool {
    is_possible_claude_binary(install_path)
}

/// `installer.ts:623` -- `rmdir` only: a symlink (ENOTDIR), a populated bin
/// directory (ENOTEMPTY) and a missing path (ENOENT) are the normal outcomes
/// and stay silent; anything else is a debug line. Windows reports a plain file
/// as `ERROR_DIRECTORY` (267).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn remove_directory_if_empty(path: &Path, log: &dyn Fn(&str)) {
    match fs::remove_dir(path) {
        Ok(()) => log(&format!("Removed empty directory at {}", path.display())),
        Err(error) => {
            let expected = matches!(
                error.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::DirectoryNotEmpty
            ) || error.raw_os_error() == Some(267);
            if !expected {
                log(&format!(
                    "Could not remove directory at {}: {}",
                    path.display(),
                    io_error_text(&error)
                ));
            }
        }
    }
}

/// `installer.ts:639-723` -- the Windows arm of `updateSymlink`: the executable
/// is a copy, not a link. Equal sizes mean the same binary and skip the copy;
/// otherwise a running `.exe` is renamed to `{exe}.old.{now}`, the new file is
/// copied in, and a failed copy restores the old one. Returns whether a copy
/// happened; every failure is a log line plus `false`, as legacy's outer catch
/// reports it. The caller's `isPossibleClaudeBinary` re-check produces the
/// user-facing error.
pub fn update_executable(
    executable_path: &Path,
    target_path: &Path,
    now_ms: i64,
    log_error: &dyn Fn(&str),
) -> bool {
    let failure = |detail: &str| {
        log_error(&format!(
            "Failed to copy executable from {} to {}: {detail}",
            target_path.display(),
            executable_path.display()
        ));
    };
    if let Some(parent) = executable_path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            failure(&io_error_text(&error));
            return false;
        }
    }
    let existing = fs::metadata(executable_path).ok();
    let Some(existing) = existing else {
        return match fs::copy(target_path, executable_path) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                failure(&format!(
                    "Source file does not exist: {}",
                    target_path.display()
                ));
                false
            }
            Err(error) => {
                failure(&io_error_text(&error));
                false
            }
        };
    };
    // Sizes match: assume the same binary rather than reading a ~100MB file.
    if let Ok(target) = fs::metadata(target_path) {
        if target.len() == existing.len() {
            return false;
        }
    }
    let old_path = PathBuf::from(format!("{}.old.{now_ms}", executable_path.display()));
    if let Err(error) = fs::rename(executable_path, &old_path) {
        failure(&io_error_text(&error));
        return false;
    }
    match fs::copy(target_path, executable_path) {
        Ok(_) => {
            // A still-running image cannot be deleted on Windows; the startup
            // sweep (`cleanup_windows_old_executables`) collects the rest.
            let _ = fs::remove_file(&old_path);
            true
        }
        Err(copy_error) => {
            match fs::rename(&old_path, executable_path) {
                Ok(()) => failure(&io_error_text(&copy_error)),
                Err(restore_error) => {
                    let restore_text = io_error_text(&restore_error);
                    log_error(&format!("Failed to restore old executable: {restore_text}"));
                    failure(&format!("Failed to restore old executable: {restore_text}"));
                }
            }
            false
        }
    }
}

/// `path.resolve(dirname(link), target)` for a link target: lexical only, no
/// filesystem access (Node resolves `..` without following the path).
fn lexical_resolve(base: &Path, target: &Path) -> PathBuf {
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        base.join(target)
    };
    let mut resolved = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// `installer.ts:1018` -- the version the installed executable resolves to, or
/// `None` when it is missing, is not a link, or points at something that is not
/// a Claude binary (an npm JS shim is not one).
pub fn version_from_symlink(symlink_path: &Path) -> Option<PathBuf> {
    let target = fs::read_link(symlink_path).ok()?;
    let base = symlink_path.parent().unwrap_or(Path::new(""));
    let absolute = lexical_resolve(base, &target);
    if is_possible_claude_binary(&absolute) {
        Some(absolute)
    } else {
        None
    }
}

/// `installer.ts:1033` -- the lock name is `{locks}/{basename(versionPath)}.lock`.
pub fn lock_file_path_for_version(locks_dir: &Path, version_path: &Path) -> PathBuf {
    let version_name = legacy_basename(&version_path.to_string_lossy());
    locks_dir.join(format!("{version_name}.lock"))
}

/// `installer.ts:1218-1252` -- staging entries older than the orphan window are
/// deleted wholesale; a missing staging directory is 0. Per-entry failures are
/// ignored (a concurrent installer may have removed them already).
pub fn cleanup_staging_dirs(
    staging_dir: &Path,
    now_ms: i64,
    orphan_age_ms: i64,
    log: &dyn Fn(&str),
) -> io::Result<usize> {
    let entries = match fs::read_dir(staging_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if unix_ms(modified) >= now_ms - orphan_age_ms {
            continue;
        }
        if fs::remove_dir_all(&path).is_ok() {
            removed += 1;
            log(&format!(
                "Cleaned up old staging directory: {}",
                entry.file_name().to_string_lossy()
            ));
        }
    }
    Ok(removed)
}

/// `installer.ts:1356-1378` -- a version another process holds a live PID lock
/// on is protected from retention cleanup. Legacy runs this only when PID-based
/// locking is enabled; the caller applies that gate and splices the result into
/// [`cleanup_old_versions`]'s `extra_protected`.
pub fn protected_by_active_locks(
    versions: &[VersionFile],
    locks_dir: &Path,
    env: &LockEnv,
) -> Vec<PathBuf> {
    versions
        .iter()
        .filter(|file| is_lock_active(&lock_file_path_for_version(locks_dir, &file.path), env))
        .map(|file| resolved_path(&file.path))
        .collect()
}

/// `installer.ts:1345-1378` -- the whole protected set `cleanupOldVersions`
/// builds before it sorts: the running executable when it lives in the versions
/// directory, the version the installed executable resolves to, and every
/// version another process holds a live lock on. Pass the result as
/// [`cleanup_old_versions`]'s `extra_protected`.
pub fn version_cleanup_protected(
    dirs: &BaseDirectories,
    versions: &[VersionFile],
    current_exe: Option<&Path>,
    env: &LockEnv,
) -> Vec<PathBuf> {
    let mut protected = protected_version_paths(&dirs.versions, current_exe, &[]);
    if let Some(target) = version_from_symlink(&dirs.executable) {
        protected.push(target);
    }
    protected.extend(protected_by_active_locks(versions, &dirs.locks, env));
    protected
}

/// `installer.ts:81` -- `SetupMessage.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SetupMessageType {
    Path,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Alias,
    Info,
    Error,
}

impl SetupMessageType {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(&self) -> &'static str {
        match self {
            SetupMessageType::Path => "path",
            SetupMessageType::Alias => "alias",
            SetupMessageType::Info => "info",
            SetupMessageType::Error => "error",
        }
    }
}

/// `installer.ts:81` -- one setup diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupMessage {
    pub message: String,
    pub user_action_required: bool,
    pub message_type: SetupMessageType,
}

/// Everything `checkInstall` reads from the ambient process, injected.
pub struct CheckInstallInput<'a> {
    pub force: bool,
    /// `process.env.DISABLE_INSTALLATION_CHECKS`.
    pub installation_checks_disabled: Option<&'a str>,
    /// `getCurrentInstallationType()`: `native`, `package-manager`,
    /// `npm-local`, `npm-global`, `development`, ...
    pub installation_type: &'a str,
    /// `config.installMethod`.
    pub config_install_method: Option<&'a str>,
    /// `installer.getPlatform()` -- the `win32-x64` namespace, not
    /// `src/utils/platform.ts`'s short names.
    pub platform: &'a str,
    pub dirs: &'a BaseDirectories,
    /// `process.env.PATH`.
    pub path_env: Option<&'a str>,
    /// `getShellConfigPaths()[getShellType()]`, for the Unix PATH hint.
    pub shell_config_path: Option<&'a str>,
    /// `homedir()`, abbreviated to `~` in that hint.
    pub home_dir: Option<&'a str>,
}

/// `path.resolve` is lexical: it folds `.`/`..` and repeated separators and
/// drops a trailing separator. Both operands are directory paths, so a
/// component-wise rewrite reproduces it without touching the filesystem. JS
/// compares Windows paths case-insensitively here, hence the ASCII lowercase.
fn normalize_path_for_compare(path: &str, is_windows: bool) -> String {
    let separator = if is_windows { '\\' } else { '/' };
    let mut root = String::new();
    let mut body = path;
    if is_windows
        && body.len() >= 2
        && body.as_bytes()[1] == b':'
        && body.as_bytes()[0].is_ascii_alphabetic()
    {
        root.push_str(&body[..2].to_ascii_uppercase());
        body = &body[2..];
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in body.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let joined = segments.join(&separator.to_string());
    let absolute = path.starts_with(['/', '\\']) || !root.is_empty();
    let normalized = match (root.is_empty(), absolute) {
        (true, true) => format!("{separator}{joined}"),
        (true, false) => joined,
        (false, _) => format!("{root}{separator}{joined}"),
    };
    if is_windows {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

/// `installer.ts:800-940` -- `checkInstall`: the setup diagnostics a user sees
/// when `installMethod` is native. Pure over the injected paths/env; the only
/// filesystem reads are the bin directory, the executable (or its link target)
/// and nothing else.
///
/// The Windows arm is selected by `platform.starts_with("win32")`, and on this
/// target `get_platform_string` can only produce `win32-<arch>` (`env.platform`
/// is `win32`/`darwin`), so a shipped Windows binary never reaches the Unix
/// hint below: no `~/.local/bin`, no shell-config file, no `export` line. That
/// arm stays for parity and is driven in tests through the platform string,
/// exactly like the Linux package-manager probes.
pub fn check_install(input: &CheckInstallInput) -> Vec<SetupMessage> {
    // Skip all installation checks if disabled via environment variable.
    if is_env_truthy(input.installation_checks_disabled) {
        return Vec::new();
    }
    // Dev builds must not warn because of a config left by a native install.
    if input.installation_type == "development" {
        return Vec::new();
    }
    let should_check_native = input.force
        || input.installation_type == "native"
        || input.config_install_method == Some("native");
    if !should_check_native {
        return Vec::new();
    }

    let dirs = input.dirs;
    let local_bin_dir = dirs.local_bin_dir();
    let is_windows = input.platform.starts_with("win32");
    let mut messages: Vec<SetupMessage> = Vec::new();
    let error = |message: String| SetupMessage {
        message,
        user_action_required: true,
        message_type: SetupMessageType::Error,
    };

    if !local_bin_dir.exists() {
        messages.push(error(format!(
            "installMethod is native, but directory {} does not exist",
            local_bin_dir.display()
        )));
    }

    if is_windows {
        // Windows keeps a copied executable, not a symlink.
        if !is_possible_claude_binary(&dirs.executable) {
            messages.push(error(format!(
                "installMethod is native, but claude command is missing or invalid at {}",
                dirs.executable.display()
            )));
        }
    } else {
        // readlink directly: ENOENT means missing, EINVAL means "exists but is
        // not a symlink", which falls back to the regular-binary check.
        match fs::read_link(&dirs.executable) {
            Ok(target) => {
                let absolute = lexical_resolve(&local_bin_dir, &target);
                if !is_possible_claude_binary(&absolute) {
                    messages.push(error(format!(
                        "Claude symlink points to missing or invalid binary: {}",
                        target.display()
                    )));
                }
            }
            Err(read_error) if read_error.kind() == io::ErrorKind::NotFound => {
                messages.push(error(format!(
                    "installMethod is native, but claude command not found at {}",
                    dirs.executable.display()
                )));
            }
            Err(_) => {
                if !is_possible_claude_binary(&dirs.executable) {
                    messages.push(error(format!(
                        "{} exists but is not a valid Claude binary",
                        dirs.executable.display()
                    )));
                }
            }
        }
    }

    let bin_dir_text = local_bin_dir.to_string_lossy().into_owned();
    let expected = normalize_path_for_compare(&bin_dir_text, is_windows);
    let in_current_path = input
        .path_env
        .unwrap_or("")
        .split(if is_windows { ';' } else { ':' })
        .any(|entry| normalize_path_for_compare(entry, is_windows) == expected);

    if !in_current_path {
        let message = if is_windows {
            let windows_bin_path = bin_dir_text.replace('/', "\\");
            format!(
                "Native installation exists but {windows_bin_path} is not in your PATH. Add it by opening: System Properties → Environment Variables → Edit User PATH → New → Add the path above. Then restart your terminal."
            )
        } else {
            let display_path = match input.shell_config_path {
                Some(config_file) => match input.home_dir {
                    Some(home) if !home.is_empty() => config_file.replacen(home, "~", 1),
                    _ => config_file.to_string(),
                },
                None => "your shell config file".to_string(),
            };
            format!(
                "Native installation exists but ~/.local/bin is not in your PATH. Run:\n\necho 'export PATH=\"$HOME/.local/bin:$PATH\"' >> {display_path} && source {display_path}"
            )
        };
        messages.push(SetupMessage {
            message,
            user_action_required: true,
            message_type: SetupMessageType::Path,
        });
    }

    messages
}

/// `installer.ts:1048-1156` -- lock the running version, but only when the
/// executable lives inside the versions directory (a global npm or package
/// manager install is not ours to lock, and legacy treats a lock failure as
/// non-fatal). Legacy compares with `execPath.includes(versionsDir)`; the path
/// form is stricter only for a prefix that merely contains the directory name.
pub fn lock_current_version(
    dirs: &BaseDirectories,
    current_exe: &Path,
    env: &LockEnv,
) -> Option<PidLockGuard> {
    let executable = resolved_path(current_exe);
    if !executable.starts_with(resolved_path(&dirs.versions)) {
        return None;
    }
    let lock_file_path = lock_file_path_for_version(&dirs.locks, &executable);
    if let Some(parent) = lock_file_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    acquire_process_lifetime_lock(&executable, &lock_file_path, env)
}

/// `installer.ts:1171` -- `--force` bypasses a stale lock by unlinking it. Any
/// failure is a debug line: the caller tries to acquire the lock regardless.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn force_remove_lock(lock_file_path: &Path, log: &dyn Fn(&str)) {
    match fs::remove_file(lock_file_path) {
        Ok(()) => log(&format!(
            "Force-removed lock file at {}",
            lock_file_path.display()
        )),
        Err(error) => log(&format!(
            "Failed to force-remove lock file: {}",
            io_error_text(&error)
        )),
    }
}

/// `installer.ts:1446` -- an npm-managed target is a `.js` file or lives under
/// `node_modules`. A symlink is resolved first; a broken link or a missing path
/// is "not npm-managed" (legacy's caller catches the lstat throw and returns).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_npm_symlink(executable_path: &Path) -> bool {
    let metadata = match fs::symlink_metadata(executable_path) {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };
    let target = if metadata.file_type().is_symlink() {
        fs::canonicalize(executable_path).unwrap_or_else(|_| executable_path.to_path_buf())
    } else {
        executable_path.to_path_buf()
    };
    let text = target.to_string_lossy();
    text.ends_with(".js") || text.contains("node_modules")
}

/// `installer.ts:1465` -- remove the native executable copy/link when switching
/// away from a native install, never an npm-managed one. A missing file is a
/// no-op.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn remove_installed_symlink(executable: &Path, log: &dyn Fn(&str), log_error: &dyn Fn(&str)) {
    if is_npm_symlink(executable) {
        log(&format!(
            "Skipping removal of {} - appears to be npm-managed",
            executable.display()
        ));
        return;
    }
    match fs::remove_file(executable) {
        Ok(()) => log(&format!(
            "Removed claude symlink at {}",
            executable.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => log_error(&format!(
            "Failed to remove claude symlink: {}",
            io_error_text(&error)
        )),
    }
}

// ---------------------------------------------------------------------------
// download.ts — latest-version resolution (the head of the install chain)
// ---------------------------------------------------------------------------

/// `download.ts:25-26`.
pub const GCS_BUCKET_URL: &str = "https://storage.googleapis.com/claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/claude-code-releases";

/// The 30s text GET `getLatestVersionFromBinaryRepo` performs
/// (`download.ts:81-85`, `timeout: 30000, responseType: 'text'`).
pub trait VersionFetch {
    /// The response body, or the transport/status error text. Legacy records
    /// both network and non-2xx failures through the same axios rejection.
    fn get_text(&self, url: &str) -> Result<String, String>;
}

/// Production fetch: a blocking reqwest GET with the 30s deadline. The
/// install-path caller that constructs it is peer-owned (`update_command.rs`
/// uses its own npm query today), so the type is exercised through the
/// [`VersionFetch`] seam until that call site lands.
#[allow(dead_code)]
pub struct HttpVersionFetch;

impl VersionFetch for HttpVersionFetch {
    fn get_text(&self, url: &str) -> Result<String, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|error| error.to_string())?;
        let response = client.get(url).send().map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "Request failed with status code {}",
                response.status().as_u16()
            ));
        }
        response.text().map_err(|error| error.to_string())
    }
}

/// `download.ts:74-110` — `getLatestVersionFromBinaryRepo`: GET
/// `{baseUrl}/{channel}`, trim the body, and wrap any failure as
/// `Failed to fetch version from {url}: {message}`.
pub fn get_latest_version_from_binary_repo<F: VersionFetch + ?Sized>(
    fetch: &F,
    channel: &str,
    base_url: &str,
) -> Result<String, String> {
    let url = format!("{base_url}/{channel}");
    match fetch.get_text(&url) {
        Ok(text) => Ok(js_trim(&text).to_string()),
        Err(message) => Err(format!("Failed to fetch version from {url}: {message}")),
    }
}

/// JS `/^v?\d+\.\d+\.\d+(-\S+)?$/` (`download.ts:115`).
fn is_direct_version(value: &str) -> bool {
    let core = value.strip_prefix('v').unwrap_or(value);
    let (core, suffix) = match core.split_once('-') {
        Some((core, suffix)) => (core, Some(suffix)),
        None => (core, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let numeric = parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    let suffix_ok =
        suffix.is_none_or(|suffix| !suffix.is_empty() && !suffix.chars().any(char::is_whitespace));
    numeric && suffix_ok
}

/// `download.ts:112-147` — `getLatestVersion`, the external (GCS) half. A
/// direct version passes through with its `v` stripped; `99.99.*` is reserved
/// for the smoke-test fixtures and rejected unless the build defines
/// `ALLOW_TEST_VERSIONS` (statically false in shipped builds). The
/// `USER_TYPE === 'ant'` Artifactory route is not reachable in this build
/// (`USER_TYPE` is never `ant`), so the GCS route is the whole Windows path.
pub fn get_latest_version<F: VersionFetch + ?Sized>(
    fetch: &F,
    channel_or_version: &str,
    allow_test_versions: bool,
) -> Result<String, String> {
    if is_direct_version(channel_or_version) {
        let normalized = channel_or_version
            .strip_prefix('v')
            .unwrap_or(channel_or_version);
        if normalized.starts_with("99.99.") && !allow_test_versions {
            return Err(format!(
                "Version {normalized} is not available for installation. Use 'stable' or 'latest'."
            ));
        }
        return Ok(normalized.to_string());
    }

    if channel_or_version != "stable" && channel_or_version != "latest" {
        return Err(format!(
            "Invalid channel: {channel_or_version}. Use 'stable' or 'latest'"
        ));
    }

    get_latest_version_from_binary_repo(fetch, channel_or_version, GCS_BUCKET_URL)
}

// ---------------------------------------------------------------------------
// packageManagers.ts
// ---------------------------------------------------------------------------

/// `src/utils/platform.ts:7` -- restricted to the identities this port can
/// observe. Legacy's `getPlatform()` returns `"windows"` at its second branch
/// on win32 (`src/utils/platform.ts:17-19`) and the port builds only on
/// Windows, so `"macos"`, `"wsl"` and `"linux"` are never produced here; they
/// fall into `Unknown` like any other foreign string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Unknown,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::Unknown => "unknown",
        }
    }

    pub fn from_str(value: &str) -> Platform {
        match value {
            "windows" => Platform::Windows,
            _ => Platform::Unknown,
        }
    }
}

/// `packageManagers.ts:11`. The macOS/Linux variants stay because
/// `update_command.rs` matches them and these strings are consumer-visible
/// (update notices). On a Windows host only `Winget`/`Mise`/`Asdf`/`Unknown`
/// can be produced; `get_package_manager_for` constructs the rest when driven
/// with a foreign platform string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Homebrew,
    Winget,
    Pacman,
    Deb,
    Rpm,
    Apk,
    Mise,
    Asdf,
    Unknown,
}

impl PackageManager {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(&self) -> &'static str {
        match self {
            PackageManager::Homebrew => "homebrew",
            PackageManager::Winget => "winget",
            PackageManager::Pacman => "pacman",
            PackageManager::Deb => "deb",
            PackageManager::Rpm => "rpm",
            PackageManager::Apk => "apk",
            PackageManager::Mise => "mise",
            PackageManager::Asdf => "asdf",
            PackageManager::Unknown => "unknown",
        }
    }
}

/// `packageManagers.ts:29` -- the two `ID`/`ID_LIKE` fields; unreadable
/// `/etc/os-release` is `None` and callers fall through to exec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsRelease {
    pub id: String,
    pub id_like: Vec<String>,
}

/// Default source path (`packageManagers.ts:32`).
pub const DEFAULT_OS_RELEASE_PATH: &str = "/etc/os-release";

/// The ECMAScript `\s` set (WhiteSpace + LineTerminator). Rust's regex `\s` is
/// the Unicode White_Space property, which differs at U+0085 (in Rust's set,
/// not JS's); the ported regexes use this explicit class instead.
const JS_WS_CLASS: &str = "\t\n\x0B\x0C\r \u{00A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

fn os_release_regexes() -> &'static (Regex, Regex) {
    static REGEXES: OnceLock<(Regex, Regex)> = OnceLock::new();
    REGEXES.get_or_init(|| {
        let id = Regex::new(&format!(
            "^ID=[\"']?([^{ws}]+?)[\"']?[{ws}]*$",
            ws = JS_WS_CLASS
        ))
        .expect("os-release ID regex");
        let id_like = Regex::new(&format!(
            "^ID_LIKE=[\"']?(.+?)[\"']?[{ws}]*$",
            ws = JS_WS_CLASS
        ))
        .expect("os-release ID_LIKE regex");
        (id, id_like)
    })
}

/// JS `/m` treats `\n`, `\r`, U+2028 and U+2029 as line terminators; the port
/// splits on all four and anchors per piece, which is exactly what `^`/`$`
/// with the `m` flag match.
fn split_js_lines(content: &str) -> impl Iterator<Item = &str> {
    content.split(|c| c == '\n' || c == '\r' || c == '\u{2028}' || c == '\u{2029}')
}

/// `packageManagers.ts:29` -- first match wins per field; missing fields are
/// `''` / `[]`. `ID_LIKE` splits on a single space (no whitespace collapsing).
pub fn parse_os_release(content: &str) -> OsRelease {
    let (id_re, id_like_re) = os_release_regexes();
    let mut id = String::new();
    let mut id_like = Vec::new();
    let mut found_id = false;
    let mut found_like = false;
    for line in split_js_lines(content) {
        if !found_id {
            if let Some(captures) = id_re.captures(line) {
                id = captures[1].to_string();
                found_id = true;
            }
        }
        if !found_like {
            if let Some(captures) = id_like_re.captures(line) {
                id_like = captures[1].split(' ').map(str::to_string).collect();
                found_like = true;
            }
        }
        if found_id && found_like {
            break;
        }
    }
    OsRelease { id, id_like }
}

/// Read + parse `/etc/os-release` (lossy UTF-8, any failure -> `None`).
/// Callers pass the path so tests never depend on the host's real file.
pub fn read_os_release(path: &Path) -> Option<OsRelease> {
    let bytes = fs::read(path).ok()?;
    let content = String::from_utf8_lossy(&bytes);
    Some(parse_os_release(&content))
}

/// `packageManagers.ts:45` -- the distro-family gate every Linux probe applies
/// before it execs anything.
pub fn is_distro_family(os_release: &OsRelease, families: &[&str]) -> bool {
    families.contains(&os_release.id.as_str())
        || os_release
            .id_like
            .iter()
            .any(|like| families.contains(&like.as_str()))
}

/// `packageManagers.ts:62` -- mise installs to `~/.local/share/mise/installs/`.
/// JS `/i` without `/u` folds ASCII only, so the port lowercases ASCII and
/// matches the lowercase pattern (Unicode lookalikes like U+216F stay put).
pub fn detect_mise(exec_path: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern =
        PATTERN.get_or_init(|| Regex::new(r"[/\\]mise[/\\]installs[/\\]").expect("mise pattern"));
    pattern.is_match(&exec_path.to_ascii_lowercase())
}

/// `packageManagers.ts:81` -- asdf installs to `~/.asdf/installs/`; the dot is
/// optional in the pattern (`\.?asdf`).
pub fn detect_asdf(exec_path: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = PATTERN
        .get_or_init(|| Regex::new(r"[/\\]\.?asdf[/\\]installs[/\\]").expect("asdf pattern"));
    pattern.is_match(&exec_path.to_ascii_lowercase())
}

/// `packageManagers.ts:103` -- a Homebrew *cask* install (`/Caskroom/`), which
/// is what distinguishes it from an npm-global install under a Homebrew prefix.
/// macOS/Linux/WSL only, so Windows never matches.
pub fn detect_homebrew(platform: &str, exec_path: &str) -> bool {
    if platform != "macos" && platform != "linux" && platform != "wsl" {
        return false;
    }
    exec_path.contains("/Caskroom/")
}

fn winget_path_matches(exec_path: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        Regex::new(r"microsoft[/\\]winget[/\\](packages|links)").expect("winget pattern")
    });
    pattern.is_match(&exec_path.to_ascii_lowercase())
}

/// `packageManagers.ts:133` -- Windows only; `microsoft[/\\]winget[/\\]`
/// followed by `packages` or `links`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn detect_winget(platform: Platform, exec_path: &str) -> bool {
    platform == Platform::Windows && winget_path_matches(exec_path)
}

/// `execFileNoThrow(program, args, { timeout: 5000 })` + the legacy success
/// rule: exit code 0 with non-empty stdout, logged with the trimmed output.
fn query_package_owner(
    runner: &dyn CommandRunner,
    program: &str,
    args: &[&str],
    label: &str,
    log: &dyn Fn(&str),
) -> bool {
    let result = runner.run(program, args, 5000);
    if result.code == 0 && !result.stdout.is_empty() {
        log(&format!(
            "Detected {label} installation: {}",
            js_trim(&result.stdout)
        ));
        return true;
    }
    false
}

/// `packageManagers.ts:167` -- Arch family first: on Debian `pacman` in PATH is
/// the game, not the package manager. An unreadable `/etc/os-release` is the
/// conservative fallthrough to the query.
pub fn detect_pacman(
    platform: &str,
    os_release: Option<&OsRelease>,
    exec_path: &str,
    runner: &dyn CommandRunner,
    log: &dyn Fn(&str),
) -> bool {
    if platform != "linux" {
        return false;
    }
    if let Some(os_release) = os_release {
        if !is_distro_family(os_release, &["arch"]) {
            return false;
        }
    }
    query_package_owner(runner, "pacman", &["-Qo", exec_path], "pacman", log)
}

/// `packageManagers.ts:200` -- `dpkg -S <execPath>`.
pub fn detect_deb(
    platform: &str,
    os_release: Option<&OsRelease>,
    exec_path: &str,
    runner: &dyn CommandRunner,
    log: &dyn Fn(&str),
) -> bool {
    if platform != "linux" {
        return false;
    }
    if let Some(os_release) = os_release {
        if !is_distro_family(os_release, &["debian"]) {
            return false;
        }
    }
    query_package_owner(runner, "dpkg", &["-S", exec_path], "deb", log)
}

/// `packageManagers.ts:233` -- `rpm -qf <execPath>`.
pub fn detect_rpm(
    platform: &str,
    os_release: Option<&OsRelease>,
    exec_path: &str,
    runner: &dyn CommandRunner,
    log: &dyn Fn(&str),
) -> bool {
    if platform != "linux" {
        return false;
    }
    if let Some(os_release) = os_release {
        if !is_distro_family(os_release, &["fedora", "rhel", "suse"]) {
            return false;
        }
    }
    query_package_owner(runner, "rpm", &["-qf", exec_path], "rpm", log)
}

/// `packageManagers.ts:267` -- `apk info --who-owns <execPath>`.
pub fn detect_apk(
    platform: &str,
    os_release: Option<&OsRelease>,
    exec_path: &str,
    runner: &dyn CommandRunner,
    log: &dyn Fn(&str),
) -> bool {
    if platform != "linux" {
        return false;
    }
    if let Some(os_release) = os_release {
        if !is_distro_family(os_release, &["alpine"]) {
            return false;
        }
    }
    query_package_owner(
        runner,
        "apk",
        &["info", "--who-owns", exec_path],
        "apk",
        log,
    )
}

/// Everything the package-manager detections need from the ambient process,
/// injected.
pub struct DetectionEnv<'a> {
    pub platform: Platform,
    /// `process.execPath || process.argv[0] || ''`.
    pub exec_path: String,
    /// The memoized `getOsRelease()` value: `None` when unreadable, which makes
    /// the Linux probes fall through to their exec (legacy's conservative arm).
    pub os_release: Option<OsRelease>,
    /// `execFileNoThrow`, used by the pacman/apk/deb/rpm probes.
    pub runner: &'a dyn CommandRunner,
    /// `logForDebugging`.
    pub log: &'a dyn Fn(&str),
}

/// `packageManagers.ts:302` -- the exact legacy order: homebrew, winget, mise,
/// asdf, pacman, apk, deb, rpm, unknown. `platform` is
/// `src/utils/platform.ts`'s `getPlatform()` string (`windows`/`macos`/`linux`/
/// `wsl`/`unknown`). Only the path arms can fire on a Windows host; the Linux
/// arms are gated here and driven through the injected runner.
pub fn get_package_manager_for(
    platform: &str,
    exec_path: &str,
    os_release: Option<&OsRelease>,
    runner: &dyn CommandRunner,
    log: &dyn Fn(&str),
) -> PackageManager {
    if detect_homebrew(platform, exec_path) {
        log(&format!("Detected Homebrew cask installation: {exec_path}"));
        return PackageManager::Homebrew;
    }
    if platform == "windows" && winget_path_matches(exec_path) {
        log(&format!("Detected winget installation: {exec_path}"));
        return PackageManager::Winget;
    }
    if detect_mise(exec_path) {
        log(&format!("Detected mise installation: {exec_path}"));
        return PackageManager::Mise;
    }
    if detect_asdf(exec_path) {
        log(&format!("Detected asdf installation: {exec_path}"));
        return PackageManager::Asdf;
    }
    if detect_pacman(platform, os_release, exec_path, runner, log) {
        return PackageManager::Pacman;
    }
    if detect_apk(platform, os_release, exec_path, runner, log) {
        return PackageManager::Apk;
    }
    if detect_deb(platform, os_release, exec_path, runner, log) {
        return PackageManager::Deb;
    }
    if detect_rpm(platform, os_release, exec_path, runner, log) {
        return PackageManager::Rpm;
    }
    PackageManager::Unknown
}

/// `packageManagers.ts:302` via [`DetectionEnv`]. `Platform` only carries the
/// identities this build can observe, so a Windows process reaches the same
/// answer legacy does; the foreign arms are reachable through
/// [`get_package_manager_for`].
pub fn get_package_manager(env: &DetectionEnv) -> PackageManager {
    get_package_manager_for(
        env.platform.as_str(),
        &env.exec_path,
        env.os_release.as_ref(),
        env.runner,
        env.log,
    )
}

/// `lodash memoize` equivalent for the final answer: one detection per
/// instance, however many calls arrive. Legacy's cache is per-process; the CLI
/// should own one detector.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PackageManagerDetector<'a> {
    env: &'a DetectionEnv<'a>,
    cached: std::cell::RefCell<Option<PackageManager>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl<'a> PackageManagerDetector<'a> {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(env: &'a DetectionEnv<'a>) -> Self {
        PackageManagerDetector {
            env,
            cached: std::cell::RefCell::new(None),
        }
    }

    pub fn get(&self) -> PackageManager {
        if let Some(cached) = *self.cached.borrow() {
            return cached;
        }
        let detected = get_package_manager(self.env);
        *self.cached.borrow_mut() = Some(detected);
        detected
    }
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};

    // -- shared test infrastructure ----------------------------------------

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "claudex-native-installer-{}-{tag}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            TempDir { path }
        }

        fn join(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[derive(Default)]
    struct FakeProbe {
        alive: RefCell<Vec<i64>>,
        commands: RefCell<HashMap<i64, Option<String>>>,
        /// When non-empty, consumed front-first before consulting `alive`.
        running_script: RefCell<VecDeque<bool>>,
        command_calls: Cell<u32>,
    }

    impl FakeProbe {
        fn with_alive(pids: &[i64]) -> Self {
            let probe = FakeProbe::default();
            probe.alive.borrow_mut().extend_from_slice(pids);
            probe
        }

        fn with_command(self, pid: i64, command: Option<&str>) -> Self {
            self.commands
                .borrow_mut()
                .insert(pid, command.map(str::to_string));
            self
        }

        fn script_running(&self, sequence: &[bool]) {
            self.running_script.borrow_mut().extend(sequence);
        }
    }

    impl ProcessProbe for FakeProbe {
        fn is_running(&self, pid: i64) -> bool {
            let mut script = self.running_script.borrow_mut();
            if let Some(next) = script.pop_front() {
                return next;
            }
            self.alive.borrow().contains(&pid)
        }

        fn command_of(&self, pid: i64) -> Option<String> {
            self.command_calls.set(self.command_calls.get() + 1);
            self.commands.borrow().get(&pid).cloned().flatten()
        }
    }

    #[derive(Default)]
    struct TestLog {
        debug: RefCell<Vec<String>>,
        errors: RefCell<Vec<String>>,
    }

    fn debug_closure(log: &TestLog) -> impl Fn(&str) + '_ {
        move |line: &str| log.debug.borrow_mut().push(line.to_string())
    }

    fn error_closure(log: &TestLog) -> impl Fn(&str) + '_ {
        move |line: &str| log.errors.borrow_mut().push(line.to_string())
    }

    const CURRENT_PID: i64 = 4242;
    const NOW_MS: i64 = 1_700_000_000_000;
    const FAKE_EXEC_PATH: &str = "C:\\opt\\claude\\claude.exe";

    fn lock_env<'a>(
        probe: &'a FakeProbe,
        log: &'a dyn Fn(&str),
        log_error: &'a dyn Fn(&str),
    ) -> LockEnv<'a> {
        LockEnv {
            probe,
            current_pid: CURRENT_PID,
            current_exec_path: FAKE_EXEC_PATH.to_string(),
            now_ms: NOW_MS,
            log,
            log_error,
        }
    }

    fn write_raw(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
    }

    fn lock_json(pid: i64, version: &str, exec_path: &str) -> String {
        format!(r#"{{"pid":{pid},"version":"{version}","execPath":{exec_path:?}}}"#)
    }

    fn real_now_ms() -> i64 {
        unix_ms(std::time::SystemTime::now())
    }

    // -- env gates ----------------------------------------------------------

    #[test]
    fn env_truthy_matches_legacy_table() {
        for value in [
            "1", "true", "yes", "on", "TRUE", "Yes", "ON", " true ", "\ttrue\n",
        ] {
            assert!(is_env_truthy(Some(value)), "{value:?} should be truthy");
        }
        for value in ["", "0", "false", "no", "off", "tru", "y", "enable"] {
            assert!(
                !is_env_truthy(Some(value)),
                "{value:?} should not be truthy"
            );
        }
        // '1 ' IS truthy: JS trim runs before the set lookup.
        assert!(is_env_truthy(Some("1 ")));
        assert!(!is_env_truthy(None));
    }

    #[test]
    fn env_defined_falsy_matches_legacy_table() {
        for value in ["0", "false", "no", "off", "FALSE", " No ", "\r0\u{00A0}"] {
            assert!(
                is_env_defined_falsy(Some(value)),
                "{value:?} should be defined-falsy"
            );
        }
        for value in ["", "1", "true", "yes", "on", "nope", "00"] {
            assert!(
                !is_env_defined_falsy(Some(value)),
                "{value:?} should not be defined-falsy"
            );
        }
        assert!(!is_env_defined_falsy(None));
    }

    #[test]
    fn env_gates_js_trim_edge_cases() {
        // U+FEFF is stripped by JS trim (NBSP too); U+0085 is NOT in JS's set.
        assert!(is_env_truthy(Some("\u{FEFF}true")));
        assert!(is_env_truthy(Some("\u{00A0}on\u{3000}")));
        assert!(!is_env_truthy(Some("true\u{0085}")));
        assert!(!is_env_defined_falsy(Some("false\u{0085}")));
        assert!(is_env_defined_falsy(Some("\u{2028}off\u{2029}")));
    }

    #[test]
    fn pid_locking_gate_env_wins_over_growthbook() {
        assert!(is_pid_based_locking_enabled(Some("true"), false));
        assert!(!is_pid_based_locking_enabled(Some("false"), true));
        assert!(is_pid_based_locking_enabled(None, true));
        assert!(!is_pid_based_locking_enabled(None, false));
        // Unrecognized values fall through to the gate.
        assert!(is_pid_based_locking_enabled(Some("maybe"), true));
        assert!(!is_pid_based_locking_enabled(Some("maybe"), false));
    }

    // -- read_lock_content --------------------------------------------------

    #[test]
    fn read_lock_content_accepts_valid_file() {
        let dir = TempDir::new("read-valid");
        let path = dir.join("v1.lock");
        write_raw(
            &path,
            r#"{"pid":1234,"version":"1.2.3","execPath":"C:\\x\\claude.exe","acquiredAt":1700000000000}"#,
        );
        let content = read_lock_content(&path).unwrap();
        assert_eq!(content.pid, 1234);
        assert_eq!(content.version, "1.2.3");
        assert_eq!(content.exec_path, "C:\\x\\claude.exe");
        assert_eq!(content.acquired_at, Some(1_700_000_000_000));
    }

    #[test]
    fn read_lock_content_accepts_missing_acquired_at() {
        let dir = TempDir::new("read-no-acquired");
        let path = dir.join("v1.lock");
        write_raw(&path, r#"{"pid":9,"version":"v","execPath":"e"}"#);
        let content = read_lock_content(&path).unwrap();
        assert_eq!(content.acquired_at, None);
    }

    #[test]
    fn read_lock_content_rejects_invalid_shapes() {
        let dir = TempDir::new("read-invalid");
        let cases: [(&str, &str); 10] = [
            ("missing", ""),
            ("empty", ""),
            ("whitespace", "  \n\t "),
            ("malformed", "{not json"),
            ("null", "null"),
            ("array", "[]"),
            ("no-pid", r#"{"version":"v","execPath":"e"}"#),
            ("pid-string", r#"{"pid":"1","version":"v","execPath":"e"}"#),
            ("empty-version", r#"{"pid":1,"version":"","execPath":"e"}"#),
            ("empty-exec", r#"{"pid":1,"version":"v","execPath":""}"#),
        ];
        for (tag, text) in cases {
            let path = dir.join("case.lock");
            if tag == "missing" {
                let _ = fs::remove_file(&path);
            } else {
                write_raw(&path, text);
            }
            assert!(
                read_lock_content(&path).is_none(),
                "case {tag} should reject"
            );
        }
    }

    #[test]
    fn read_lock_content_decodes_invalid_utf8_lossily() {
        // Node reads Buffers as UTF-8 with U+FFFD replacement, so a stray 0xFF
        // inside a string value does not invalidate the file.
        let dir = TempDir::new("read-lossy");
        let path = dir.join("v1.lock");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"{\"pid\":1,\"version\":\"a");
        bytes.push(0xFF);
        bytes.extend_from_slice(b"b\",\"execPath\":\"e\"}");
        fs::write(&path, &bytes).unwrap();
        let content = read_lock_content(&path).unwrap();
        assert_eq!(content.version, "a\u{FFFD}b");
    }

    // -- write_lock_file ----------------------------------------------------

    #[test]
    fn write_lock_file_is_byte_exact_json_stringify() {
        let dir = TempDir::new("write-exact");
        let path = dir.join("v1.lock");
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let content = VersionLockContent {
            pid: 4242,
            version: "1.2.3".to_string(),
            exec_path: "C:\\Users\\x\\claude.exe".to_string(),
            acquired_at: Some(1_700_000_000_000),
        };
        write_lock_file(&path, &content, &env).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "{\n  \"pid\": 4242,\n  \"version\": \"1.2.3\",\n  \"execPath\": \"C:\\\\Users\\\\x\\\\claude.exe\",\n  \"acquiredAt\": 1700000000000\n}"
        );
        // No temp leftovers.
        let leftovers: Vec<String> = fs::read_dir(&dir.path)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "temp leftovers: {leftovers:?}");
    }

    #[test]
    fn write_lock_file_replaces_existing_target() {
        let dir = TempDir::new("write-replace");
        let path = dir.join("v1.lock");
        write_raw(&path, "old content");
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let content = VersionLockContent {
            pid: 7,
            version: "new".to_string(),
            exec_path: "e".to_string(),
            acquired_at: Some(1),
        };
        write_lock_file(&path, &content, &env).unwrap();
        let reread = read_lock_content(&path).unwrap();
        assert_eq!(reread.pid, 7);
        assert_eq!(reread.version, "new");
    }

    // -- try_acquire_lock / release -----------------------------------------

    #[test]
    fn try_acquire_fresh_writes_and_release_removes() {
        let dir = TempDir::new("acquire-fresh");
        let lock_path = dir.join("1.2.3.lock");
        let probe = FakeProbe::default(); // our own pid is trusted anyway
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);

        let guard = try_acquire_lock(Path::new("/versions/1.2.3"), &lock_path, &env)
            .expect("fresh lock should be acquired");
        let content = read_lock_content(&lock_path).unwrap();
        assert_eq!(content.pid, CURRENT_PID);
        assert_eq!(content.version, "1.2.3");
        assert_eq!(content.exec_path, FAKE_EXEC_PATH);
        assert_eq!(content.acquired_at, Some(NOW_MS));
        assert!(
            logs.debug
                .borrow()
                .iter()
                .any(|l| l == &format!("Acquired PID lock for 1.2.3 (PID {CURRENT_PID})"))
        );

        guard.release(&debug);
        assert!(!lock_path.exists());
        assert!(
            logs.debug
                .borrow()
                .iter()
                .any(|l| l == "Released PID lock for 1.2.3")
        );
        // Second release: file gone -> read is None -> quiet no-op.
        let debug_count = logs.debug.borrow().len();
        guard.release(&debug);
        assert_eq!(logs.debug.borrow().len(), debug_count);
    }

    #[test]
    #[cfg(windows)]
    fn legacy_basename_matches_node_win32_semantics() {
        // Pinned differentially (probe cases 98+): these are exactly the
        // shapes where `Path::file_name` would diverge.
        assert_eq!(legacy_basename("C:\\versions\\2.0.0"), "2.0.0");
        assert_eq!(legacy_basename("/versions/2.0.1/"), "2.0.1");
        assert_eq!(legacy_basename("C:foo"), "foo");
        assert_eq!(legacy_basename("C:a\\b"), "b");
        assert_eq!(legacy_basename("C:"), "");
        assert_eq!(legacy_basename("C:\\"), "");
        assert_eq!(legacy_basename("a/C:"), "C:");
        assert_eq!(legacy_basename(".."), "..");
        assert_eq!(legacy_basename("."), ".");
        assert_eq!(legacy_basename(""), "");
        assert_eq!(legacy_basename("/"), "");
        assert_eq!(legacy_basename("a//b"), "b");
        assert_eq!(legacy_basename("\\\\server\\share"), "share");
    }

    #[test]
    fn try_acquire_version_name_uses_platform_basename() {
        let dir = TempDir::new("basename");
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let cases = [
            ("C:\\versions\\2.0.0", "2.0.0"),
            ("/versions/2.0.1/", "2.0.1"),
            ("/versions/2.0.2", "2.0.2"),
        ];
        for (version_path, expected) in cases {
            let lock_path = dir.join(&format!("{expected}.lock"));
            let _guard = try_acquire_lock(Path::new(version_path), &lock_path, &env).unwrap();
            assert_eq!(read_lock_content(&lock_path).unwrap().version, expected);
        }
    }

    #[test]
    fn try_acquire_held_by_own_running_process_returns_none_with_log() {
        let dir = TempDir::new("acquire-held");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"C:\\x\\claude.exe","acquiredAt":1}"#,
        );
        let probe = FakeProbe::with_alive(&[9199]).with_command(9199, Some("claude.exe"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);

        assert!(try_acquire_lock(Path::new("v"), &lock_path, &env).is_none());
        assert!(
            logs.debug
                .borrow()
                .iter()
                .any(|l| l == "Cannot acquire lock for v - held by PID 9199")
        );
        // The held lock file is untouched.
        assert_eq!(read_lock_content(&lock_path).unwrap().pid, 9199);
    }

    #[test]
    fn try_acquire_stale_lock_is_overwritten() {
        let dir = TempDir::new("acquire-stale");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"e","acquiredAt":1}"#,
        );
        let probe = FakeProbe::default(); // 9199 not alive
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let guard = try_acquire_lock(Path::new("v"), &lock_path, &env).unwrap();
        assert_eq!(read_lock_content(&lock_path).unwrap().pid, CURRENT_PID);
        guard.release(&debug);
    }

    #[test]
    fn release_skips_when_pid_changed() {
        let dir = TempDir::new("release-foreign");
        let lock_path = dir.join("v.lock");
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let guard = try_acquire_lock(Path::new("v"), &lock_path, &env).unwrap();
        // Another process takes over the file.
        write_raw(&lock_path, &lock_json(7777, "v", "\"e\""));
        guard.release(&debug);
        assert!(lock_path.exists(), "foreign lock must survive our release");
        assert!(
            !logs
                .debug
                .borrow()
                .iter()
                .any(|l| l == "Released PID lock for v")
        );
    }

    #[test]
    fn acquire_process_lifetime_lock_holds_until_release() {
        let dir = TempDir::new("lifetime");
        let lock_path = dir.join("v.lock");
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let guard = acquire_process_lifetime_lock(Path::new("v"), &lock_path, &env).unwrap();
        assert!(lock_path.exists());
        guard.release(&debug);
        assert!(!lock_path.exists());
    }

    #[test]
    fn with_lock_runs_callback_and_releases() {
        let dir = TempDir::new("with-lock");
        let lock_path = dir.join("v.lock");
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let ran = Cell::new(false);
        let acquired = with_lock(Path::new("v"), &lock_path, &env, || ran.set(true));
        assert!(acquired);
        assert!(ran.get());
        assert!(!lock_path.exists(), "release must run after the callback");
    }

    #[test]
    fn with_lock_returns_false_when_held_without_running_callback() {
        let dir = TempDir::new("with-lock-held");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"e","acquiredAt":1}"#,
        );
        let probe = FakeProbe::with_alive(&[9199]).with_command(9199, Some("claude"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let ran = Cell::new(false);
        let acquired = with_lock(Path::new("v"), &lock_path, &env, || ran.set(true));
        assert!(!acquired);
        assert!(!ran.get());
    }

    // -- is_lock_active -----------------------------------------------------

    #[test]
    fn is_lock_active_true_for_running_claude_process() {
        let dir = TempDir::new("active-true");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"C:\\x\\claude.exe","acquiredAt":1}"#,
        );
        let probe = FakeProbe::with_alive(&[9199])
            .with_command(9199, Some("node C:\\x\\claude.exe --continue"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        assert!(is_lock_active(&lock_path, &env));
    }

    #[test]
    fn is_lock_active_false_for_non_claude_command_with_log() {
        let dir = TempDir::new("active-notclaude");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"C:\\x\\claude.exe","acquiredAt":1}"#,
        );
        let probe = FakeProbe::with_alive(&[9199]).with_command(9199, Some("python server.py"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        assert!(!is_lock_active(&lock_path, &env));
        assert!(logs.debug.borrow().iter().any(|l| l
            == "Lock PID 9199 is running but does not appear to be Claude - treating as stale"));
    }

    #[test]
    fn is_lock_active_true_when_command_unavailable() {
        let dir = TempDir::new("active-unknown-cmd");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"e","acquiredAt":1}"#,
        );
        let probe = FakeProbe::with_alive(&[9199]).with_command(9199, None);
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        assert!(is_lock_active(&lock_path, &env));
    }

    #[test]
    fn is_lock_active_empty_command_is_trusted() {
        let dir = TempDir::new("active-empty-cmd");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"e","acquiredAt":1}"#,
        );
        let probe = FakeProbe::with_alive(&[9199]).with_command(9199, Some(""));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        // Matches legacy: `if (!command) return true` -- '' is falsy.
        assert!(is_lock_active(&lock_path, &env));
    }

    #[test]
    fn is_lock_active_false_when_process_gone() {
        let dir = TempDir::new("active-gone");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"e","acquiredAt":1}"#,
        );
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        assert!(!is_lock_active(&lock_path, &env));
    }

    #[test]
    fn is_lock_active_false_for_pid_at_most_one() {
        let dir = TempDir::new("active-pid1");
        let probe = FakeProbe::with_alive(&[0, 1]);
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        for pid in [0, 1, -5] {
            let lock_path = dir.join(&format!("p{pid}.lock"));
            write_raw(
                &lock_path,
                &format!(r#"{{"pid":{pid},"version":"v","execPath":"e","acquiredAt":1}}"#),
            );
            assert!(!is_lock_active(&lock_path, &env), "pid {pid}");
        }
    }

    #[test]
    fn is_lock_active_old_mtime_still_active_when_still_running() {
        let dir = TempDir::new("active-old-mtime");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"e","acquiredAt":1}"#,
        );
        let three_hours = Duration::from_secs(3 * 60 * 60);
        let file = fs::File::options().write(true).open(&lock_path).unwrap();
        file.set_times(
            fs::FileTimes::new().set_modified(std::time::SystemTime::now() - three_hours),
        )
        .unwrap();
        drop(file);
        let probe = FakeProbe::default();
        probe.script_running(&[true, true, true]);
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = LockEnv {
            probe: &probe,
            current_pid: CURRENT_PID,
            current_exec_path: FAKE_EXEC_PATH.to_string(),
            now_ms: real_now_ms(),
            log: &debug,
            log_error: &error,
        };
        // Reads fresh for the mtime check even though the pid is 9199.
        assert!(is_lock_active(&lock_path, &env));
    }

    #[test]
    fn is_lock_active_old_mtime_double_check_can_fail() {
        let dir = TempDir::new("active-double-check");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            r#"{"pid":9199,"version":"v","execPath":"e","acquiredAt":1}"#,
        );
        let three_hours = Duration::from_secs(3 * 60 * 60);
        let file = fs::File::options().write(true).open(&lock_path).unwrap();
        file.set_times(
            fs::FileTimes::new().set_modified(std::time::SystemTime::now() - three_hours),
        )
        .unwrap();
        drop(file);
        let probe = FakeProbe::default();
        // primary check, isClaudeProcess's check, then the double-check fails.
        probe.script_running(&[true, true, false]);
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = LockEnv {
            probe: &probe,
            current_pid: CURRENT_PID,
            current_exec_path: FAKE_EXEC_PATH.to_string(),
            now_ms: real_now_ms(),
            log: &debug,
            log_error: &error,
        };
        assert!(!is_lock_active(&lock_path, &env));
    }

    #[test]
    fn is_lock_active_own_pid_skips_command_lookup() {
        let dir = TempDir::new("active-own-pid");
        let lock_path = dir.join("v.lock");
        write_raw(
            &lock_path,
            &format!(r#"{{"pid":{CURRENT_PID},"version":"v","execPath":"e","acquiredAt":1}}"#),
        );
        let probe = FakeProbe::with_alive(&[CURRENT_PID]);
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        assert!(is_lock_active(&lock_path, &env));
        assert_eq!(probe.command_calls.get(), 0, "own pid must not shell out");
    }

    #[test]
    fn is_process_running_guards_pid_at_most_one() {
        let probe = FakeProbe::with_alive(&[1, 0, -5, 4242]);
        assert!(!is_process_running(&probe, 1));
        assert!(!is_process_running(&probe, 0));
        assert!(!is_process_running(&probe, -5));
        assert!(is_process_running(&probe, 4242));
        assert!(!is_process_running(&probe, 9999));
    }

    // -- listing + cleanup --------------------------------------------------

    #[test]
    fn get_all_lock_info_lists_valid_locks_only() {
        let dir = TempDir::new("list-info");
        fs::write(
            dir.join("a.lock"),
            r#"{"pid":111,"version":"a","execPath":"ea","acquiredAt":10}"#,
        )
        .unwrap();
        fs::write(
            dir.join("b.lock"),
            r#"{"pid":222,"version":"b","execPath":"eb","acquiredAt":20}"#,
        )
        .unwrap();
        fs::write(dir.join("notes.txt"), "not a lock").unwrap();
        fs::create_dir(dir.join("c.lock")).unwrap(); // unreadable -> skipped
        let probe = FakeProbe::with_alive(&[111]);
        let logs = TestLog::default();
        let error = error_closure(&logs);
        let mut infos = get_all_lock_info(&dir.path, &probe, &error);
        infos.sort_by(|left, right| left.version.cmp(&right.version));
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].version, "a");
        assert!(infos[0].is_process_running);
        assert_eq!(infos[0].pid, 111);
        assert_eq!(infos[0].exec_path, "ea");
        assert_eq!(infos[0].acquired_at_ms, Some(10));
        assert_eq!(infos[0].lock_file_path, dir.join("a.lock"));
        assert_eq!(infos[1].version, "b");
        assert!(!infos[1].is_process_running);
    }

    #[test]
    fn get_all_lock_info_missing_dir_is_empty() {
        let dir = TempDir::new("list-missing");
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let error = error_closure(&logs);
        assert!(get_all_lock_info(&dir.join("nope"), &probe, &error).is_empty());
        assert!(
            logs.errors.borrow().is_empty(),
            "ENOENT must not log an error"
        );
    }

    #[test]
    fn cleanup_stale_locks_removes_stale_keeps_live() {
        let dir = TempDir::new("cleanup-files");
        fs::write(
            dir.join("stale.lock"),
            r#"{"pid":111,"version":"s","execPath":"e","acquiredAt":1}"#,
        )
        .unwrap();
        fs::write(
            dir.join("live.lock"),
            r#"{"pid":222,"version":"l","execPath":"e","acquiredAt":2}"#,
        )
        .unwrap();
        let probe = FakeProbe::with_alive(&[222]).with_command(222, Some("claude"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let cleaned = cleanup_stale_locks(&dir.path, &env);
        assert_eq!(cleaned, 1);
        assert!(!dir.join("stale.lock").exists());
        assert!(dir.join("live.lock").exists());
        assert!(
            logs.debug
                .borrow()
                .iter()
                .any(|l| l == "Cleaned up stale lock: stale.lock")
        );
    }

    #[test]
    fn cleanup_stale_locks_removes_directory_locks() {
        let dir = TempDir::new("cleanup-dirs");
        let dir_lock = dir.join("legacy.lock");
        fs::create_dir_all(&dir_lock).unwrap();
        fs::write(dir_lock.join("inner"), "x").unwrap();
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let cleaned = cleanup_stale_locks(&dir.path, &env);
        assert_eq!(cleaned, 1);
        assert!(!dir_lock.exists());
        assert!(
            logs.debug
                .borrow()
                .iter()
                .any(|l| l == "Cleaned up legacy directory lock: legacy.lock")
        );
    }

    #[test]
    fn cleanup_stale_locks_missing_dir_returns_zero() {
        let dir = TempDir::new("cleanup-missing");
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        assert_eq!(cleanup_stale_locks(&dir.join("nope"), &env), 0);
        assert!(logs.errors.borrow().is_empty());
    }

    // -- packageManagers ----------------------------------------------------

    #[test]
    fn parse_os_release_variants() {
        let cases: [(&str, &str, &[&str]); 6] = [
            ("ID=ubuntu\n", "ubuntu", &[]),
            ("ID=\"ubuntu\"\n", "ubuntu", &[]),
            ("ID='ubuntu'\n", "ubuntu", &[]),
            ("ID=ubuntu\nID_LIKE=debian\n", "ubuntu", &["debian"]),
            (
                "NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=\"debian ubuntu\"\n",
                "ubuntu",
                &["debian", "ubuntu"],
            ),
            ("PRETTY_NAME=\"x\"\n", "", &[]),
        ];
        for (content, id, id_like) in cases {
            let parsed = parse_os_release(content);
            assert_eq!(parsed.id, id, "content {content:?}");
            assert_eq!(parsed.id_like, id_like, "content {content:?}");
        }
    }

    #[test]
    fn parse_os_release_trailing_whitespace_and_quotes() {
        let parsed = parse_os_release("ID=ubuntu   \nID_LIKE=debian  \n");
        assert_eq!(parsed.id, "ubuntu");
        assert_eq!(parsed.id_like, ["debian"]);
        // ID=="" captures the lone quote itself (JS lazy-group semantics).
        let parsed = parse_os_release("ID=\"\"\n");
        assert_eq!(parsed.id, "\"");
        // Unmatched quote still captures the word.
        let parsed = parse_os_release("ID=\"ubuntu\n");
        assert_eq!(parsed.id, "ubuntu");
    }

    #[test]
    fn parse_os_release_line_terminators() {
        // Lone \r, U+2028 and U+2029 end lines for JS /m; first ID wins.
        let parsed = parse_os_release("ID=a\rID=b\r\n");
        assert_eq!(parsed.id, "a");
        let parsed = parse_os_release("ID\u{2028}=skip\nID=second\u{2029}\n");
        assert_eq!(parsed.id, "second");
        // CRLF line endings.
        let parsed = parse_os_release("ID=x\r\nID_LIKE=\"a b\"\r\n");
        assert_eq!(parsed.id, "x");
        assert_eq!(parsed.id_like, ["a", "b"]);
    }

    #[test]
    fn parse_os_release_split_single_space() {
        // `.split(' ')` keeps empty entries for doubled spaces.
        let parsed = parse_os_release("ID_LIKE=\"debian  ubuntu\"\n");
        assert_eq!(parsed.id_like, ["debian", "", "ubuntu"]);
    }

    #[test]
    fn parse_os_release_first_id_wins() {
        let parsed = parse_os_release("ID=first\nID=second\n");
        assert_eq!(parsed.id, "first");
        let parsed = parse_os_release("ID_LIKE=a\nID_LIKE=b\n");
        assert_eq!(parsed.id_like, ["a"]);
    }

    #[test]
    fn parse_os_release_entities_are_not_decoded() {
        let parsed = parse_os_release("ID=u\\tb\n");
        assert_eq!(parsed.id, "u\\tb");
    }

    #[test]
    fn is_distro_family_logic() {
        let release = OsRelease {
            id: "ubuntu".to_string(),
            id_like: vec!["debian".to_string(), "ubuntu".to_string()],
        };
        assert!(is_distro_family(&release, &["debian"]));
        assert!(is_distro_family(&release, &["ubuntu"]));
        assert!(!is_distro_family(&release, &["arch"]));
        assert!(!is_distro_family(&release, &[]));
        // Exact match only -- no substring/fuzzy matching.
        assert!(!is_distro_family(&release, &["ubunt"]));
    }

    #[test]
    fn read_os_release_reads_file_and_missing_is_none() {
        let dir = TempDir::new("os-release");
        let path = dir.join("os-release");
        fs::write(&path, "ID=alpine\n").unwrap();
        let parsed = read_os_release(&path).unwrap();
        assert_eq!(parsed.id, "alpine");
        assert!(read_os_release(&dir.join("nope")).is_none());
    }

    #[test]
    fn detect_mise_and_asdf_paths() {
        assert!(detect_mise(
            "/home/u/.local/share/mise/installs/node/20/bin/claude"
        ));
        assert!(detect_mise(
            "C:\\Users\\u\\mise\\installs\\claude\\1\\claude.exe"
        ));
        assert!(detect_mise("C:\\MISE\\INSTALLS\\x"));
        assert!(!detect_mise("/home/u/mise/instal/claude"));
        assert!(!detect_mise("/home/u/mise/claude"));

        assert!(detect_asdf("/home/u/.asdf/installs/claude/1/bin/claude"));
        assert!(detect_asdf("/home/u/asdf/installs/claude/1/bin/claude"));
        assert!(detect_asdf(
            "C:\\Users\\u\\.asdf\\installs\\claude\\1\\claude.exe"
        ));
        assert!(!detect_asdf("/home/u/asdf/install/claude"));
        assert!(!detect_asdf("/home/u/.asdfx/installs/claude"));
    }

    #[test]
    fn detect_winget_patterns() {
        assert!(detect_winget(
            Platform::Windows,
            "C:\\Users\\u\\AppData\\Local\\Microsoft\\WinGet\\Links\\claude.exe"
        ));
        // Legacy's pattern requires "Microsoft" before "WinGet" -- a path under
        // Program Files\WinGet\Packages WITHOUT "Microsoft" does not match (JS
        // /Microsoft[/\\]WinGet[/\\]Packages/i), and the Rust port is faithful.
        assert!(!detect_winget(
            Platform::Windows,
            "C:\\Program Files\\WinGet\\Packages\\Anthropic.Claude\\claude.exe"
        ));
        assert!(detect_winget(
            Platform::Windows,
            "C:\\Program Files\\Microsoft\\WinGet\\Packages\\Anthropic.Claude\\claude.exe"
        ));
        assert!(detect_winget(
            Platform::Windows,
            "c:\\users\\u\\microsoft\\winget\\packages\\x"
        ));
        assert!(detect_winget(
            Platform::Windows,
            "C:/Microsoft/WinGet/Packages/x"
        ));
        assert!(!detect_winget(Platform::Windows, "C:\\WinGet\\Other\\x"));
        // Legacy's gate is `platform !== 'windows' -> false`; the only foreign
        // identity this port can still represent is `Unknown`.
        assert!(!detect_winget(
            Platform::Unknown,
            "C:\\Microsoft\\WinGet\\Packages\\x"
        ));
    }

    fn detect_env<'a>(
        platform: Platform,
        exec_path: &str,
        os_release: Option<OsRelease>,
        runner: &'a dyn CommandRunner,
        log: &'a dyn Fn(&str),
    ) -> DetectionEnv<'a> {
        DetectionEnv {
            platform,
            exec_path: exec_path.to_string(),
            os_release,
            runner,
            log,
        }
    }

    #[test]
    fn get_package_manager_windows_and_path_detections_short_circuit() {
        let noop = |_: &str| {};
        let runner = RecordingRunner::default();
        let env = detect_env(
            Platform::Windows,
            "C:\\Users\\u\\AppData\\Local\\Microsoft\\WinGet\\Links\\claude.exe",
            None,
            &runner,
            &noop,
        );
        assert_eq!(get_package_manager(&env), PackageManager::Winget);
        assert!(runner.calls.borrow().is_empty());

        // The mise path test now runs as the Windows identity it actually
        // executes under; `detect_mise` is platform-independent.
        let env = detect_env(
            Platform::Windows,
            "C:\\Users\\u\\mise\\installs\\claude\\1\\claude.exe",
            None,
            &runner,
            &noop,
        );
        assert_eq!(get_package_manager(&env), PackageManager::Mise);
        assert!(runner.calls.borrow().is_empty());

        // Legacy's Windows gate: a Homebrew Caskroom path is never a Homebrew
        // install (`packageManagers.ts:104-108`), and no linux probe runs.
        let env = detect_env(
            Platform::Windows,
            "/opt/homebrew/Caskroom/claude-code/1/claude",
            None,
            &runner,
            &noop,
        );
        assert_eq!(get_package_manager(&env), PackageManager::Unknown);
        assert!(runner.calls.borrow().is_empty());
    }

    #[test]
    fn detector_memoizes_final_answer() {
        let runner = RecordingRunner::default();
        let logged = RefCell::new(Vec::<String>::new());
        let log = |line: &str| logged.borrow_mut().push(line.to_string());
        let env = detect_env(
            Platform::Windows,
            "C:\\Users\\u\\AppData\\Local\\Microsoft\\WinGet\\Links\\claude.exe",
            None,
            &runner,
            &log,
        );
        let detector = PackageManagerDetector::new(&env);
        assert_eq!(detector.get(), PackageManager::Winget);
        assert_eq!(detector.get(), PackageManager::Winget);
        assert_eq!(
            logged
                .borrow()
                .iter()
                .filter(|line| line.contains("Detected winget installation"))
                .count(),
            1,
            "second get() must not re-run detection"
        );
        assert!(runner.calls.borrow().is_empty());
    }

    #[test]
    fn package_manager_strings_match_legacy() {
        assert_eq!(PackageManager::Homebrew.as_str(), "homebrew");
        assert_eq!(PackageManager::Winget.as_str(), "winget");
        assert_eq!(PackageManager::Pacman.as_str(), "pacman");
        assert_eq!(PackageManager::Deb.as_str(), "deb");
        assert_eq!(PackageManager::Rpm.as_str(), "rpm");
        assert_eq!(PackageManager::Apk.as_str(), "apk");
        assert_eq!(PackageManager::Mise.as_str(), "mise");
        assert_eq!(PackageManager::Asdf.as_str(), "asdf");
        assert_eq!(PackageManager::Unknown.as_str(), "unknown");
        assert_eq!(Platform::Windows.as_str(), "windows");
        assert_eq!(Platform::Unknown.as_str(), "unknown");
        assert_eq!(Platform::from_str("windows"), Platform::Windows);
        // The macOS/Linux/WSL identities are never produced on this port
        // (`src/utils/platform.ts:17-19` returns "windows" first); a foreign
        // string degrades to `Unknown`, never to a Windows detection.
        assert_eq!(Platform::from_str("linux"), Platform::Unknown);
        assert_eq!(Platform::from_str("macos"), Platform::Unknown);
        assert_eq!(Platform::from_str("wsl"), Platform::Unknown);
        assert_eq!(Platform::from_str("freebsd"), Platform::Unknown);
    }

    #[test]
    fn get_binary_name_and_retention_constants() {
        assert_eq!(get_binary_name("win32-x64"), "claude.exe");
        assert_eq!(get_binary_name("win32-arm64"), "claude.exe");
        assert_eq!(get_binary_name("linux-x64"), "claude");
        assert_eq!(get_binary_name("darwin-arm64"), "claude");
        assert_eq!(get_binary_name("linux-x64-musl"), "claude");
        assert_eq!(VERSION_RETENTION_COUNT, 2);
    }

    struct FakeVersionFetch {
        seen: std::cell::RefCell<Vec<String>>,
        reply: Result<String, String>,
    }

    impl FakeVersionFetch {
        fn ok(body: &str) -> Self {
            Self {
                seen: std::cell::RefCell::new(Vec::new()),
                reply: Ok(body.to_owned()),
            }
        }

        fn err(message: &str) -> Self {
            Self {
                seen: std::cell::RefCell::new(Vec::new()),
                reply: Err(message.to_owned()),
            }
        }
    }

    impl VersionFetch for FakeVersionFetch {
        fn get_text(&self, url: &str) -> Result<String, String> {
            self.seen.borrow_mut().push(url.to_owned());
            self.reply.clone()
        }
    }

    #[test]
    fn latest_version_direct_versions_pass_through_and_strip_the_v() {
        // download.ts:115-128.
        let fetch = FakeVersionFetch::err("must not fetch");
        assert_eq!(get_latest_version(&fetch, "1.2.3", false).unwrap(), "1.2.3");
        assert_eq!(
            get_latest_version(&fetch, "v1.2.3", false).unwrap(),
            "1.2.3"
        );
        assert_eq!(
            get_latest_version(&fetch, "1.2.3-dev.shaf4937ce", false).unwrap(),
            "1.2.3-dev.shaf4937ce"
        );
        assert!(
            fetch.seen.borrow().is_empty(),
            "direct versions never fetch"
        );
    }

    #[test]
    fn latest_version_rejects_non_versions_and_reserved_smoke_versions() {
        let fetch = FakeVersionFetch::err("must not fetch");
        assert_eq!(
            get_latest_version(&fetch, "1.2", false).unwrap_err(),
            "Invalid channel: 1.2. Use 'stable' or 'latest'"
        );
        assert_eq!(
            get_latest_version(&fetch, "beta", false).unwrap_err(),
            "Invalid channel: beta. Use 'stable' or 'latest'"
        );
        assert_eq!(
            get_latest_version(&fetch, "99.99.1", false).unwrap_err(),
            "Version 99.99.1 is not available for installation. Use 'stable' or 'latest'."
        );
        // `feature('ALLOW_TEST_VERSIONS')` true only in the source-level smoke
        // harness (download.ts:121-129).
        assert_eq!(
            get_latest_version(&fetch, "99.99.1", true).unwrap(),
            "99.99.1"
        );
        assert!(fetch.seen.borrow().is_empty());
    }

    #[test]
    fn latest_version_channels_route_to_the_binary_repo_and_trim_the_body() {
        let fetch = FakeVersionFetch::ok(" 1.2.3\n");
        assert_eq!(
            get_latest_version(&fetch, "stable", false).unwrap(),
            "1.2.3"
        );
        assert_eq!(
            fetch.seen.borrow().to_vec(),
            vec![format!("{GCS_BUCKET_URL}/stable")]
        );

        let fetch = FakeVersionFetch::ok("v9.8.7\r\n");
        assert_eq!(
            get_latest_version(&fetch, "latest", false).unwrap(),
            "v9.8.7"
        );
        assert_eq!(
            fetch.seen.borrow().to_vec(),
            vec![format!("{GCS_BUCKET_URL}/latest")]
        );
    }

    #[test]
    fn latest_version_wraps_a_fetch_failure_with_the_source_url() {
        // download.ts:92-109: `Failed to fetch version from {base}/{channel}: …`.
        let fetch = FakeVersionFetch::err("timeout of 30000ms exceeded");
        assert_eq!(
            get_latest_version(&fetch, "latest", false).unwrap_err(),
            format!(
                "Failed to fetch version from {GCS_BUCKET_URL}/latest: timeout of 30000ms exceeded"
            )
        );
    }

    #[test]
    fn direct_version_regex_matches_the_javascript_literal() {
        for accepted in ["1.2.3", "v1.2.3", "0.0.0", "1.2.3-a", "v1.2.3-x.y_z"] {
            assert!(is_direct_version(accepted), "{accepted}");
        }
        for rejected in [
            "1.2",
            "1.2.3.4",
            "1.2.3-",
            "1.2.3-a b",
            "1.2.3 ",
            "V1.2.3",
            "v1.2.3\n",
            "01.2.3 ",
        ] {
            assert!(!is_direct_version(rejected), "{rejected:?}");
        }
    }

    // -- recording runner ---------------------------------------------------

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedCall {
        program: String,
        args: Vec<String>,
        timeout_ms: u64,
    }

    #[derive(Default)]
    struct RecordingRunner {
        calls: RefCell<Vec<RecordedCall>>,
    }

    impl CommandRunner for RecordingRunner {
        fn run(&self, program: &str, args: &[&str], timeout_ms: u64) -> ExecResult {
            self.calls.borrow_mut().push(RecordedCall {
                program: program.to_string(),
                args: args.iter().map(|arg| arg.to_string()).collect(),
                timeout_ms,
            });
            // No reachable Windows detection execs a command; a call here is
            // recorded so tests can assert it never happened.
            ExecResult {
                code: 127,
                stdout: String::new(),
                stderr: "not found".to_string(),
            }
        }
    }

    // -- version-directory lifecycle ---------------------------------------

    fn version_file(name: &str, mtime_ms: i64) -> VersionFile {
        VersionFile {
            name: name.to_string(),
            path: PathBuf::from(name),
            mtime_ms,
        }
    }

    #[test]
    fn orphan_temp_and_old_executable_names_match_legacy_patterns() {
        for accepted in ["1.2.3.tmp.42.1700000000000", "v2.0.0.tmp.1.2", ".tmp.1.2"] {
            assert!(is_orphaned_temp_install_name(accepted), "{accepted:?}");
        }
        for rejected in [
            "1.2.3",
            "1.2.3.tmp",
            "1.2.3.tmp.42",
            "1.2.3.tmp.x.1",
            "1.2.3.tmp.42.1.2",
            "1.2.3.tmp.42.99.extra",
        ] {
            assert!(!is_orphaned_temp_install_name(rejected), "{rejected:?}");
        }
        assert!(is_windows_old_executable_name(
            "claude.exe.old.1700000000000"
        ));
        for rejected in [
            "claude.exe",
            "claude.exe.old",
            "claude.exe.old.",
            "claude.exe.old.x",
            "Claude.exe.old.1",
            "claude.exe.old.1.bak",
        ] {
            assert!(!is_windows_old_executable_name(rejected), "{rejected:?}");
        }
    }

    #[test]
    fn version_cleanup_keeps_newest_retention_and_protected() {
        let versions = vec![
            version_file("1.0.0", 100),
            version_file("2.0.0", 300),
            version_file("3.0.0", 200),
            version_file("4.0.0", 400),
        ];
        let deleted = select_versions_to_delete(&versions, &[PathBuf::from("4.0.0")], 2);
        // 4.0.0 is protected; 2.0.0 and 3.0.0 fill the two retained slots.
        assert_eq!(deleted, vec![PathBuf::from("1.0.0")]);
    }

    #[test]
    fn version_cleanup_ties_keep_readdir_order() {
        let versions = vec![
            version_file("first", 100),
            version_file("second", 100),
            version_file("newest", 200),
        ];
        assert_eq!(
            select_versions_to_delete(&versions, &[], 2),
            vec![PathBuf::from("second")]
        );
    }

    #[test]
    fn cleanup_old_versions_removes_stale_temps_and_old_versions() {
        let dir = TempDir::new("version-cleanup");
        let versions = dir.join("versions");
        fs::create_dir_all(&versions).unwrap();
        for name in ["1.0.0", "2.0.0", "3.0.0"] {
            fs::write(versions.join(name), name).unwrap();
        }
        let temp_name = "4.0.0.tmp.42.1700000000000";
        fs::write(versions.join(temp_name), "temp").unwrap();
        let now = real_now_ms() + 2 * ORPHAN_AGE_MS;
        let logs = TestLog::default();
        let outcome = cleanup_old_versions(
            &versions,
            None,
            &[],
            VERSION_RETENTION_COUNT as usize,
            now,
            ORPHAN_AGE_MS,
            &debug_closure(&logs),
        )
        .unwrap();
        assert_eq!(outcome.scanned, 3);
        assert_eq!(outcome.temp_files_removed, 1);
        assert_eq!(outcome.deleted.len(), 1);
        assert_eq!(outcome.retained.len(), 2);
        assert!(!versions.join(temp_name).exists());
        for deleted in &outcome.deleted {
            assert!(!deleted.exists());
        }
    }

    #[test]
    fn cleanup_old_versions_protects_the_running_executable() {
        let dir = TempDir::new("version-protect");
        let versions = dir.join("versions");
        fs::create_dir_all(&versions).unwrap();
        let current = versions.join("1.0.0");
        fs::write(&current, "exe").unwrap();
        fs::write(versions.join("2.0.0"), "a").unwrap();
        fs::write(versions.join("3.0.0"), "b").unwrap();
        let outcome = cleanup_old_versions(
            &versions,
            Some(&current),
            &[],
            1,
            real_now_ms(),
            ORPHAN_AGE_MS,
            &|_| {},
        )
        .unwrap();
        assert!(current.exists());
        assert!(outcome.protected.iter().any(|path| path.ends_with("1.0.0")));
    }

    #[test]
    fn cleanup_old_versions_missing_directory_is_empty() {
        let dir = TempDir::new("version-missing");
        let outcome = cleanup_old_versions(
            &dir.join("versions"),
            None,
            &[],
            2,
            real_now_ms(),
            ORPHAN_AGE_MS,
            &|_| {},
        )
        .unwrap();
        assert_eq!(outcome, VersionCleanupOutcome::default());
    }

    #[test]
    fn cleanup_windows_old_executables_removes_only_renamed_copies() {
        let dir = TempDir::new("old-exe");
        fs::write(dir.join("claude.exe.old.123"), b"").unwrap();
        fs::write(dir.join("claude.exe"), b"").unwrap();
        fs::write(dir.join("claude.exe.old.bak"), b"").unwrap();
        assert_eq!(cleanup_windows_old_executables(&dir.path).unwrap(), 1);
        assert!(!dir.join("claude.exe.old.123").exists());
        assert!(dir.join("claude.exe").exists());
        assert!(dir.join("claude.exe.old.bak").exists());
    }

    // -- process-lifetime lock registry -------------------------------------

    fn lifetime_fixture(dir: &TempDir) -> (PathBuf, PathBuf) {
        let version = dir.join("versions").join("1.0.0");
        fs::create_dir_all(version.parent().unwrap()).unwrap();
        fs::write(&version, b"bin").unwrap();
        let lock_path = dir.join("locks").join("1.0.0.lock");
        fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        (version, lock_path)
    }

    #[test]
    fn lifetime_registry_acquires_once_and_release_all_unlinks() {
        let dir = TempDir::new("lifetime-release");
        let (version, lock_path) = lifetime_fixture(&dir);
        // Our own PID is alive in a real process, and `isLockActive` counts a
        // lock held by our own live process as active (pidLock.ts:246-248); an
        // empty probe would make the first lock look stale and let the
        // duplicate acquire win.
        let probe = FakeProbe::with_alive(&[CURRENT_PID]);
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);

        let registry = ProcessLifetimeLocks::new();
        assert_eq!(registry.held_count(), 0);
        assert!(registry.acquire(&version, &lock_path, &env));
        assert_eq!(registry.held_count(), 1);
        assert!(lock_path.exists());
        assert_eq!(read_lock_content(&lock_path).unwrap().pid, CURRENT_PID);

        // Our own live PID already holds it, so legacy's
        // `acquireProcessLifetimeLock` returns false and registers nothing.
        assert!(!registry.acquire(&version, &lock_path, &env));
        assert_eq!(registry.held_count(), 1);

        registry.release_all(&debug);
        assert_eq!(registry.held_count(), 0);
        assert!(!lock_path.exists());
    }

    #[test]
    fn lifetime_registry_leaves_a_lock_held_elsewhere_alone() {
        let dir = TempDir::new("lifetime-foreign");
        let (version, lock_path) = lifetime_fixture(&dir);
        write_raw(
            &lock_path,
            &lock_json(9999, "1.0.0", "C:\\\\opt\\\\claude.exe"),
        );
        let probe = FakeProbe::with_alive(&[9999]).with_command(9999, Some("claude.exe"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);

        let registry = ProcessLifetimeLocks::new();
        assert!(!registry.acquire(&version, &lock_path, &env));
        assert_eq!(registry.held_count(), 0);
        assert_eq!(read_lock_content(&lock_path).unwrap().pid, 9999);
        assert!(
            logs.debug.borrow()[0].starts_with("Cannot acquire lock for 1.0.0 - held by PID 9999")
        );
    }

    #[test]
    fn lifetime_registry_releases_on_drop() {
        let dir = TempDir::new("lifetime-drop");
        let (version, lock_path) = lifetime_fixture(&dir);
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        {
            let registry = ProcessLifetimeLocks::new();
            assert!(registry.acquire(&version, &lock_path, &env));
            assert!(lock_path.exists());
        }
        assert!(!lock_path.exists());
    }

    #[test]
    fn version_lock_backoff_schedule_matches_legacy() {
        // Plain attempt: 100ms doubling, capped at 500ms.
        assert_eq!(version_lock_backoff_ms(1, 0), 100);
        assert_eq!(version_lock_backoff_ms(2, 0), 200);
        assert_eq!(version_lock_backoff_ms(3, 0), 400);
        assert_eq!(version_lock_backoff_ms(4, 0), 500);
        // With retries requested the bases are 1000ms / 5000ms.
        assert_eq!(version_lock_backoff_ms(1, 3), 1000);
        assert_eq!(version_lock_backoff_ms(2, 3), 2000);
        assert_eq!(version_lock_backoff_ms(3, 3), 4000);
        assert_eq!(version_lock_backoff_ms(4, 3), 5000);
    }

    #[test]
    fn try_with_version_lock_runs_the_callback_under_a_free_lock() {
        let dir = TempDir::new("try-lock-free");
        let (version, lock_path) = lifetime_fixture(&dir);
        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let sleeps: RefCell<Vec<i64>> = RefCell::new(Vec::new());
        let sleep = |ms: i64| sleeps.borrow_mut().push(ms);
        let ran = Cell::new(false);

        assert!(try_with_version_lock(
            &version,
            &lock_path,
            3,
            &env,
            &sleep,
            || ran.set(true)
        ));
        assert!(ran.get());
        assert!(sleeps.borrow().is_empty());
        // The guard is released again.
        assert!(!lock_path.exists());
        assert!(logs.errors.borrow().is_empty());
    }

    #[test]
    fn try_with_version_lock_gives_up_after_the_retry_budget() {
        let dir = TempDir::new("try-lock-busy");
        let (version, lock_path) = lifetime_fixture(&dir);
        write_raw(
            &lock_path,
            &lock_json(9999, "1.0.0", "C:\\\\opt\\\\claude.exe"),
        );
        let probe = FakeProbe::with_alive(&[9999]).with_command(9999, Some("claude.exe"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let sleeps: RefCell<Vec<i64>> = RefCell::new(Vec::new());
        let sleep = |ms: i64| sleeps.borrow_mut().push(ms);
        let ran = Cell::new(false);

        assert!(!try_with_version_lock(
            &version,
            &lock_path,
            3,
            &env,
            &sleep,
            || ran.set(true)
        ));
        assert!(!ran.get(), "the callback must not run without the lock");
        // retries + 1 = 4 attempts, three backoffs, no sleep after the last.
        assert_eq!(*sleeps.borrow(), vec![1000, 2000, 4000]);
        assert_eq!(
            logs.debug
                .borrow()
                .iter()
                .filter(|line| line.starts_with("Cannot acquire lock for 1.0.0"))
                .count(),
            4
        );
        // `logLockAcquisitionError` interpolates the full `versionFilePath`
        // (installer.ts:1158), not the basename.
        let expected = format!(
            "NON-FATAL: Lock acquisition failed for {} (expected in multi-process scenarios)",
            version.display()
        );
        let errors = logs.errors.borrow();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains(&expected),
            "expected {expected:?} in {errors:?}"
        );
        assert_eq!(read_lock_content(&lock_path).unwrap().pid, 9999);
    }

    #[test]
    fn try_with_version_lock_without_retries_makes_one_attempt() {
        let dir = TempDir::new("try-lock-single");
        let (version, lock_path) = lifetime_fixture(&dir);
        write_raw(
            &lock_path,
            &lock_json(9999, "1.0.0", "C:\\\\opt\\\\claude.exe"),
        );
        let probe = FakeProbe::with_alive(&[9999]).with_command(9999, Some("claude.exe"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);
        let sleeps: RefCell<Vec<i64>> = RefCell::new(Vec::new());
        let sleep = |ms: i64| sleeps.borrow_mut().push(ms);

        assert!(!try_with_version_lock(
            &version,
            &lock_path,
            0,
            &env,
            &sleep,
            || {}
        ));
        assert!(sleeps.borrow().is_empty());
        assert_eq!(logs.debug.borrow().len(), 1);
    }

    // -- executable lifecycle -----------------------------------------------

    #[test]
    fn possible_binary_requires_a_nonempty_regular_file() {
        let dir = TempDir::new("possible-binary");
        let empty = dir.join("empty");
        fs::write(&empty, b"").unwrap();
        let full = dir.join("full");
        fs::write(&full, b"bin").unwrap();
        assert!(!is_possible_claude_binary(&empty));
        assert!(is_possible_claude_binary(&full));
        assert!(!is_possible_claude_binary(&dir.path));
        assert!(!is_possible_claude_binary(&dir.join("missing")));
        assert!(!version_is_available(&empty));
        assert!(version_is_available(&full));
    }

    #[test]
    fn remove_directory_if_empty_matches_legacy_rmdir_cases() {
        let dir = TempDir::new("rmdir-empty");
        let empty = dir.join("empty-dir");
        fs::create_dir(&empty).unwrap();
        let populated = dir.join("populated");
        fs::create_dir(&populated).unwrap();
        fs::write(populated.join("file"), b"x").unwrap();
        let file = dir.join("plain-file");
        fs::write(&file, b"x").unwrap();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);

        remove_directory_if_empty(&empty, &debug);
        assert!(!empty.exists());
        remove_directory_if_empty(&populated, &debug);
        assert!(populated.exists());
        remove_directory_if_empty(&dir.join("missing"), &debug);
        remove_directory_if_empty(&file, &debug);
        assert!(file.exists());

        let lines = logs.debug.borrow();
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("Removed empty directory at")),
            "{lines:?}"
        );
        // ENOTEMPTY and ENOENT are the expected outcomes and stay silent.
        assert!(
            !lines.iter().any(|line| line.contains("populated")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("missing")),
            "{lines:?}"
        );
        assert!(logs.errors.borrow().is_empty());
    }

    #[test]
    fn update_executable_first_install_copies_the_target() {
        let dir = TempDir::new("exec-first");
        let target = dir.join("versions").join("1.0.0");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"binary-one").unwrap();
        let executable = dir.join("bin").join("claude.exe");
        let errors = TestLog::default();
        assert!(update_executable(
            &executable,
            &target,
            NOW_MS,
            &error_closure(&errors)
        ));
        assert_eq!(fs::read(&executable).unwrap(), b"binary-one");
        assert!(errors.errors.borrow().is_empty());
    }

    #[test]
    fn update_executable_missing_source_reports_the_legacy_text() {
        let dir = TempDir::new("exec-missing-source");
        let executable = dir.join("bin").join("claude.exe");
        let errors = TestLog::default();
        assert!(!update_executable(
            &executable,
            &dir.join("staging").join("claude.exe"),
            NOW_MS,
            &error_closure(&errors)
        ));
        assert!(!executable.exists());
        let lines = errors.errors.borrow();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("Source file does not exist:"),
            "{lines:?}"
        );
    }

    #[test]
    fn update_executable_same_size_skips_the_copy() {
        let dir = TempDir::new("exec-same-size");
        let executable = dir.join("bin").join("claude.exe");
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"old-one").unwrap();
        let target = dir.join("1.0.0");
        fs::write(&target, b"new-one").unwrap();
        let errors = TestLog::default();
        assert!(!update_executable(
            &executable,
            &target,
            NOW_MS,
            &error_closure(&errors)
        ));
        assert_eq!(fs::read(&executable).unwrap(), b"old-one");
        assert!(errors.errors.borrow().is_empty());
    }

    #[test]
    fn update_executable_replaces_and_drops_the_renamed_old_copy() {
        let dir = TempDir::new("exec-replace");
        let executable = dir.join("bin").join("claude.exe");
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"old").unwrap();
        let target = dir.join("1.0.0");
        fs::write(&target, b"a-longer-new-binary").unwrap();
        let errors = TestLog::default();
        assert!(update_executable(
            &executable,
            &target,
            NOW_MS,
            &error_closure(&errors)
        ));
        assert_eq!(fs::read(&executable).unwrap(), b"a-longer-new-binary");
        let names: Vec<String> = fs::read_dir(executable.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["claude.exe".to_string()], "{names:?}");
        assert!(errors.errors.borrow().is_empty());
    }

    #[test]
    fn update_executable_restores_the_old_copy_when_the_copy_fails() {
        let dir = TempDir::new("exec-restore");
        let executable = dir.join("bin").join("claude.exe");
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"old").unwrap();
        // A directory cannot be copied, so the copy fails after the rename and
        // the old executable has to come back.
        let target = dir.join("1.0.0");
        fs::create_dir(&target).unwrap();
        let errors = TestLog::default();
        assert!(!update_executable(
            &executable,
            &target,
            NOW_MS,
            &error_closure(&errors)
        ));
        assert_eq!(fs::read(&executable).unwrap(), b"old");
        let lines = errors.errors.borrow();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("Failed to copy executable from"),
            "{lines:?}"
        );
    }

    #[test]
    fn version_from_symlink_is_none_for_missing_and_regular_files() {
        let dir = TempDir::new("version-link");
        let file = dir.join("claude");
        fs::write(&file, b"bin").unwrap();
        assert!(version_from_symlink(&dir.join("missing")).is_none());
        assert!(version_from_symlink(&file).is_none());
    }

    #[test]
    fn lock_path_is_basename_plus_lock_suffix() {
        let locks = Path::new("C:\\state\\claude\\locks");
        assert_eq!(
            lock_file_path_for_version(locks, Path::new("C:\\data\\claude\\versions\\1.2.3")),
            locks.join("1.2.3.lock")
        );
    }

    #[test]
    fn staging_cleanup_honours_the_orphan_window() {
        let dir = TempDir::new("staging");
        let staging = dir.join("staging");
        fs::create_dir_all(staging.join("1.0.0")).unwrap();
        fs::write(staging.join("1.0.0").join("claude.exe"), b"bin").unwrap();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);

        // Fresh entries are inside the one-hour window.
        assert_eq!(
            cleanup_staging_dirs(&staging, real_now_ms(), ORPHAN_AGE_MS, &debug).unwrap(),
            0
        );
        // Two hours later the same entry is an orphan.
        assert_eq!(
            cleanup_staging_dirs(
                &staging,
                real_now_ms() + 2 * ORPHAN_AGE_MS,
                ORPHAN_AGE_MS,
                &debug
            )
            .unwrap(),
            1
        );
        assert!(!staging.join("1.0.0").exists());
        assert!(
            logs.debug
                .borrow()
                .iter()
                .any(|line| line == "Cleaned up old staging directory: 1.0.0")
        );
        assert_eq!(
            cleanup_staging_dirs(&dir.join("missing"), real_now_ms(), ORPHAN_AGE_MS, &|_| {})
                .unwrap(),
            0
        );
    }

    #[test]
    fn active_locks_protect_their_version_file() {
        let dir = TempDir::new("lock-protect");
        let versions_dir = dir.join("versions");
        let locks_dir = dir.join("locks");
        fs::create_dir_all(&versions_dir).unwrap();
        fs::create_dir_all(&locks_dir).unwrap();
        fs::write(versions_dir.join("1.0.0"), b"bin").unwrap();
        fs::write(versions_dir.join("2.0.0"), b"bin").unwrap();
        write_raw(
            &locks_dir.join("1.0.0.lock"),
            &lock_json(9999, "1.0.0", "C:\\\\opt\\\\claude.exe"),
        );
        write_raw(
            &locks_dir.join("2.0.0.lock"),
            &lock_json(8888, "2.0.0", "C:\\\\opt\\\\claude.exe"),
        );
        let probe = FakeProbe::with_alive(&[9999]).with_command(9999, Some("claude.exe"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);

        let scan = scan_version_dir(&versions_dir).unwrap();
        let protected = protected_by_active_locks(&scan.versions, &locks_dir, &env);
        assert_eq!(protected.len(), 1, "{protected:?}");
        assert!(protected[0].ends_with("1.0.0"), "{protected:?}");
    }

    #[test]
    fn cleanup_protected_set_covers_running_symlink_and_locked_versions() {
        let root = TempDir::new("cleanup-protected");
        let dirs = BaseDirectories::from_roots(
            &root.join("data"),
            &root.join("cache"),
            &root.join("state"),
            &root.join("bin"),
            "win32-x64",
        );
        fs::create_dir_all(&dirs.versions).unwrap();
        fs::create_dir_all(&dirs.locks).unwrap();
        let running = dirs.versions.join("1.0.0");
        fs::write(&running, b"bin").unwrap();
        fs::write(dirs.versions.join("2.0.0"), b"bin").unwrap();
        fs::write(dirs.versions.join("3.0.0"), b"bin").unwrap();
        write_raw(
            &dirs.locks.join("3.0.0.lock"),
            &lock_json(9999, "3.0.0", "C:\\opt\\claude.exe"),
        );
        let probe = FakeProbe::with_alive(&[9999]).with_command(9999, Some("claude.exe"));
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);

        let scan = scan_version_dir(&dirs.versions).unwrap();
        let protected = version_cleanup_protected(&dirs, &scan.versions, Some(&running), &env);
        // The running executable and the live-locked version; 2.0.0 stays
        // eligible. The installed executable is not a symlink here, so it
        // contributes nothing.
        assert_eq!(protected.len(), 2, "{protected:?}");
        assert!(protected.iter().any(|path| path.ends_with("1.0.0")));
        assert!(protected.iter().any(|path| path.ends_with("3.0.0")));
        assert!(!protected.iter().any(|path| path.ends_with("2.0.0")));
    }

    #[test]
    fn lock_current_version_only_locks_binaries_inside_the_versions_dir() {
        let root = TempDir::new("lock-current");
        let dirs = BaseDirectories::from_roots(
            &root.join("data"),
            &root.join("cache"),
            &root.join("state"),
            &root.join("bin"),
            "win32-x64",
        );
        fs::create_dir_all(&dirs.versions).unwrap();
        let inside = dirs.versions.join("1.0.0");
        fs::write(&inside, b"bin").unwrap();
        let outside = root.join("other").join("claude.exe");
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(&outside, b"bin").unwrap();

        let probe = FakeProbe::default();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        let env = lock_env(&probe, &debug, &error);

        assert!(lock_current_version(&dirs, &outside, &env).is_none());
        assert!(!dirs.locks.join("claude.exe.lock").exists());

        let guard = lock_current_version(&dirs, &inside, &env).expect("binary inside versions dir");
        let lock_path = dirs.locks.join("1.0.0.lock");
        assert!(lock_path.exists());
        assert_eq!(read_lock_content(&lock_path).unwrap().pid, CURRENT_PID);
        guard.release(&debug);
        assert!(!lock_path.exists());
    }

    #[test]
    fn force_remove_lock_unlinks_and_logs_a_missing_file() {
        let dir = TempDir::new("force-lock");
        let path = dir.join("1.0.0.lock");
        fs::write(&path, b"{}").unwrap();
        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        force_remove_lock(&path, &debug);
        assert!(!path.exists());
        force_remove_lock(&path, &debug);
        let lines = logs.debug.borrow();
        assert!(
            lines[0].starts_with("Force-removed lock file at"),
            "{lines:?}"
        );
        assert!(
            lines[1].starts_with("Failed to force-remove lock file:"),
            "{lines:?}"
        );
    }

    #[test]
    fn npm_managed_targets_are_never_removed() {
        let dir = TempDir::new("npm-symlink");
        let npm_shim = dir.join("node_modules").join(".bin").join("claude");
        fs::create_dir_all(npm_shim.parent().unwrap()).unwrap();
        fs::write(&npm_shim, b"#!/usr/bin/env node").unwrap();
        assert!(is_npm_symlink(&npm_shim));
        let js_shim = dir.join("claude.js");
        fs::write(&js_shim, b"js").unwrap();
        assert!(is_npm_symlink(&js_shim));

        let native = dir.join("bin").join("claude.exe");
        fs::create_dir_all(native.parent().unwrap()).unwrap();
        fs::write(&native, b"bin").unwrap();
        assert!(!is_npm_symlink(&native));
        assert!(!is_npm_symlink(&dir.join("missing")));

        let logs = TestLog::default();
        let debug = debug_closure(&logs);
        let error = error_closure(&logs);
        remove_installed_symlink(&npm_shim, &debug, &error);
        assert!(npm_shim.exists());
        assert!(logs.debug.borrow()[0].contains("appears to be npm-managed"));

        remove_installed_symlink(&native, &debug, &error);
        assert!(!native.exists());
        // Already gone: a no-op, not an error.
        remove_installed_symlink(&native, &debug, &error);
        assert!(logs.errors.borrow().is_empty());
    }

    #[test]
    fn platform_string_and_base_directories_match_legacy() {
        assert_eq!(
            get_platform_string("win32", "x64", false).unwrap(),
            "win32-x64"
        );
        assert_eq!(
            get_platform_string("darwin", "arm64", false).unwrap(),
            "darwin-arm64"
        );
        assert_eq!(
            get_platform_string("linux", "x64", true).unwrap(),
            "linux-x64-musl"
        );
        assert_eq!(
            get_platform_string("linux", "x64", false).unwrap(),
            "linux-x64"
        );
        assert_eq!(
            get_platform_string("win32", "ia32", false).unwrap_err(),
            "Unsupported architecture: ia32"
        );

        let dirs = BaseDirectories::from_roots(
            Path::new("D:\\data"),
            Path::new("D:\\cache"),
            Path::new("D:\\state"),
            Path::new("D:\\bin"),
            "win32-x64",
        );
        assert_eq!(dirs.versions, PathBuf::from("D:\\data\\claude\\versions"));
        assert_eq!(dirs.staging, PathBuf::from("D:\\cache\\claude\\staging"));
        assert_eq!(dirs.locks, PathBuf::from("D:\\state\\claude\\locks"));
        assert_eq!(dirs.executable, PathBuf::from("D:\\bin\\claude.exe"));
        assert_eq!(dirs.local_bin_dir(), PathBuf::from("D:\\bin"));

        let posix = BaseDirectories::from_roots(
            Path::new("/d/data"),
            Path::new("/d/cache"),
            Path::new("/d/state"),
            Path::new("/d/bin"),
            "linux-x64",
        );
        assert_eq!(posix.executable, PathBuf::from("/d/bin/claude"));
    }

    fn check_dirs(root: &Path) -> BaseDirectories {
        BaseDirectories::from_roots(
            &root.join("data"),
            &root.join("cache"),
            &root.join("state"),
            &root.join("bin"),
            "win32-x64",
        )
    }

    fn native_input<'a>(
        dirs: &'a BaseDirectories,
        path_env: Option<&'a str>,
    ) -> CheckInstallInput<'a> {
        CheckInstallInput {
            force: false,
            installation_checks_disabled: None,
            installation_type: "native",
            config_install_method: None,
            platform: "win32-x64",
            dirs,
            path_env,
            shell_config_path: None,
            home_dir: None,
        }
    }

    #[test]
    fn check_install_gates_skip_runs_that_are_not_native() {
        let root = TempDir::new("check-gates");
        let dirs = check_dirs(&root.path);
        // Nothing exists under `dirs`, so any run past the gate would message.
        let mut input = native_input(&dirs, None);
        input.installation_checks_disabled = Some("1");
        assert!(check_install(&input).is_empty());

        let mut input = native_input(&dirs, None);
        input.installation_type = "development";
        assert!(check_install(&input).is_empty());

        let mut input = native_input(&dirs, None);
        input.installation_type = "npm-global";
        assert!(check_install(&input).is_empty());

        // An explicit `installMethod: native` means the user is trying to use it.
        let mut input = native_input(&dirs, None);
        input.installation_type = "npm-global";
        input.config_install_method = Some("native");
        assert!(!check_install(&input).is_empty());

        let mut input = native_input(&dirs, None);
        input.installation_type = "npm-global";
        input.force = true;
        assert!(!check_install(&input).is_empty());
    }

    #[test]
    fn check_install_reports_missing_directory_executable_and_path() {
        let root = TempDir::new("check-missing");
        let dirs = check_dirs(&root.path);
        let messages = check_install(&native_input(&dirs, None));
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert_eq!(messages[0].message_type, SetupMessageType::Error);
        assert!(
            messages[0].message.contains("does not exist"),
            "{messages:?}"
        );
        assert!(
            messages[1]
                .message
                .contains("claude command is missing or invalid at"),
            "{messages:?}"
        );
        assert!(
            messages[2].message.contains("is not in your PATH"),
            "{messages:?}"
        );
        assert_eq!(messages[2].message_type, SetupMessageType::Path);
        assert!(messages.iter().all(|message| message.user_action_required));
    }

    #[test]
    fn check_install_path_membership_is_case_and_separator_insensitive() {
        let root = TempDir::new("check-path");
        let dirs = check_dirs(&root.path);
        fs::create_dir_all(dirs.local_bin_dir()).unwrap();
        fs::write(&dirs.executable, b"binary").unwrap();
        let bin_dir = dirs.local_bin_dir().to_string_lossy().into_owned();

        // Forward slashes, upper case and a trailing separator all resolve to
        // the same directory.
        let path_env = format!(
            "C:\\Windows\\system32;{}",
            bin_dir.replace('\\', "/").to_uppercase()
        );
        assert!(check_install(&native_input(&dirs, Some(path_env.as_str()))).is_empty());

        let path_env = format!("C:\\Windows\\system32;{bin_dir}\\");
        assert!(check_install(&native_input(&dirs, Some(path_env.as_str()))).is_empty());

        let messages = check_install(&native_input(&dirs, Some("C:\\Windows\\system32")));
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].message_type, SetupMessageType::Path);
        let text = &messages[0].message;
        assert!(
            text.contains("System Properties → Environment Variables"),
            "{text}"
        );
        assert!(text.contains(&bin_dir.replace('/', "\\")), "{text}");
    }

    /// The Unix arm is selected by the injected platform string alone, the same
    /// way the Linux package-manager probes are driven in this module: on a
    /// Windows host `get_platform_string` can only produce `win32-<arch>`.
    #[test]
    fn check_install_non_windows_arm_reports_a_missing_link() {
        let root = TempDir::new("check-unix");
        let dirs = check_dirs(&root.path);
        fs::create_dir_all(dirs.local_bin_dir()).unwrap();
        let bin_dir = dirs.local_bin_dir().to_string_lossy().into_owned();
        let input = CheckInstallInput {
            force: false,
            installation_checks_disabled: None,
            installation_type: "native",
            config_install_method: None,
            platform: "linux-x64",
            dirs: &dirs,
            path_env: Some(bin_dir.as_str()),
            shell_config_path: Some("/home/u/.zshrc"),
            home_dir: Some("/home/u"),
        };
        // `installer.ts:896` splits PATH on `path.delimiter`, so under a POSIX
        // platform string this Win32 `C:\...` bin directory is split at its
        // drive colon and cannot match; the PATH hint is emitted as well. Only
        // the readlink finding is asserted here -- each hint has its own test.
        let messages = check_install(&input);
        let errors: Vec<&SetupMessage> = messages
            .iter()
            .filter(|message| message.message_type == SetupMessageType::Error)
            .collect();
        assert_eq!(errors.len(), 1, "{messages:?}");
        assert!(
            errors[0].message.contains("claude command not found at"),
            "{messages:?}"
        );
    }

    /// `installer.ts:922-936` -- the Unix hint names the injected shell config
    /// file, abbreviated against `homedir()`.
    #[test]
    fn check_install_unix_path_hint_abbreviates_the_shell_config() {
        let root = TempDir::new("check-unix-path");
        let dirs = check_dirs(&root.path);
        fs::create_dir_all(dirs.local_bin_dir()).unwrap();
        fs::write(&dirs.executable, b"binary").unwrap();
        let input = CheckInstallInput {
            force: false,
            installation_checks_disabled: None,
            installation_type: "native",
            config_install_method: None,
            platform: "linux-x64",
            dirs: &dirs,
            path_env: Some("/usr/bin"),
            shell_config_path: Some("/home/u/.zshrc"),
            home_dir: Some("/home/u"),
        };
        // The executable is a valid regular binary, so the PATH hint is the only
        // message.
        let messages = check_install(&input);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].message_type, SetupMessageType::Path);
        let hint = &messages[0].message;
        assert!(hint.contains("~/.zshrc"), "{hint}");
        assert!(!hint.contains("/home/u/.zshrc"), "{hint}");
        assert!(
            hint.contains("export PATH=\"$HOME/.local/bin:$PATH\""),
            "{hint}"
        );
    }

    /// The only platform strings a Windows build can produce are `win32-*`
    /// (`get_platform_string`), so the Windows arm is the only one that can
    /// reach a user: no `~/.local/bin`, no shell-config file, no `export`.
    #[test]
    fn check_install_windows_arm_never_emits_the_unix_hint() {
        let root = TempDir::new("check-win-hint");
        let dirs = check_dirs(&root.path);
        fs::create_dir_all(dirs.local_bin_dir()).unwrap();
        fs::write(&dirs.executable, b"binary").unwrap();
        for platform in ["win32-x64", "win32-arm64"] {
            let input = CheckInstallInput {
                force: false,
                installation_checks_disabled: None,
                installation_type: "native",
                config_install_method: None,
                platform,
                dirs: &dirs,
                path_env: Some("C:\\Windows\\system32"),
                shell_config_path: Some("C:\\Users\\u\\.zshrc"),
                home_dir: Some("C:\\Users\\u"),
            };
            let messages = check_install(&input);
            assert_eq!(messages.len(), 1, "{platform}: {messages:?}");
            assert_eq!(messages[0].message_type, SetupMessageType::Path);
            let text = &messages[0].message;
            assert!(
                text.contains("System Properties → Environment Variables"),
                "{platform}: {text}"
            );
            for forbidden in ["~/.local/bin", "zsh", "export PATH"] {
                assert!(!text.contains(forbidden), "{platform}: {text}");
            }
        }
    }

    #[test]
    fn setup_message_types_match_legacy_strings() {
        assert_eq!(SetupMessageType::Path.as_str(), "path");
        assert_eq!(SetupMessageType::Alias.as_str(), "alias");
        assert_eq!(SetupMessageType::Info.as_str(), "info");
        assert_eq!(SetupMessageType::Error.as_str(), "error");
    }

    // -- package manager: homebrew + Linux package databases ----------------

    #[derive(Default)]
    struct CannedRunner {
        calls: RefCell<Vec<RecordedCall>>,
        replies: RefCell<VecDeque<ExecResult>>,
    }

    impl CannedRunner {
        fn with_replies(replies: Vec<ExecResult>) -> Self {
            CannedRunner {
                calls: RefCell::new(Vec::new()),
                replies: RefCell::new(replies.into()),
            }
        }
    }

    impl CommandRunner for CannedRunner {
        fn run(&self, program: &str, args: &[&str], timeout_ms: u64) -> ExecResult {
            self.calls.borrow_mut().push(RecordedCall {
                program: program.to_string(),
                args: args.iter().map(|arg| arg.to_string()).collect(),
                timeout_ms,
            });
            self.replies.borrow_mut().pop_front().unwrap_or(ExecResult {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    fn ok_stdout(text: &str) -> ExecResult {
        ExecResult {
            code: 0,
            stdout: text.to_string(),
            stderr: String::new(),
        }
    }

    #[test]
    fn homebrew_detection_is_platform_gated() {
        let caskroom = "/opt/homebrew/Caskroom/claude-code/1/claude";
        assert!(detect_homebrew("macos", caskroom));
        assert!(detect_homebrew("linux", caskroom));
        assert!(detect_homebrew("wsl", caskroom));
        assert!(!detect_homebrew("windows", caskroom));
        assert!(!detect_homebrew("unknown", caskroom));
        // An npm-global install under a Homebrew prefix is not a cask install,
        // and the match is case-sensitive like `String.prototype.includes`.
        assert!(!detect_homebrew(
            "macos",
            "/opt/homebrew/lib/node_modules/claude"
        ));
        assert!(!detect_homebrew(
            "macos",
            "/opt/homebrew/caskroom/claude/1/claude"
        ));
    }

    #[test]
    fn linux_probes_use_the_legacy_arguments_and_timeout() {
        let noop = |_: &str| {};
        let commands: [(&str, Vec<ExecResult>, &str, Vec<&str>); 4] = [
            (
                "pacman",
                vec![ok_stdout("/usr/bin/claude is owned by claude-code\n")],
                "pacman",
                vec!["-Qo", "/usr/bin/claude"],
            ),
            (
                "dpkg",
                vec![ok_stdout("claude-code: /usr/bin/claude\n")],
                "dpkg",
                vec!["-S", "/usr/bin/claude"],
            ),
            (
                "rpm",
                vec![ok_stdout("claude-code-1.2.3-1.x86_64\n")],
                "rpm",
                vec!["-qf", "/usr/bin/claude"],
            ),
            (
                "apk",
                vec![ok_stdout("/usr/bin/claude is owned by claude-code\n")],
                "apk",
                vec!["info", "--who-owns", "/usr/bin/claude"],
            ),
        ];
        for (_, replies, program, expected_args) in commands {
            let runner = CannedRunner::with_replies(replies);
            let detected = match program {
                "pacman" => detect_pacman("linux", None, "/usr/bin/claude", &runner, &noop),
                "dpkg" => detect_deb("linux", None, "/usr/bin/claude", &runner, &noop),
                "rpm" => detect_rpm("linux", None, "/usr/bin/claude", &runner, &noop),
                _ => detect_apk("linux", None, "/usr/bin/claude", &runner, &noop),
            };
            assert!(detected, "{program} probe");
            let calls = runner.calls.borrow();
            assert_eq!(calls.len(), 1, "{program}");
            assert_eq!(calls[0].program, program);
            assert_eq!(calls[0].args, expected_args);
            assert_eq!(calls[0].timeout_ms, 5000);
        }
    }

    #[test]
    fn linux_probes_are_gated_by_platform_and_distro_family() {
        let noop = |_: &str| {};
        let runner = CannedRunner::default();
        assert!(!detect_pacman(
            "windows",
            None,
            "/usr/bin/claude",
            &runner,
            &noop
        ));
        assert!(!detect_deb(
            "macos",
            None,
            "/usr/bin/claude",
            &runner,
            &noop
        ));
        assert!(!detect_rpm(
            "windows",
            None,
            "/usr/bin/claude",
            &runner,
            &noop
        ));
        assert!(!detect_apk(
            "windows",
            None,
            "/usr/bin/claude",
            &runner,
            &noop
        ));
        assert!(
            runner.calls.borrow().is_empty(),
            "no probe may exec off-linux"
        );

        // Ubuntu is the Debian family, so pacman is never consulted; dpkg is.
        let ubuntu = OsRelease {
            id: "ubuntu".to_string(),
            id_like: vec!["debian".to_string()],
        };
        assert!(!detect_pacman(
            "linux",
            Some(&ubuntu),
            "/usr/bin/claude",
            &runner,
            &noop
        ));
        assert!(runner.calls.borrow().is_empty());
        assert!(!detect_deb(
            "linux",
            Some(&ubuntu),
            "/usr/bin/claude",
            &runner,
            &noop
        ));
        assert_eq!(runner.calls.borrow()[0].program, "dpkg");

        // An unreadable /etc/os-release falls through to the probe.
        let runner = CannedRunner::with_replies(vec![ok_stdout("owned\n")]);
        assert!(detect_pacman(
            "linux",
            None,
            "/usr/bin/claude",
            &runner,
            &noop
        ));
        assert_eq!(runner.calls.borrow().len(), 1);
    }

    #[test]
    fn package_owner_probe_requires_exit_zero_and_nonempty_stdout() {
        let noop = |_: &str| {};
        // Whitespace-only stdout is truthy in JS, so the probe counts it and
        // logs the trimmed (empty) text.
        let logged = RefCell::new(Vec::<String>::new());
        let log = |line: &str| logged.borrow_mut().push(line.to_string());
        let runner = CannedRunner::with_replies(vec![ok_stdout("   \n")]);
        assert!(detect_deb("linux", None, "/usr/bin/claude", &runner, &log));
        // The legacy template keeps the separator and the trimmed text is empty.
        assert_eq!(logged.borrow()[0], "Detected deb installation: ");

        let runner = CannedRunner::with_replies(vec![ok_stdout("")]);
        assert!(!detect_deb(
            "linux",
            None,
            "/usr/bin/claude",
            &runner,
            &noop
        ));
        let runner = CannedRunner::with_replies(vec![ExecResult {
            code: 1,
            stdout: "claude-code: /usr/bin/claude\n".to_string(),
            stderr: String::new(),
        }]);
        assert!(!detect_deb(
            "linux",
            None,
            "/usr/bin/claude",
            &runner,
            &noop
        ));
    }

    #[test]
    fn full_probe_order_prefers_homebrew_then_winget_then_tool_managers() {
        let noop = |_: &str| {};
        let runner = CannedRunner::default();
        assert_eq!(
            get_package_manager_for(
                "macos",
                "/opt/homebrew/Caskroom/claude-code/1/claude",
                None,
                &runner,
                &noop
            ),
            PackageManager::Homebrew
        );
        // The Windows gate keeps a Caskroom path from being a Homebrew install.
        assert_eq!(
            get_package_manager_for(
                "windows",
                "/opt/homebrew/Caskroom/claude-code/1/claude",
                None,
                &runner,
                &noop
            ),
            PackageManager::Unknown
        );
        assert_eq!(
            get_package_manager_for(
                "windows",
                "C:\\Users\\u\\AppData\\Local\\Microsoft\\WinGet\\Links\\claude.exe",
                None,
                &runner,
                &noop
            ),
            PackageManager::Winget
        );
        assert_eq!(
            get_package_manager_for(
                "darwin",
                "/Users/u/.asdf/installs/claude/1/claude",
                None,
                &runner,
                &noop
            ),
            PackageManager::Asdf
        );
        assert_eq!(
            get_package_manager_for(
                "windows",
                "C:\\Users\\u\\mise\\installs\\claude\\1\\claude.exe",
                None,
                &runner,
                &noop
            ),
            PackageManager::Mise
        );
        assert!(runner.calls.borrow().is_empty(), "path arms never exec");
    }

    #[test]
    fn full_probe_order_falls_through_to_the_linux_package_databases() {
        let logged = RefCell::new(Vec::<String>::new());
        let log = |line: &str| logged.borrow_mut().push(line.to_string());
        let arch = OsRelease {
            id: "arch".to_string(),
            id_like: vec!["arch".to_string()],
        };
        let runner = CannedRunner::with_replies(vec![ok_stdout(
            "/usr/bin/claude is owned by claude-code 1.2.3\n",
        )]);
        assert_eq!(
            get_package_manager_for("linux", "/usr/bin/claude", Some(&arch), &runner, &log),
            PackageManager::Pacman
        );
        assert_eq!(runner.calls.borrow().len(), 1);
        assert_eq!(
            logged.borrow()[0],
            "Detected pacman installation: /usr/bin/claude is owned by claude-code 1.2.3"
        );
    }

    #[test]
    fn detection_env_unknown_platform_never_claims_winget() {
        let noop = |_: &str| {};
        let runner = RecordingRunner::default();
        let env = detect_env(
            Platform::Unknown,
            "C:\\Microsoft\\WinGet\\Packages\\x\\claude.exe",
            None,
            &runner,
            &noop,
        );
        assert_eq!(get_package_manager(&env), PackageManager::Unknown);
        assert!(runner.calls.borrow().is_empty());
    }
}
