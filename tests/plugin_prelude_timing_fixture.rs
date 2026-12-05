//! PLUGIN-PRELUDE-TIMING — the install prelude is printed *before* the fetch.
//!
//! ## What this pins
//!
//! `codeness plugin install demo@tools` prints `Installing plugin "demo@tools"...`
//! from the callback in `rust/commands.rs:1321`, fired once scope validation has
//! passed (`:1412`). Everything the install then does to the disk comes later:
//! the first state-file read is `:1437`/`:1446`, staging is `:2016`, and the three
//! success artifacts are the versioned cache entry (`:2043`),
//! `installed_plugins.json` (`:2049`) and the `enabledPlugins` write (`:1463`).
//!
//! A log-ordering assertion (`stdout` line appears before "clone failed") would
//! not prove that: both lines are written by the same process, and any buffering
//! change could reorder the *observation* without changing the *sequence*. The
//! oracle here is process liveness instead. A fake git, injected through
//! `CODENESS_PLUGIN_GIT_EXE` (`rust/plugins.rs:4250`, resolved at `:4739-4761`),
//! blocks inside the clone until the test releases it. While the install is
//! therefore provably stuck mid-fetch — the fake git has signalled that it
//! started and has not exited — the test checks:
//!
//! * the prelude line has already arrived on the child's stdout, and
//! * none of the three install artifacts exists yet, and
//! * the child is still running.
//!
//! Then the release marker is written, the clone fails (exit 1, stderr), and the
//! install is asserted to fail with no residue.
//!
//! ## Known and deliberately not asserted
//!
//! `stage_plugin_content_dir` (`rust/plugins.rs:5831`) creates
//! `plugins/cache/.stage-<pid>-<millis>-…` *before* the fetch, so a staging
//! directory legitimately exists at the blocked moment. It is not an install
//! artifact; only its cleanup after the failure is asserted.
//!
//! ## Host notes
//!
//! The fake git is a `.cmd` batch file: this host's `Command::new` spawns it
//! directly (verified), and `run_git` treats it like any other git executable.
//! Roots live under `CARGO_TARGET_TMPDIR` (the cargo target tree), because this
//! host's sandbox denies a cwd-scoped process writes into the OS temp dir.
//! `CODENESS_CONFIG_DIR`, `HOME` and `USERPROFILE` are all isolated, so nothing
//! here can touch the real user profile.

use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

/// The exact prelude line legacy prints (`pluginCliCommands.ts:109-118`).
const PRELUDE: &str = "Installing plugin \"demo@tools\"...";

/// The fake git's release signal, echoed by the install failure.
const FAKE_GIT_FAILURE: &str = "fake git: clone refused by the prelude timing fixture";

fn root(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("plugin_prelude_timing_fixture")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("test root");
    dir
}

fn installed_plugins_path(config: &Path) -> PathBuf {
    config.join("plugins").join("installed_plugins.json")
}

/// `{config}/plugins/cache/<marketplace>/<plugin>` — the family directory the
/// versioned install path lives under (`rust/plugins.rs:2043`).
fn plugin_cache_family(config: &Path, marketplace: &str, plugin: &str) -> PathBuf {
    config
        .join("plugins")
        .join("cache")
        .join(marketplace)
        .join(plugin)
}

fn settings_path(config: &Path) -> PathBuf {
    config.join("config.json")
}

fn settings_enable_demo(config: &Path) -> Option<String> {
    let text = fs::read_to_string(settings_path(config)).ok()?;
    text.contains("demo@tools").then_some(text)
}

/// The three success artifacts of `plugin install`, all absent or untouched.
fn assert_no_install_artifacts(config: &Path, when: &str) {
    let installed = installed_plugins_path(config);
    assert!(
        !installed.exists(),
        "{when}: installed_plugins.json already exists at {}",
        installed.display()
    );
    let family = plugin_cache_family(config, "tools", "demo");
    assert!(
        !family.exists(),
        "{when}: the versioned cache family already exists at {}",
        family.display()
    );
    assert!(
        settings_enable_demo(config).is_none(),
        "{when}: config.json already enables demo@tools: {:?}",
        fs::read_to_string(settings_path(config))
    );
}

/// A `.cmd` fake git that blocks until the release marker exists, then fails.
///
/// The markers are passed as paths in the environment so the script stays
/// location-independent. `ping -n 2 127.0.0.1` is the sleep: this host has no
/// `sleep.exe` on `PATH`, and the wait must not depend on a shell that does.
fn write_fake_git(dir: &Path) -> PathBuf {
    let path = dir.join("fake-git.cmd");
    fs::write(
        &path,
        "@echo off\r\n\
         echo started> \"%PRELUDE_FIXTURE_GIT_READY%\"\r\n\
         :wait\r\n\
         ping -n 2 127.0.0.1 >nul\r\n\
         if not exist \"%PRELUDE_FIXTURE_GIT_RELEASE%\" goto wait\r\n\
         echo fake git: clone refused by the prelude timing fixture 1>&2\r\n\
         exit /b 1\r\n",
    )
    .expect("fake git script");
    path
}

/// Write a `tools` marketplace whose single plugin fetches over git.
///
/// The URL never reaches a transport — the injected git refuses the clone — so
/// it only has to pass `validateGitUrl`'s scheme check
/// (`rust/plugins.rs:4430-4447`). `.invalid` is reserved for exactly this.
fn write_marketplace(dir: &Path) -> PathBuf {
    let marketplace = dir.join("marketplace");
    fs::create_dir_all(marketplace.join(".claude-plugin")).expect("marketplace dir");
    let document = serde_json::json!({
        "name": "tools",
        "owner": {"name": "plugin prelude timing fixture"},
        "metadata": {"description": "plugin prelude timing fixture"},
        "plugins": [{
            "name": "demo",
            "source": {"source": "url", "url": "https://plugin-prelude.invalid/demo.git"},
            "strict": true,
        }],
    });
    fs::write(
        marketplace.join(".claude-plugin/marketplace.json"),
        serde_json::to_string_pretty(&document).expect("serialize marketplace"),
    )
    .expect("marketplace document");
    marketplace
}

fn add_marketplace(config: &Path, work: &Path, marketplace: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(work)
        .env("CODENESS_CONFIG_DIR", config)
        .env("CLAUDE_CONFIG_DIR", config.join("legacy-absent"))
        .args([
            "plugin",
            "marketplace",
            "add",
            marketplace.to_str().expect("utf-8 path"),
        ])
        .output()
        .expect("the codeness binary runs");
    assert!(
        output.status.success(),
        "marketplace add failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A blocked install whose child is reaped (and whose fake git is released) on
/// every exit path, including a panicking assertion.
struct BlockedInstall {
    child: Option<Child>,
    release: PathBuf,
}

impl BlockedInstall {
    fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("the child is live")
    }
}

impl Drop for BlockedInstall {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        // Release first: killing the CLI would otherwise orphan a fake git
        // that is still polling for the marker.
        let _ = fs::write(&self.release, b"release");
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => break,
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn the_install_prelude_is_printed_before_the_fetch_and_before_any_artifact() {
    let dir = root("prelude_before_fetch");
    let config = dir.join("config");
    let work = dir.join("work");
    let home = dir.join("home");
    for path in [&config, &work, &home] {
        fs::create_dir_all(path).expect("fixture dir");
    }
    let ready = dir.join("git-ready.txt");
    let release = dir.join("git-release.txt");
    let fake_git = write_fake_git(&dir);

    let marketplace = write_marketplace(&dir);
    add_marketplace(&config, &work, &marketplace);
    // `marketplace add` must not have produced an install artifact; if it did,
    // the assertions below would be measuring the wrong thing.
    assert_no_install_artifacts(&config, "after marketplace add");

    let mut child = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(&work)
        .env("CODENESS_CONFIG_DIR", &config)
        .env("CLAUDE_CONFIG_DIR", config.join("legacy-absent"))
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        // The injected git is the whole point: the fetch can never succeed, so
        // the only way to observe the install is to observe it in flight.
        .env("CODENESS_PLUGIN_GIT_EXE", &fake_git)
        // Room to assert while the clone is blocked. The port waits 120 s by
        // default (`rust/plugins.rs:4834-4840`); being explicit keeps a future
        // default change from turning the block into a timeout.
        .env("CLAUDE_CODE_PLUGIN_GIT_TIMEOUT_MS", "60000")
        .env("PRELUDE_FIXTURE_GIT_READY", &ready)
        .env("PRELUDE_FIXTURE_GIT_RELEASE", &release)
        // Inherited session env changes output shape; none of these may decide
        // the result.
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_PLUGIN_CACHE_DIR")
        .env_remove("CLAUDE_CODE_USE_COWORK_PLUGINS")
        .env_remove("CLAUDE_CODE_PLUGIN_USE_ZIP_CACHE")
        .args(["plugin", "install", "demo@tools"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the codeness binary runs");

    let mut stdout = child.stdout.take().expect("stdout pipe");
    let stderr = child.stderr.take().expect("stderr pipe");
    let mut install = BlockedInstall {
        child: Some(child),
        release: release.clone(),
    };

    let (tx, rx) = mpsc::channel::<String>();
    let stdout_reader = std::thread::spawn(move || {
        let mut lines = Vec::new();
        for line in BufReader::new(&mut stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line.clone()).is_err() {
                break;
            }
            lines.push(line);
        }
        lines
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut reader = stderr;
        let mut text = String::new();
        let _ = reader.read_to_string(&mut text);
        text
    });

    // 1. The prelude must arrive while the child is still alive and before the
    //    fetch has even been reached.
    let prelude_deadline = Instant::now() + Duration::from_secs(10);
    let mut early_stdout: Vec<String> = Vec::new();
    loop {
        let remaining = prelude_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!(
                "the prelude was not printed within 10s; stdout so far: {early_stdout:?}; \
                 child status: {:?}",
                install.child().try_wait()
            );
        }
        match rx.recv_timeout(remaining) {
            Ok(line) => {
                let is_prelude = line == PRELUDE;
                early_stdout.push(line);
                if is_prelude {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("the prelude was not printed within 10s; stdout so far: {early_stdout:?}")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("stdout closed before the prelude; stdout so far: {early_stdout:?}")
            }
        }
    }
    assert_eq!(
        early_stdout.last().map(String::as_str),
        Some(PRELUDE),
        "the prelude is the line the reader stopped on"
    );

    // 2. Wait until the injected git is actually running. Only now is the
    //    install provably past the prelude and inside the fetch.
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        if Instant::now() >= ready_deadline {
            panic!(
                "the fake git never started within 10s; stdout so far: {early_stdout:?}; \
                 child status: {:?}",
                install.child().try_wait()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // 3. The install is blocked in the clone: it is alive, it has printed the
    //    prelude, and it has written none of the success artifacts.
    assert!(
        matches!(install.child().try_wait(), Ok(None)),
        "the install exited instead of blocking in the clone"
    );
    assert!(
        !early_stdout
            .iter()
            .any(|line| line.contains("Successfully installed")),
        "an install result line arrived before the fetch finished: {early_stdout:?}"
    );
    assert_no_install_artifacts(&config, "while the fake git held the clone");

    // 4. Release the clone. It fails, and the install must report that failure
    //    rather than having already committed anything.
    fs::write(&release, b"release").expect("release marker");
    let exit_deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match install.child().try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < exit_deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => panic!("the install did not exit within 30s of the release"),
            Err(error) => panic!("waiting for the install failed: {error}"),
        }
    };

    let all_stdout = stdout_reader.join().expect("stdout reader thread");
    let stderr_text = stderr_reader.join().expect("stderr reader thread");
    assert_eq!(
        status.code(),
        Some(1),
        "a refused clone exits 1; stdout={all_stdout:?} stderr={stderr_text}"
    );
    assert_eq!(
        all_stdout,
        vec![PRELUDE.to_owned()],
        "stdout must carry the prelude and nothing else, because the install never succeeded: \
         stderr={stderr_text}"
    );
    assert!(
        stderr_text.contains("Failed to clone repository"),
        "expected the clone failure, got: {stderr_text}"
    );
    assert!(
        stderr_text.contains(FAKE_GIT_FAILURE),
        "the failure should carry the injected git's own stderr, got: {stderr_text}"
    );
    assert!(
        !stderr_text.contains(PRELUDE),
        "the prelude belongs on stdout, got: {stderr_text}"
    );

    // 5. A failed install leaves no artifact and no staging tree.
    assert_no_install_artifacts(&config, "after the failed install");
    let cache = config.join("plugins").join("cache");
    let staged: Vec<PathBuf> = fs::read_dir(&cache)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(".stage-"))
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        staged.is_empty(),
        "a failed install left its staging tree behind: {staged:?}"
    );
}
