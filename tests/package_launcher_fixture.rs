//! Exercise the shipped launcher against this build's real Rust binary.
//! The package root is isolated and contains spaces; no release artifact from
//! an earlier checkout is trusted. Node is an explicit package prerequisite.
use std::{fs, path::Path, process::Command};

fn package_fixture() -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix("claudex package ")
        .tempdir()
        .unwrap();
    fs::create_dir_all(dir.path().join("bin")).unwrap();
    fs::create_dir_all(dir.path().join("target/release")).unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("bin/claudex.cjs"),
        dir.path().join("bin/claudex.cjs"),
    )
    .unwrap();
    let name = if cfg!(windows) {
        "claudex.exe"
    } else {
        "claudex"
    };
    fs::copy(
        env!("CARGO_BIN_EXE_claudex"),
        dir.path().join("target/release").join(name),
    )
    .unwrap();
    dir
}

#[test]
fn installed_launcher_preserves_help_version_and_validation_exit() {
    let dir = package_fixture();
    let outside = tempfile::tempdir().unwrap();
    for args in [
        vec!["--version"],
        vec!["--help"],
        vec!["--definitely-invalid-option"],
    ] {
        let direct = Command::new(env!("CARGO_BIN_EXE_claudex"))
            .current_dir(outside.path())
            .env("CLAUDEX_CONFIG_DIR", outside.path().join("config"))
            .args(&args)
            .output()
            .unwrap();
        let launched = Command::new("node")
            .current_dir(outside.path())
            .env("CLAUDEX_CONFIG_DIR", outside.path().join("config"))
            .arg(dir.path().join("bin/claudex.cjs"))
            .args(&args)
            .output()
            .expect("Node 24+ is required by the npm package");
        assert_eq!(launched.status.code(), direct.status.code(), "{args:?}");
        assert_eq!(launched.stdout, direct.stdout, "stdout for {args:?}");
        assert_eq!(launched.stderr, direct.stderr, "stderr for {args:?}");
    }
}

#[test]
fn missing_native_artifact_exits_nonzero_with_recovery_instruction() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("bin")).unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("bin/claudex.cjs"),
        dir.path().join("bin/claudex.cjs"),
    )
    .unwrap();
    let output = Command::new("node")
        .arg(dir.path().join("bin/claudex.cjs"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cargo build --release --bin claudex")
    );
}
