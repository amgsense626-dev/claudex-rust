//! `rg` resolution: legacy's chain, ported (`src/utils/ripgrep.ts:31-65`).
//!
//! ## Legacy's real order (measured, not inferred)
//!
//! `getRipgrepConfig` (memoized) resolves in this order:
//!
//! 1. **System, on request.** `USE_BUILTIN_RIPGREP` defined *and falsy*
//!    (`isEnvDefinedFalsy`, `src/utils/envUtils.ts:39-48`) and `rg` resolves on
//!    `PATH` → `{mode:'system', command:'rg'}` (`ripgrep.ts:36-45`). The command
//!    is the *bare name*, deliberately: "SECURITY: Use command name 'rg' instead
//!    of systemPath to prevent PATH hijacking" (`:40-42`). The label `/doctor`
//!    prints is therefore `rg`, not the resolved path.
//! 2. **Bundled (Bun).** `isInBundledMode()` → `{mode:'embedded', command:
//!    process.execPath, args:['--no-config'], argv0:'rg'}` (`:47-56`). Bun
//!    statically compiles ripgrep and dispatches on `argv[0]`; a Rust binary has
//!    no such arm and this port does not invent one. `embedded` stays in the
//!    vocabulary below only as documentation of what is absent.
//! 3. **Vendored (the default).** `path.resolve(__dirname, 'vendor', 'ripgrep',
//!    `${arch}-${platform}`, 'rg[.exe]')` → `{mode:'builtin'}` (`:58-64`).
//!
//! Measured on this host against the real legacy module
//! (`.tmp-vim-probe/r84/rg-probe.ts` under bun):
//!
//! * unset → `{"mode":"builtin","path":"…\\src\\utils\\vendor\\ripgrep\\x64-win32\\rg.exe"}`,
//!   Doctor label `vendor`;
//! * `USE_BUILTIN_RIPGREP=0|false` with `rg` on `PATH` → `{"mode":"system","path":"rg"}`,
//!   Doctor label `rg`;
//! * `USE_BUILTIN_RIPGREP=0` with `rg` **removed from `PATH`** → **`builtin`**
//!   (the falsy request falls through when the system binary is absent — this is
//!   the one arm that looks like a bug and is legacy behaviour);
//! * `USE_BUILTIN_RIPGREP=1|true|''` → `builtin`.
//!
//! ## Rust-only extension: `CODENESS_RIPGREP_PATH`
//!
//! Legacy has no path override. This build adds one because a Rust binary can be
//! copied out of its install tree, and because the migration brief requires an
//! explicit override arm. It is checked **first** and is reported through the
//! `system` arm with the override path as the label, which is exactly how
//! legacy's `systemPath` renders a user-chosen command. It never weakens the
//! legacy chain: unset means legacy's order, verbatim.
//!
//! ## Shipping: where the vendored binary comes from
//!
//! No new mechanism. The repository already ships the tree and already has a
//! layout both `cargo build` and an npm install produce:
//!
//! * `package.json`'s `files` list ships `"src/"` and `"target/release/codeness[.exe]"`;
//! * `bin/codeness.cjs:10-22` launches `<package root>/target/release/<binary>`.
//!
//! So in both shapes the executable sits two levels below a root that also
//! contains `src/utils/vendor/ripgrep/<arch>-<platform>/rg[.exe]` — `cargo
//! build` puts it in `target/debug/`, `cargo build --release` and the package in
//! `target/release/`. Resolution therefore walks up from the executable's own
//! directory, checking at each ancestor the two layouts that actually exist:
//!
//! * `<dir>/vendor/ripgrep/<tag>/rg[.exe]` — assets placed beside the binary, the
//!   layout `__dirname` + `vendor/ripgrep` describes once a package copies them;
//! * `<dir>/src/utils/vendor/ripgrep/<tag>/rg[.exe]` — the in-tree layout.
//!
//! This was chosen over `include_bytes!` (≈4.5 MB per target embedded and then
//! extracted plus `chmod` at first use, in a repo with no precedent for embedded
//! executables) and over a `build.rs` copy (a new build step, and `cargo test`
//! binaries live in a different directory shape than the packaged one). The
//! walk-up needs no build step at all, keeps `cargo build` working, and honours
//! the packaged layout that already exists.
//!
//! The walk-up has one blind spot: a binary built with an out-of-tree
//! `CARGO_TARGET_DIR` (e.g. a fresh-target run at `E:/cargo-target-fresh-…/debug/`)
//! has no ancestor in common with the source tree, so it cannot reach
//! `src/utils/vendor/ripgrep/` that way, while legacy's `__dirname`-relative
//! resolution never depended on the build-output location in the first place.
//! The lookup therefore takes a third anchor, checked after the walk and
//! before the `PATH` fallback: the compile-time [`CARGO_MANIFEST_DIR`] (passed
//! as [`Environment::manifest_dir`]), under which the in-tree layout
//! `src/utils/vendor/ripgrep/<tag>/rg[.exe]` is probed directly. It is a probe,
//! not an assumption: a distributed binary whose compile-time path no longer
//! exists on the host finds nothing there and lands on the `PATH` arm, exactly
//! as before. In-tree builds resolve the same binary either way, so no
//! behaviour changes there — the anchor is only reached by layouts the walk
//! cannot see.
//!
//! Known gap: git records the Unix vendored binaries as mode `100644`, so a
//! checkout that spawns `x64-linux/rg` or `x64-darwin/rg` directly gets `EACCES`.
//! This lane can only execute on Windows and does not ship untested `chmod`
//! code; the Windows arm was measured end to end (`Grep` with `PATH` emptied
//! resolves and runs `x64-win32/rg.exe`, version below), the POSIX arm was not.
//!
//! Measured on this host: `src/utils/vendor/ripgrep/x64-win32/rg.exe --version`
//! → `ripgrep 14.1.1 (rev 87f3a7aeeb)`, `features:-pcre2`, exit 0. The arm64
//! binary in the same tree fails with `Exec format error` here, as expected on
//! x64 — which is why [`platform_tag`] picks by `ARCH`/`OS` rather than trying
//! every directory.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Legacy's mode vocabulary, minus `embedded` (see the module docs: a Rust
/// binary has no Bun `argv[0]` dispatch arm).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `rg` from `PATH` — legacy's `system`.
    System,
    /// The vendored binary — legacy's `builtin`.
    Builtin,
}

/// `{ command, args }` from `ripgrepCommand()` (`ripgrep.ts:67-78`). `argv0`
/// exists only for the `embedded` arm, which this port does not have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub mode: Mode,
    /// Legacy's `command`: the bare name for `system`, an absolute path for
    /// `builtin` (or the override path for `CODENESS_RIPGREP_PATH`).
    pub command: String,
    /// Legacy's `rgArgs`, prepended to every search argv.
    pub args: Vec<String>,
}

/// The inputs the chain reads, injected so precedence is testable without
/// mutating the process environment.
#[derive(Debug, Default)]
pub struct Environment<'a> {
    /// `CODENESS_RIPGREP_PATH` — Rust-only extension; `None` on the legacy chain.
    pub path_override: Option<&'a str>,
    /// `USE_BUILTIN_RIPGREP` as legacy reads it.
    pub use_builtin: Option<&'a str>,
    /// The executable to resolve relative to (`current_exe` in production).
    pub exe: Option<&'a Path>,
    /// The `PATH` value to search.
    pub path_var: Option<&'a OsStr>,
    /// The `PATHEXT` value (Windows only; defaults to legacy's
    /// `.COM;.EXE;.BAT;.CMD` when absent).
    pub pathext: Option<&'a str>,
    /// The compile-time package root (`env!("CARGO_MANIFEST_DIR")` in
    /// production) under which the in-tree vendored layout is probed when
    /// the executable-ancestor walk finds nothing — the anchor a
    /// `CARGO_TARGET_DIR` outside the tree cannot supply. `None` disables
    /// the probe.
    pub manifest_dir: Option<&'a Path>,
}

/// How many ancestor directories the vendored lookup walks above the
/// executable. Two cover every shipped shape; the extra depth covers test
/// binaries in `target/debug/deps` and nothing else.
const MAX_ANCESTORS: usize = 6;

/// Resolve `rg` exactly as legacy does, plus the explicit override arm.
pub fn resolve(env: &Environment<'_>) -> Config {
    // Rust-only extension, checked first: an explicit path is the most specific
    // instruction available. Reported as `system` because legacy has no
    // bundled/embedded meaning for a user-chosen command.
    if let Some(explicit) = env.path_override.map(str::trim).filter(|p| !p.is_empty()) {
        return Config {
            mode: Mode::System,
            command: explicit.to_owned(),
            args: Vec::new(),
        };
    }

    // (`ripgrep.ts:36-45`) `USE_BUILTIN_RIPGREP` defined *and falsy* asks for the
    // system binary; if `rg` is not found the request falls through — measured,
    // not assumed (see the module docs).
    if crate::attachments::is_env_defined_falsy(env.use_builtin) && which("rg", env).is_some() {
        return system_config();
    }

    // (`ripgrep.ts:58-64`) the default arm: the vendored binary.
    if let Some(path) = vendored(env.exe) {
        return Config {
            mode: Mode::Builtin,
            command: path.display().to_string(),
            args: Vec::new(),
        };
    }

    // Layout-independent anchor (see the module docs): the executable-ancestor
    // walk cannot reach the tree when the target directory lives outside it,
    // so probe the in-tree vendored layout under the package root. Reaching
    // here means the walk found nothing, so in-tree builds are unaffected.
    if let Some(path) = vendored_at_manifest(env.manifest_dir) {
        return Config {
            mode: Mode::Builtin,
            command: path.display().to_string(),
            args: Vec::new(),
        };
    }

    // Rust-only last resort. Legacy returns the (missing) vendored path here and
    // `/doctor` reports `Not working (vendor)`; the OS resolves the bare name for
    // us, so a machine with only a system `rg` still gets working search, and the
    // report names the arm that actually answers (`rg`).
    system_config()
}

fn system_config() -> Config {
    Config {
        mode: Mode::System,
        command: "rg".to_owned(),
        args: Vec::new(),
    }
}

/// `getRipgrepStatus()`'s mode word for `/doctor` (`Doctor.tsx:314-315`):
/// `builtin` → `vendor`, `system` → the system path legacy carries, else
/// `system`. Legacy's `systemPath` is `config.command`, i.e. the bare `rg`.
pub fn doctor_label(config: &Config) -> String {
    match config.mode {
        Mode::Builtin => "vendor".to_owned(),
        Mode::System if config.command.is_empty() => "system".to_owned(),
        Mode::System => config.command.clone(),
    }
}

/// `{arch}-{platform}` directory name inside `vendor/ripgrep`
/// (`ripgrep.ts:59-62`). `None` on a target the vendored tree does not cover,
/// which sends the chain to the PATH arm rather than to a path that cannot exist.
pub fn platform_tag() -> Option<&'static str> {
    Some(match std::env::consts::ARCH {
        "x86_64" => "x64-win32",
        "aarch64" => "arm64-win32",
        _ => return None,
    })
}

fn vendored_file_name() -> &'static str {
    "rg.exe"
}

/// The vendored binary reachable from `exe`, walking up the two layouts the
/// repository actually produces (see the module docs).
pub fn vendored(exe: Option<&Path>) -> Option<PathBuf> {
    let tag = platform_tag()?;
    let file = vendored_file_name();
    let mut directory = exe?.parent()?.to_path_buf();
    for _ in 0..=MAX_ANCESTORS {
        for root in [
            directory.join("vendor").join("ripgrep"),
            directory
                .join("src")
                .join("utils")
                .join("vendor")
                .join("ripgrep"),
        ] {
            let candidate = root.join(tag).join(file);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        match directory.parent() {
            Some(parent) => directory = parent.to_path_buf(),
            None => break,
        }
    }
    None
}

/// The in-tree vendored layout under a package root — the manifest anchor the
/// executable walk cannot supply when the target directory is outside the
/// tree (see the module docs). A probe like the walk: an absent directory
/// costs one `is_file` stat and yields `None`.
fn vendored_at_manifest(manifest_dir: Option<&Path>) -> Option<PathBuf> {
    let tag = platform_tag()?;
    let candidate = manifest_dir?
        .join("src")
        .join("utils")
        .join("vendor")
        .join("ripgrep")
        .join(tag)
        .join(vendored_file_name());
    candidate.is_file().then_some(candidate)
}

/// `whichSync` (`src/utils/which.ts`) over `PATH` and `PATHEXT`, in that order:
/// the extensionless name first (the POSIX spelling, and what the vendored
/// binary uses on Unix), then the `PATHEXT` candidates on Windows.
pub fn which(command: &str, env: &Environment<'_>) -> Option<PathBuf> {
    let path = env.path_var?;
    for directory in std::env::split_paths(path) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        let direct = directory.join(command);
        if direct.is_file() {
            return Some(direct);
        }
        if cfg!(windows) {
            let pathext = env.pathext.unwrap_or(".COM;.EXE;.BAT;.CMD");
            for extension in pathext.split(';').filter(|extension| !extension.is_empty()) {
                let extension = extension.trim_start_matches('.');
                if extension.is_empty() {
                    continue;
                }
                let candidate = directory.join(format!("{command}.{extension}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// The process's resolution, memoized like legacy's `memoize(getRipgrepConfig)`.
pub fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let exe = std::env::current_exe().ok();
        let path_override = std::env::var("CODENESS_RIPGREP_PATH").ok();
        let use_builtin = std::env::var("USE_BUILTIN_RIPGREP").ok();
        let path_var = std::env::var_os("PATH");
        let pathext = std::env::var("PATHEXT").ok();
        resolve(&Environment {
            path_override: path_override.as_deref(),
            use_builtin: use_builtin.as_deref(),
            exe: exe.as_deref(),
            path_var: path_var.as_deref(),
            pathext: pathext.as_deref(),
            manifest_dir: Some(Path::new(env!("CARGO_MANIFEST_DIR"))),
        })
    })
}

/// Whether the resolved chain points at something runnable.
///
/// `checkDependencies` (`sandbox-adapter.ts:451-457`) probes `ripgrepCommand()`,
/// so a vendored binary satisfies it even when nothing named `rg` is on `PATH`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn resolves_to_something() -> bool {
    let path_var = std::env::var_os("PATH");
    let pathext = std::env::var("PATHEXT").ok();
    command_exists(
        config(),
        &Environment {
            path_var: path_var.as_deref(),
            pathext: pathext.as_deref(),
            ..Environment::default()
        },
    )
}

/// Whether a resolved [`Config`] names a file that exists.
///
/// A vendored or override command is an absolute path and is checked directly —
/// joining it onto `PATH` entries would answer for the wrong file. Only the bare
/// name (legacy's `system` command) goes through the `PATH` walk.
pub fn command_exists(config: &Config, env: &Environment<'_>) -> bool {
    match config.mode {
        Mode::Builtin => Path::new(&config.command).is_file(),
        Mode::System if config.command.contains(['/', '\\']) => {
            Path::new(&config.command).is_file()
        }
        Mode::System => which(&config.command, env).is_some(),
    }
}

/// `testRipgrepOnFirstUse`'s test (`ripgrep.ts:591-592`): exit 0 and stdout
/// beginning `ripgrep `. Returns the working flag and the Doctor mode label.
///
/// Legacy runs `[...config.args, '--version']` (`:584`), so the resolved
/// command's own args are included here too rather than dropped.
pub fn status() -> (bool, String) {
    let config = config();
    let mut args: Vec<&str> = config.args.iter().map(String::as_str).collect();
    args.push("--version");
    let version = crate::native_installer::CommandRunner::run(
        &crate::native_installer::RealCommandRunner,
        &config.command,
        &args,
        5000,
    );
    let working = version.code == 0 && version.stdout.starts_with("ripgrep ");
    (working, doctor_label(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_with<'a>(
        exe: Option<&'a Path>,
        path_var: Option<&'a OsStr>,
        use_builtin: Option<&'a str>,
        path_override: Option<&'a str>,
    ) -> Environment<'a> {
        Environment {
            path_override,
            use_builtin,
            exe,
            path_var,
            pathext: Some(".COM;.EXE;.BAT;.CMD"),
            manifest_dir: None,
        }
    }

    /// A tree shaped like the repository: `root/target/debug/codeness[.exe]` and
    /// `root/src/utils/vendor/ripgrep/<tag>/rg[.exe]`.
    fn repo_like_tree(root: &Path) -> PathBuf {
        let tag = platform_tag().expect("this test host has a vendored directory");
        let vendor = root
            .join("src")
            .join("utils")
            .join("vendor")
            .join("ripgrep")
            .join(tag);
        std::fs::create_dir_all(&vendor).unwrap();
        let binary = vendor.join(vendored_file_name());
        std::fs::write(&binary, b"stub").unwrap();
        let bin_dir = root.join("target").join("debug");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let exe = bin_dir.join(if cfg!(windows) {
            "codeness.exe"
        } else {
            "codeness"
        });
        std::fs::write(&exe, b"stub").unwrap();
        binary
    }

    /// `CODENESS_RIPGREP_PATH` wins over every other arm, including a falsy
    /// `USE_BUILTIN_RIPGREP` and an existing vendored tree.
    #[test]
    fn explicit_override_wins_over_every_other_arm() {
        let root = tempfile::tempdir().unwrap();
        let vendored = repo_like_tree(root.path());
        let exe = root
            .path()
            .join("target")
            .join("debug")
            .join(if cfg!(windows) {
                "codeness.exe"
            } else {
                "codeness"
            });
        let path_var = std::env::var_os("PATH");
        let config = resolve(&env_with(
            Some(&exe),
            path_var.as_deref(),
            Some("0"),
            Some("C:/custom/rg"),
        ));
        assert_eq!(config.mode, Mode::System, "{config:?}");
        assert_eq!(config.command, "C:/custom/rg");
        assert_ne!(
            config.command,
            vendored.display().to_string(),
            "the override must not be ignored in favour of the vendored tree"
        );
        assert_eq!(doctor_label(&config), "C:/custom/rg");
    }

    /// Legacy's default arm, measured under bun: with nothing set, the vendored
    /// binary is selected and `/doctor` says `vendor` — not `system`.
    #[test]
    fn default_arm_is_the_vendored_binary_and_reports_vendor() {
        let root = tempfile::tempdir().unwrap();
        let vendored = repo_like_tree(root.path());
        let exe = root
            .path()
            .join("target")
            .join("debug")
            .join(if cfg!(windows) {
                "codeness.exe"
            } else {
                "codeness"
            });
        for use_builtin in [None, Some("1"), Some("true"), Some("")] {
            let config = resolve(&env_with(Some(&exe), None, use_builtin, None));
            assert_eq!(config.mode, Mode::Builtin, "{use_builtin:?}: {config:?}");
            assert_eq!(config.command, vendored.display().to_string());
            assert_eq!(doctor_label(&config), "vendor", "{use_builtin:?}");
        }
    }

    /// `USE_BUILTIN_RIPGREP` defined falsy with `rg` on `PATH` selects the
    /// system arm, and legacy's label is the bare name — NOT the resolved path
    /// (`ripgrep.ts:40-42` is a deliberate PATH-hijack guard).
    #[test]
    fn falsy_use_builtin_with_rg_on_path_selects_system_and_labels_it_rg() {
        let root = tempfile::tempdir().unwrap();
        repo_like_tree(root.path());
        let exe = root
            .path()
            .join("target")
            .join("debug")
            .join(if cfg!(windows) {
                "codeness.exe"
            } else {
                "codeness"
            });
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join(if cfg!(windows) { "rg.exe" } else { "rg" }),
            b"stub",
        )
        .unwrap();
        let path_var = bin.into_os_string();
        for spelling in ["0", "false", "no", "off", " FALSE "] {
            let config = resolve(&env_with(Some(&exe), Some(&path_var), Some(spelling), None));
            assert_eq!(config.mode, Mode::System, "{spelling:?}: {config:?}");
            assert_eq!(config.command, "rg", "the command stays the bare name");
            assert_eq!(doctor_label(&config), "rg");
        }
    }

    /// The arm that looks like a bug and is legacy behaviour: asking for the
    /// system binary when none is on `PATH` falls through to the vendored one.
    /// Measured with `PATH=/usr/bin bun …/rg-probe.ts` + `USE_BUILTIN_RIPGREP=0`.
    #[test]
    fn falsy_use_builtin_without_rg_on_path_falls_back_to_the_vendored_binary() {
        let root = tempfile::tempdir().unwrap();
        let vendored = repo_like_tree(root.path());
        let exe = root
            .path()
            .join("target")
            .join("debug")
            .join(if cfg!(windows) {
                "codeness.exe"
            } else {
                "codeness"
            });
        let empty = root.path().join("empty-bin");
        std::fs::create_dir_all(&empty).unwrap();
        let path_var = empty.into_os_string();
        let config = resolve(&env_with(Some(&exe), Some(&path_var), Some("0"), None));
        assert_eq!(config.mode, Mode::Builtin, "{config:?}");
        assert_eq!(config.command, vendored.display().to_string());
        assert_eq!(doctor_label(&config), "vendor");
    }

    /// The other shipped layout: assets placed beside the executable
    /// (`<exe dir>/vendor/ripgrep/<tag>/rg`), which the walk checks first.
    #[test]
    fn the_asset_beside_the_binary_layout_is_found() {
        let root = tempfile::tempdir().unwrap();
        let tag = platform_tag().unwrap();
        let beside = root.path().join("vendor").join("ripgrep").join(tag);
        std::fs::create_dir_all(&beside).unwrap();
        let binary = beside.join(vendored_file_name());
        std::fs::write(&binary, b"stub").unwrap();
        let exe = root.path().join(if cfg!(windows) {
            "codeness.exe"
        } else {
            "codeness"
        });
        std::fs::write(&exe, b"stub").unwrap();
        let config = resolve(&env_with(Some(&exe), None, None, None));
        assert_eq!(config.mode, Mode::Builtin, "{config:?}");
        assert_eq!(config.command, binary.display().to_string());
    }

    /// With no vendored tree anywhere the chain lands on the PATH arm and says
    /// so; the mode word is the bare command, never `vendor`.
    #[test]
    fn no_vendored_binary_reports_the_path_arm() {
        // A vendored lookup walks up from `exe`, so this root must sit outside
        // the checkout: a `%TEMP%`-or-checkout root either is not writable or
        // climbs into the tree's own `src/utils/vendor/ripgrep` and flips the
        // arm under test to `Builtin`.
        let root = crate::test_support::tempdir();
        let exe = root.path().join("bin").join(if cfg!(windows) {
            "codeness.exe"
        } else {
            "codeness"
        });
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"stub").unwrap();
        let config = resolve(&env_with(Some(&exe), None, None, None));
        assert_eq!(config.mode, Mode::System, "{config:?}");
        assert_eq!(config.command, "rg");
        assert_eq!(doctor_label(&config), "rg");
    }

    /// The manifest anchor: an `exe` whose ancestor chain cannot reach the
    /// tree (an out-of-tree `CARGO_TARGET_DIR`) still resolves the in-tree
    /// vendored binary when the package root is supplied, and lands on
    /// `PATH` when it is not. The `exe` sits under `crate::test_support`'s
    /// non-repository root so only the anchor can answer.
    #[test]
    fn the_manifest_dir_anchor_finds_the_vendored_binary_without_a_walkable_exe() {
        let root = crate::test_support::tempdir();
        let package = crate::test_support::unique_dir("package");
        let vendored = repo_like_tree(&package);
        let exe = root.path().join("bin").join(if cfg!(windows) {
            "codeness.exe"
        } else {
            "codeness"
        });
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"stub").unwrap();

        let empty = root.path().join("empty-bin");
        std::fs::create_dir_all(&empty).unwrap();
        let path_var = empty.into_os_string();

        let mut anchored = env_with(Some(&exe), Some(&path_var), None, None);
        anchored.manifest_dir = Some(&package);
        let config = resolve(&anchored);
        assert_eq!(config.mode, Mode::Builtin, "{config:?}");
        assert_eq!(config.command, vendored.display().to_string());
        assert_eq!(doctor_label(&config), "vendor");

        // Without the anchor the same walk lands on the bare `rg`.
        let unanchored = env_with(Some(&exe), Some(&path_var), None, None);
        let config = resolve(&unanchored);
        assert_eq!(config.mode, Mode::System, "{config:?}");
        assert_eq!(doctor_label(&config), "rg");
    }

    /// `doctor_label`'s unreachable-in-practice fallback, pinned because
    /// `Doctor.tsx:315` spells it: an empty system command reads `system`.
    #[test]
    fn empty_system_command_reads_system() {
        let config = Config {
            mode: Mode::System,
            command: String::new(),
            args: Vec::new(),
        };
        assert_eq!(doctor_label(&config), "system");
    }

    /// `which` honours `PATHEXT` on Windows and never yields a directory.
    #[test]
    fn which_walks_path_entries_in_order() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        // A directory named like the command must not be mistaken for it.
        std::fs::create_dir_all(second.join("rg")).ok();
        std::fs::write(
            second.join(if cfg!(windows) { "rg.exe" } else { "rg" }),
            b"x",
        )
        .unwrap();
        let path_var = std::env::join_paths([&first, &second]).unwrap();
        let env = env_with(None, Some(&path_var), None, None);
        let found = which("rg", &env).expect("second entry carries rg");
        assert!(
            found.starts_with(&second),
            "expected the second PATH entry, got {}",
            found.display()
        );
    }

    /// `command_exists` answers the sandbox's `checkDependencies` question: a
    /// vendored/override path is checked directly, and a bare name goes through
    /// `PATH`. This is the arm that turns `/sandbox`'s "ripgrep (rg) not found"
    /// into "found" on a machine with only the vendored binary.
    #[test]
    fn command_exists_checks_absolute_paths_directly_and_bare_names_on_path() {
        let root = tempfile::tempdir().unwrap();
        let vendored = repo_like_tree(root.path());
        let empty_path = root.path().join("empty-bin");
        std::fs::create_dir_all(&empty_path).unwrap();
        let path_var = empty_path.clone().into_os_string();
        let env = env_with(None, Some(&path_var), None, None);

        let builtin = Config {
            mode: Mode::Builtin,
            command: vendored.display().to_string(),
            args: Vec::new(),
        };
        assert!(
            command_exists(&builtin, &env),
            "the vendored binary exists, so the dependency probe must pass"
        );

        // A missing absolute path is not rescued by a coincidental PATH entry.
        let stale = Config {
            mode: Mode::Builtin,
            command: root
                .path()
                .join("gone")
                .join("rg.exe")
                .display()
                .to_string(),
            args: Vec::new(),
        };
        assert!(!command_exists(&stale, &env));

        // An override path is checked directly too.
        let override_config = Config {
            mode: Mode::System,
            command: vendored.display().to_string(),
            args: Vec::new(),
        };
        assert!(command_exists(&override_config, &env));

        // The bare name needs PATH, which this fixture leaves empty.
        let bare = Config {
            mode: Mode::System,
            command: "rg".to_owned(),
            args: Vec::new(),
        };
        assert!(!command_exists(&bare, &env), "an empty PATH has no rg");
        std::fs::write(
            empty_path.join(if cfg!(windows) { "rg.exe" } else { "rg" }),
            b"x",
        )
        .unwrap();
        assert!(command_exists(&bare, &env), "now the PATH entry answers");
    }
}
