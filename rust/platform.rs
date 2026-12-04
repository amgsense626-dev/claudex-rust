
//! Host platform, system-directory and cwd-override tables from
//! `src/utils/platform.ts`, `src/utils/systemDirectories.ts` and
//! `src/utils/cwd.ts`.
//!
//! Every arm takes its host input as an argument (`process.platform` spelling,
//! `/proc/version`, `/etc/os-release`, `USERPROFILE`, the XDG variables), so
//! the WSL and distro arms stay testable on this Windows-only build.
//! [`Platform::current`] is the only host-reading entry point.
//!
//! `crate::computer_use::platforms::Platform` is the computer-use driver
//! trait; it is a different surface and is not touched here.
//!
//! `cwd.ts` uses `AsyncLocalStorage`; the Rust twin is a thread-local stack.
//! It therefore does not follow work handed to another thread — callers that
//! do that (the agent runner) pass the cwd explicitly.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum Platform {
    Macos,
    Windows,
    Wsl,
    Linux,
    Unknown,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl Platform {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Windows => "windows",
            Self::Wsl => "wsl",
            Self::Linux => "linux",
            Self::Unknown => "unknown",
        }
    }

    /// `getPlatform` (`src/utils/platform.ts:13-49`) as data. `linux` consults
    /// `/proc/version`; a read failure keeps the plain `linux` answer.
    pub fn from_node_platform(platform: &str, proc_version: Option<&str>) -> Self {
        match platform {
            "darwin" => Self::Macos,
            "win32" => Self::Windows,
            "linux" => match proc_version {
                Some(version) if is_wsl_proc_version(version) => Self::Wsl,
                _ => Self::Linux,
            },
            _ => Self::Unknown,
        }
    }

    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Macos
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            match std::fs::read_to_string("/proc/version") {
                Ok(version) => Self::from_node_platform("linux", Some(&version)),
                Err(_) => Self::Linux,
            }
        } else {
            Self::Unknown
        }
    }

    pub fn is_supported(self) -> bool {
        SUPPORTED_PLATFORMS.contains(&self)
    }
}

/// `SUPPORTED_PLATFORMS` (`src/utils/platform.ts:11`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SUPPORTED_PLATFORMS: [Platform; 2] = [Platform::Macos, Platform::Wsl];

/// `getPlatform`'s WSL probe: lowercased `/proc/version` contains `microsoft`
/// or `wsl`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_wsl_proc_version(proc_version: &str) -> bool {
    let lower = proc_version.to_ascii_lowercase();
    lower.contains("microsoft") || lower.contains("wsl")
}

/// `getWslVersion` (`src/utils/platform.ts:51-81`): `/WSL(\d+)/i` first, then
/// `1` for the original `microsoft`-only format, then `None`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn wsl_version_from_proc_version(proc_version: &str) -> Option<String> {
    let bytes = proc_version.as_bytes();
    let mut index = 0;
    while index + 3 <= bytes.len() {
        if bytes[index..index + 3].eq_ignore_ascii_case(b"wsl") {
            let start = index + 3;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start {
                return Some(proc_version[start..end].to_owned());
            }
        }
        index += 1;
    }
    if proc_version.to_ascii_lowercase().contains("microsoft") {
        return Some("1".to_owned());
    }
    None
}

/// The host probe for [`wsl_version_from_proc_version`]; `process.platform`
/// must be `linux`, so a Windows host answers `None`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn current_wsl_version() -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::fs::read_to_string("/proc/version")
        .ok()
        .and_then(|version| wsl_version_from_proc_version(&version))
}

/// `LinuxDistroInfo` (`src/utils/platform.ts:83-87`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LinuxDistroInfo {
    pub linux_distro_id: Option<String>,
    pub linux_distro_version: Option<String>,
    pub linux_kernel: String,
}

/// `getLinuxDistroInfo` (`src/utils/platform.ts:89-117`). The legacy guard is
/// `process.platform !== 'linux'`, so WSL qualifies even though
/// [`Platform::from_node_platform`] reports `wsl` for the same process.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn linux_distro_info_from(
    platform: Platform,
    os_release: Option<&str>,
    linux_kernel: &str,
) -> Option<LinuxDistroInfo> {
    if !matches!(platform, Platform::Linux | Platform::Wsl) {
        return None;
    }
    let mut info = LinuxDistroInfo {
        linux_distro_id: None,
        linux_distro_version: None,
        linux_kernel: linux_kernel.to_owned(),
    };
    if let Some(content) = os_release {
        for line in content.split('\n') {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.strip_prefix('"').unwrap_or(value);
            let value = value.strip_suffix('"').unwrap_or(value);
            match key {
                "ID" => info.linux_distro_id = Some(value.to_owned()),
                "VERSION_ID" => info.linux_distro_version = Some(value.to_owned()),
                _ => {}
            }
        }
    }
    Some(info)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn current_linux_distro_info() -> Option<LinuxDistroInfo> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|value| value.trim_end().to_owned())
        .unwrap_or_default();
    let os_release = std::fs::read_to_string("/etc/os-release").ok();
    linux_distro_info_from(Platform::current(), os_release.as_deref(), &kernel)
}

/// The four keys of `SystemDirectories` (`src/utils/systemDirectories.ts:5-11`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SystemDirectories {
    pub home: PathBuf,
    pub desktop: PathBuf,
    pub documents: PathBuf,
    pub downloads: PathBuf,
}

/// `getSystemDirectories` (`src/utils/systemDirectories.ts:27-74`). `HOME`
/// stays the home directory on every platform; Windows hangs the three folders
/// off `USERPROFILE || homedir()` and Linux/WSL read the three `XDG_*`
/// variables, where an empty value is falsy and falls back.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn system_directories_from(
    platform: Platform,
    home: &Path,
    env: impl Fn(&str) -> Option<String>,
) -> SystemDirectories {
    let defaults = SystemDirectories {
        home: home.to_path_buf(),
        desktop: home.join("Desktop"),
        documents: home.join("Documents"),
        downloads: home.join("Downloads"),
    };
    match platform {
        Platform::Windows => {
            let base = env("USERPROFILE")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.to_path_buf());
            SystemDirectories {
                home: home.to_path_buf(),
                desktop: base.join("Desktop"),
                documents: base.join("Documents"),
                downloads: base.join("Downloads"),
            }
        }
        Platform::Linux | Platform::Wsl => SystemDirectories {
            home: home.to_path_buf(),
            desktop: non_empty_env(&env, "XDG_DESKTOP_DIR").unwrap_or(defaults.desktop),
            documents: non_empty_env(&env, "XDG_DOCUMENTS_DIR").unwrap_or(defaults.documents),
            downloads: non_empty_env(&env, "XDG_DOWNLOAD_DIR").unwrap_or(defaults.downloads),
        },
        Platform::Macos | Platform::Unknown => defaults,
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn non_empty_env(env: &impl Fn(&str) -> Option<String>, key: &str) -> Option<PathBuf> {
    env(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn system_directories_current() -> SystemDirectories {
    let home = crate::config::home_dir().unwrap_or_default();
    system_directories_from(Platform::current(), &home, |key| std::env::var(key).ok())
}

/// `VCS_MARKERS` (`src/utils/platform.ts:119-128`), in table order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const VCS_MARKERS: [(&str, &str); 8] = [
    (".git", "git"),
    (".hg", "mercurial"),
    (".svn", "svn"),
    (".p4config", "perforce"),
    ("$tf", "tfs"),
    (".tfvc", "tfs"),
    (".jj", "jujutsu"),
    (".sl", "sapling"),
];

/// `detectVcs` (`src/utils/platform.ts:129-152`). `P4PORT` inserts `perforce`
/// before the directory scan; the scan is case-sensitive and deduped in
/// `VCS_MARKERS` order, matching the legacy insertion-ordered `Set`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn detect_vcs_from(p4_port: Option<&str>, entries: Option<&[String]>) -> Vec<String> {
    let mut detected: Vec<String> = Vec::new();
    if p4_port.is_some_and(|value| !value.is_empty()) {
        detected.push("perforce".to_owned());
    }
    if let Some(entries) = entries {
        for (marker, vcs) in VCS_MARKERS {
            if entries.iter().any(|entry| entry == marker)
                && !detected.iter().any(|seen| seen == vcs)
            {
                detected.push(vcs.to_owned());
            }
        }
    }
    detected
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn detect_vcs(dir: Option<&Path>) -> Vec<String> {
    let p4_port = std::env::var("P4PORT").ok();
    let entries = dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .and_then(|target| std::fs::read_dir(target).ok())
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        });
    detect_vcs_from(p4_port.as_deref(), entries.as_deref())
}

thread_local! {
    static CWD_OVERRIDES: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// `runWithCwdOverride` (`src/utils/cwd.ts:12-14`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn run_with_cwd_override<T>(cwd: &Path, f: impl FnOnce() -> T) -> T {
    struct PopOnDrop;
    impl Drop for PopOnDrop {
        fn drop(&mut self) {
            CWD_OVERRIDES.with(|stack| {
                stack.borrow_mut().pop();
            });
        }
    }
    CWD_OVERRIDES.with(|stack| stack.borrow_mut().push(cwd.to_path_buf()));
    let _pop = PopOnDrop;
    f()
}

/// `pwd` (`src/utils/cwd.ts:19-21`): the override, else the process cwd,
/// whose `Err` is the analogue of `getCwdState()` throwing.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn pwd() -> std::io::Result<PathBuf> {
    if let Some(cwd) = CWD_OVERRIDES.with(|stack| stack.borrow().last().cloned()) {
        return Ok(cwd);
    }
    std::env::current_dir()
}

/// `getCwd` (`src/utils/cwd.ts:26-32`): any `pwd` failure falls back to the
/// original working directory captured at startup.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_cwd(original_cwd: &Path) -> PathBuf {
    get_cwd_from(pwd(), original_cwd)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn get_cwd_from(pwd: std::io::Result<PathBuf>, original_cwd: &Path) -> PathBuf {
    pwd.unwrap_or_else(|_| original_cwd.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn platform_table_maps_node_spellings_and_wsl_markers() {
        assert_eq!(
            Platform::from_node_platform("darwin", None),
            Platform::Macos
        );
        assert_eq!(
            Platform::from_node_platform("win32", None),
            Platform::Windows
        );
        assert_eq!(
            Platform::from_node_platform("linux", Some("Linux version 6.8.0")),
            Platform::Linux
        );
        assert_eq!(
            Platform::from_node_platform("linux", Some("4.4.0-19041-Microsoft")),
            Platform::Wsl
        );
        assert_eq!(
            Platform::from_node_platform("linux", Some("5.15.90.1-microsoft-standard-WSL2")),
            Platform::Wsl
        );
        assert_eq!(Platform::from_node_platform("aix", None), Platform::Unknown);
        assert_eq!(
            Platform::from_node_platform("darwin", Some("microsoft")),
            Platform::Macos
        );
    }

    #[test]
    fn platform_support_is_macos_and_wsl_only() {
        assert_eq!(SUPPORTED_PLATFORMS, [Platform::Macos, Platform::Wsl]);
        assert!(Platform::Macos.is_supported());
        assert!(Platform::Wsl.is_supported());
        for platform in [Platform::Windows, Platform::Linux, Platform::Unknown] {
            assert!(!platform.is_supported());
        }
        assert_eq!(Platform::Windows.as_str(), "windows");
        assert_eq!(Platform::Unknown.as_str(), "unknown");
    }

    #[test]
    fn platform_current_is_windows_on_this_build() {
        assert_eq!(Platform::current(), Platform::Windows);
        assert_eq!(current_wsl_version(), None);
    }

    #[test]
    fn wsl_version_reads_the_marker_then_the_microsoft_default() {
        assert_eq!(
            wsl_version_from_proc_version("5.15.90.1-microsoft-standard-WSL2").as_deref(),
            Some("2")
        );
        assert_eq!(
            wsl_version_from_proc_version("4.4.0-19041-Microsoft").as_deref(),
            Some("1")
        );
        assert_eq!(
            wsl_version_from_proc_version("WSL3 preview").as_deref(),
            Some("3")
        );
        assert_eq!(
            wsl_version_from_proc_version("wsl12\n").as_deref(),
            Some("12")
        );
        assert_eq!(wsl_version_from_proc_version("WSL without digits"), None);
        assert_eq!(wsl_version_from_proc_version("Linux version 6.8.0"), None);
    }

    #[test]
    fn linux_distro_info_parses_os_release_and_strips_quotes() {
        let info = linux_distro_info_from(
            Platform::Linux,
            Some("NAME=\"Ubuntu\"\nID=ubuntu\nVERSION_ID=\"24.04\"\nID_LIKE=debian\n"),
            "6.8.0-31-generic",
        )
        .unwrap();
        assert_eq!(info.linux_distro_id.as_deref(), Some("ubuntu"));
        assert_eq!(info.linux_distro_version.as_deref(), Some("24.04"));
        assert_eq!(info.linux_kernel, "6.8.0-31-generic");

        let info = linux_distro_info_from(
            Platform::Wsl,
            Some("VERSION_ID=\"1\"\nID=alpine"),
            "5.15.90.1",
        )
        .unwrap();
        assert_eq!(info.linux_distro_id.as_deref(), Some("alpine"));
        assert_eq!(info.linux_distro_version.as_deref(), Some("1"));
    }

    #[test]
    fn linux_distro_info_requires_a_linux_process_and_tolerates_a_missing_file() {
        assert!(linux_distro_info_from(Platform::Windows, Some("ID=ubuntu"), "10.0").is_none());
        assert!(linux_distro_info_from(Platform::Macos, None, "24.0").is_none());
        let info = linux_distro_info_from(Platform::Linux, None, "6.8").unwrap();
        assert_eq!(
            info,
            LinuxDistroInfo {
                linux_distro_id: None,
                linux_distro_version: None,
                linux_kernel: "6.8".into(),
            }
        );
    }

    #[test]
    fn system_directories_windows_use_userprofile_and_keep_home() {
        let home = PathBuf::from(r"C:\Users\home");
        let dirs = system_directories_from(
            Platform::Windows,
            &home,
            env_from(&[("USERPROFILE", r"D:\Profiles\work")]),
        );
        assert_eq!(dirs.home, home);
        assert_eq!(
            dirs.desktop,
            PathBuf::from(r"D:\Profiles\work").join("Desktop")
        );
        assert_eq!(
            dirs.documents,
            PathBuf::from(r"D:\Profiles\work").join("Documents")
        );
        assert_eq!(
            dirs.downloads,
            PathBuf::from(r"D:\Profiles\work").join("Downloads")
        );

        let dirs = system_directories_from(Platform::Windows, &home, |key| match key {
            "USERPROFILE" => Some(String::new()),
            _ => None,
        });
        assert_eq!(dirs.desktop, home.join("Desktop"));
        assert_eq!(dirs.documents, home.join("Documents"));
        assert_eq!(dirs.downloads, home.join("Downloads"));
    }

    #[test]
    fn system_directories_linux_honours_xdg_and_empty_falls_back() {
        let home = PathBuf::from("/home/me");
        let dirs = system_directories_from(
            Platform::Linux,
            &home,
            env_from(&[
                ("XDG_DESKTOP_DIR", "/data/desk"),
                ("XDG_DOCUMENTS_DIR", ""),
                ("XDG_DOWNLOAD_DIR", "/data/dl"),
            ]),
        );
        assert_eq!(dirs.desktop, PathBuf::from("/data/desk"));
        assert_eq!(dirs.documents, home.join("Documents"));
        assert_eq!(dirs.downloads, PathBuf::from("/data/dl"));

        let wsl = system_directories_from(Platform::Wsl, &home, env_from(&[]));
        assert_eq!(wsl.desktop, home.join("Desktop"));
        assert_eq!(wsl.documents, home.join("Documents"));
        assert_eq!(wsl.downloads, home.join("Downloads"));
    }

    #[test]
    fn system_directories_macos_and_unknown_share_defaults() {
        let home = PathBuf::from("/Users/me");
        for platform in [Platform::Macos, Platform::Unknown] {
            let dirs = system_directories_from(
                platform,
                &home,
                env_from(&[("XDG_DESKTOP_DIR", "/ignored")]),
            );
            assert_eq!(dirs.home, home);
            assert_eq!(dirs.desktop, home.join("Desktop"));
            assert_eq!(dirs.documents, home.join("Documents"));
            assert_eq!(dirs.downloads, home.join("Downloads"));
        }
    }

    #[test]
    fn vcs_markers_follow_p4port_then_the_marker_table() {
        let entries = vec![
            ".jj".to_owned(),
            "$tf".to_owned(),
            ".tfvc".to_owned(),
            ".git".to_owned(),
        ];
        assert_eq!(
            detect_vcs_from(Some("ssl:host:1666"), Some(&entries)),
            ["perforce", "git", "tfs", "jujutsu"]
        );
        assert_eq!(
            detect_vcs_from(Some(""), Some(&entries)),
            ["git", "tfs", "jujutsu"]
        );
        assert_eq!(detect_vcs_from(Some("p4"), None), ["perforce"]);
        assert_eq!(detect_vcs_from(None, Some(&[])), Vec::<String>::new());
    }

    #[test]
    fn detect_vcs_reads_a_directory_and_ignores_unknown_entries() {
        let dir = crate::test_support::root()
            .join("lane-fixtures")
            .join("platform-vcs");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".jj"), "").unwrap();
        std::fs::write(dir.join("unrelated"), "").unwrap();
        let detected = detect_vcs(Some(&dir));
        assert!(detected.iter().any(|vcs| vcs == "git"));
        assert!(detected.iter().any(|vcs| vcs == "jujutsu"));
        assert!(!detected.iter().any(|vcs| vcs == "tfs"));
    }

    #[test]
    fn cwd_override_stack_restores_the_previous_directory() {
        let outer = PathBuf::from("C:/lane/outer");
        let inner = PathBuf::from("C:/lane/inner");
        run_with_cwd_override(&outer, || {
            assert_eq!(pwd().unwrap(), outer);
            run_with_cwd_override(&inner, || assert_eq!(pwd().unwrap(), inner));
            assert_eq!(pwd().unwrap(), outer);
        });
        assert!(pwd().is_ok());
    }

    #[test]
    fn get_cwd_falls_back_to_the_original_directory() {
        let original = PathBuf::from("C:/lane/original");
        assert_eq!(
            get_cwd_from(Err(std::io::Error::other("gone")), &original),
            original
        );
        assert_eq!(
            get_cwd_from(Ok(PathBuf::from("C:/lane/live")), &original),
            PathBuf::from("C:/lane/live")
        );
    }
}
