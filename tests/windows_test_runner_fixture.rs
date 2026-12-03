#![cfg(windows)]

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Output};

fn output_text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn conpty_capture_returns_a_persistent_loader_failure_after_one_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let program = r#"
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import pty_run

root = Path(sys.argv[2])
attempts = root / 'attempts'
status = root / 'status'
# Exit explicitly so the fixture exercises the status without a Windows fault.
child = '''import ctypes, sys
with open(sys.argv[1], 'a') as f:
    print(ctypes.windll.kernel32.GetErrorMode(), file=f)
ctypes.windll.kernel32.ExitProcess(0xC0000142)'''
code = pty_run.run([sys.executable, '-I', '-B', '-c', child, str(attempts)],
                   root / 'console', status, timeout_s=10, cwd=str(root), kill_on_timeout=True)
assert code == int(status.read_text()) == pty_run.STATUS_DLL_INIT_FAILED, code
modes = [int(line) for line in attempts.read_text().splitlines()]
assert len(modes) == 2 and all(mode & 3 == 3 for mode in modes), modes
"#;
    let output = Command::new("python.exe")
        .args(["-I", "-B", "-c", program])
        .arg(tests)
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", output_text(&output));
}

#[test]
fn windows_test_runner_selects_targets_and_returns_cargo_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("checkout with spaces");
    let outside = tmp.path().join("outside the checkout");
    let scripts = root.join("scripts");
    for dir in [&scripts, &root.join("src"), &root.join("tests"), &outside] {
        fs::create_dir_all(dir).unwrap();
    }
    let script = scripts.join("test.bat");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/test.bat"),
        &script,
    )
    .unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"claudex\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.rs"),
        r#"fn main() {}
#[test] fn unit_probe() { println!("uncaptured unit output"); }
#[test] fn other_unit() {}"#,
    )
    .unwrap();
    fs::write(
        root.join("tests/first.rs"),
        r#"#[test] fn first_integration() {
    assert!(std::env::var_os("CLAUDEX_RUNNER_PROBE_FAIL").is_none(), "intentional fixture failure");
}"#,
    )
    .unwrap();
    fs::write(
        root.join("tests/second.rs"),
        "#[test] fn second_integration() {}\n",
    )
    .unwrap();
    let lock = Command::new(env!("CARGO"))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(lock.status.success(), "{}", output_text(&lock));

    let run = |args: &str, fail: bool| {
        let mut cmd = Command::new("cmd.exe");
        cmd.current_dir(&outside)
            .args(["/D", "/V:OFF", "/C"])
            .raw_arg(format!(r#"call "%CLAUDEX_RUNNER_SCRIPT%" {args}"#))
            .env("CLAUDEX_RUNNER_SCRIPT", &script)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", tmp.path().join("build output"))
            .env("CARGO_TERM_COLOR", "never")
            .env_remove("CLAUDEX_RUNNER_PROBE_FAIL");
        if fail {
            cmd.env("CLAUDEX_RUNNER_PROBE_FAIL", "1");
        }
        cmd.output().unwrap()
    };
    let probes = [
        "unit_probe",
        "other_unit",
        "first_integration",
        "second_integration",
    ];
    for (args, wanted) in [
        ("", [true, true, true, true]),
        ("all", [true, true, true, true]),
        ("unit", [true, true, false, false]),
        ("unit unit_probe", [true, false, false, false]),
        ("integration", [false, false, true, true]),
        ("integration second", [false, false, false, true]),
        ("specific first_integration", [false, false, true, false]),
        ("verbose", [true, true, true, true]),
        ("nocapture", [true, true, true, true]),
    ] {
        let output = run(args, false);
        let text = output_text(&output);
        assert!(output.status.success(), "{args:?}: {text}");
        for (name, included) in probes.into_iter().zip(wanted) {
            assert_eq!(
                text.contains(&format!("test {name} ...")),
                included,
                "{args:?}: {text}"
            );
        }
        if matches!(args, "verbose" | "nocapture") {
            assert!(text.contains("uncaptured unit output"), "{args:?}: {text}");
        }
    }
    let failed = run("integration first", true);
    assert_eq!(failed.status.code(), Some(101), "{}", output_text(&failed));
    assert!(output_text(&failed).contains("intentional fixture failure"));
    for args in [
        "specific",
        "unknown",
        "all extra",
        "integration first extra",
    ] {
        let bad = run(args, false);
        assert_eq!(
            bad.status.code(),
            Some(2),
            "{args:?}: {}",
            output_text(&bad)
        );
    }
    let help = run("--help", false);
    assert!(help.status.success() && output_text(&help).contains("integration [target]"));
}

#[test]
fn temp_home_runner_isolates_real_cargo_tests_and_cleans_up_on_both_exit_codes() {
    use std::{env, path::PathBuf};

    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("probe with spaces");
    let scratch = tmp.path().join("caller scratch & space");
    let original = tmp.path().join("original user");
    let cache = original.join(".cargo");
    let toolchain = env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("USERPROFILE").unwrap()).join(".rustup"));
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/test_with_temp_home.py");
    for dir in [
        project.join("src"),
        scratch.clone(),
        cache.join("registry"),
        cache.join("git"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(original.join("keep-me"), b"untouched").unwrap();
    fs::write(cache.join("registry/probe"), b"cached registry").unwrap();
    fs::write(cache.join("git/probe"), b"cached git").unwrap();
    fs::write(
        cache.join("config.toml"),
        b"invalid TOML: must not be loaded",
    )
    .unwrap();
    fs::write(cache.join("credentials.toml"), b"# synthetic marker only").unwrap();
    fs::write(project.join("Cargo.toml"), "[package]\nname = \"home-probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n").unwrap();
    fs::write(
        project.join("Cargo.lock"),
        "version = 4\n[[package]]\nname = \"home-probe\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    fs::write(project.join("src/lib.rs"), r#"
#[cfg(test)]
fn probe() {
    use std::{collections::HashSet, env, fs, path::PathBuf};
    #[link(name = "kernel32")]
    unsafe extern "system" { fn GetErrorMode() -> u32; }
    assert_eq!(unsafe { GetErrorMode() } & 3, 3, "headless child error mode");
    let dir = |key| PathBuf::from(env::var_os(key).unwrap());
    let root = dir("HOME").parent().unwrap().to_owned();
    println!("\nfixture-run-root={}", root.display());
    let mut distinct = HashSet::new();
    for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
        "CLAUDEX_CONFIG_DIR", "CLAUDE_CONFIG_DIR", "CLAUDEX_TEST_ROOT", "TEMP", "TMP", "CARGO_HOME"] {
        let path = dir(key);
        assert_eq!(path.parent(), Some(root.as_path()), "{key}");
        assert!(distinct.insert(path.clone()), "{key} must have its own directory");
        fs::write(path.join("written-by-test"), b"disposable").unwrap();
    }
    for key in ["ANTHROPIC_API_KEY", "OPENAI_BASE_URL", "SSH_AUTH_SOCK", "GIT_ASKPASS", "GIT_CONFIG_COUNT",
        "CARGO_REGISTRY_TOKEN", "RUSTFLAGS", "MY_USER_PREFERENCE", "PYTHONPATH"] {
        assert!(env::var_os(key).is_none(), "inherited {key}");
    }
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        assert_eq!(env::var(key).unwrap(), "http://127.0.0.1:1");
    }
    assert_eq!(env::var("NO_PROXY").unwrap(), "localhost,127.0.0.1,::1");
    assert_eq!(env::var("GIT_TERMINAL_PROMPT").unwrap(), "0");
    assert_eq!(env::var("GCM_INTERACTIVE").unwrap(), "never");
    assert_eq!(env::var("CARGO_NET_OFFLINE").unwrap(), "true");
    let cache = dir("CARGO_HOME");
    assert_eq!(fs::read(cache.join("registry/probe")).unwrap(), b"cached registry");
    assert_eq!(fs::read(cache.join("git/probe")).unwrap(), b"cached git");
    assert!(!cache.join("credentials.toml").exists() && !cache.join("config.toml").exists());
}
#[test] fn selected_passes() { probe(); }
#[test] fn selected_fails() { probe(); panic!("expected Cargo fixture failure"); }
"#).unwrap();

    let mut previous = None;
    for (name, code) in [("selected_passes", 0), ("selected_fails", 101)] {
        let mut cmd = Command::new("python.exe");
        cmd.env_clear();
        for key in [
            "PATH",
            "PATHEXT",
            "SystemRoot",
            "WINDIR",
            "SystemDrive",
            "ComSpec",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "INCLUDE",
            "LIB",
            "LIBPATH",
            "RUSTUP_TOOLCHAIN",
        ] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "CLAUDEX_CONFIG_DIR",
            "CLAUDE_CONFIG_DIR",
            "CLAUDEX_TEST_ROOT",
        ] {
            cmd.env(key, &original);
        }
        for key in ["TMPDIR", "TEMP", "TMP"] {
            cmd.env(key, &scratch);
        }
        for key in [
            "ANTHROPIC_API_KEY",
            "OPENAI_BASE_URL",
            "SSH_AUTH_SOCK",
            "GIT_ASKPASS",
            "GIT_CONFIG_COUNT",
            "CARGO_REGISTRY_TOKEN",
            "RUSTFLAGS",
            "MY_USER_PREFERENCE",
            "PYTHONPATH",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
        ] {
            cmd.env(key, "synthetic-parent-sentinel");
        }
        if code == 0 {
            cmd.env("CARGO_HOME", &cache);
        }
        let out = cmd
            .env("RUSTUP_HOME", &toolchain)
            .env("CARGO_TARGET_DIR", tmp.path().join("cargo target"))
            .current_dir(tmp.path())
            .args(["-I"])
            .arg(&script)
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .args(["--lib", name, "--", "--exact", "--nocapture"])
            .output()
            .unwrap();
        let text = output_text(&out);
        assert_eq!(out.status.code(), Some(code), "{text}");
        assert!(text.contains("running 1 test"), "{text}");
        if code != 0 {
            assert!(text.contains("expected Cargo fixture failure"), "{text}");
        }
        let root = PathBuf::from(
            text.lines()
                .find_map(|line| line.strip_prefix("fixture-run-root="))
                .unwrap(),
        );
        assert_eq!(
            root.parent().unwrap().canonicalize().unwrap(),
            scratch.canonicalize().unwrap()
        );
        assert!(!root.exists() && fs::read_dir(&scratch).unwrap().next().is_none());
        assert_ne!(previous.as_ref(), Some(&root));
        previous = Some(root);
        assert_eq!(fs::read(original.join("keep-me")).unwrap(), b"untouched");
        assert!(!original.join("written-by-test").exists());
        assert_eq!(
            fs::read(cache.join("registry/probe")).unwrap(),
            b"cached registry"
        );
        assert_eq!(fs::read(cache.join("git/probe")).unwrap(), b"cached git");
    }
}
