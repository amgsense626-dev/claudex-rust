//! Black-box fixture for the plan-file store's text-mode surface.
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so an integration target
//! cannot call `rust/plan_file.rs` directly. This file therefore drives the
//! real `codeness` binary against a pinned config/home and a real native session
//! file — the same three seams legacy uses: argv, `config/plans/<slug>.md`, and
//! the Rust session's `metadata.plan_slug`.
//!
//! No test may open a real editor. The one `/plan open` arm that reaches an
//! editor sets both record mechanisms:
//!
//! * `CODENESS_PLAN_OPEN_RECORD` is the seam in `rust/plan_file.rs` (used once
//!   the orchestrator wires that module into `main.rs`);
//! * `$VISUAL` points at a `.cmd` recorder, which is the existing
//!   `commands::open_file_in_external_editor` path and records the argv it was
//!   handed. It is a script, not an editor.
//!
//! The test accepts either record and asserts the plan path in it, so it stays
//! valid across the wiring change while still proving nothing opens a GUI.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::json;

struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().expect("temp fixture root"),
        }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    fn config(&self) -> PathBuf {
        self.root().join("config")
    }

    fn legacy_home(&self) -> PathBuf {
        self.root().join("legacy-home")
    }

    fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    fn work(&self) -> PathBuf {
        let work = self.root().join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        work
    }

    fn plans(&self) -> PathBuf {
        self.config().join("plans")
    }

    fn sessions(&self) -> PathBuf {
        self.config().join("data").join("sessions")
    }

    fn plan_file(&self, slug: &str) -> PathBuf {
        self.plans().join(format!("{slug}.md"))
    }

    fn write_plan(&self, slug: &str, content: &str) -> PathBuf {
        std::fs::create_dir_all(self.plans()).expect("plans dir");
        let path = self.plan_file(slug);
        std::fs::write(&path, content).expect("plan file");
        path
    }

    /// The exact `data/sessions/<id>.json` shape `SessionStore::load` reads.
    /// `metadata.plan_slug` is the value `copyPlanForResume` reuses.
    fn write_session(&self, id: &str, plan_slug: Option<&str>) {
        std::fs::create_dir_all(self.sessions()).expect("sessions dir");
        let mut metadata = json!({"cwd": self.work().to_string_lossy()});
        if let Some(slug) = plan_slug {
            metadata["plan_slug"] = json!(slug);
        }
        let session = json!({
            "version": 2,
            "id": id,
            "name": "plan-file fixture",
            "created_at": 1,
            "updated_at": 2,
            "messages": [],
            "rich_history": [],
            "parent_id": null,
            "forked_from": null,
            "metadata": metadata,
            "checkpoints": []
        });
        std::fs::write(
            self.sessions().join(format!("{id}.json")),
            session.to_string(),
        )
        .expect("native session file");
    }

    fn recorded_editor(&self) -> PathBuf {
        self.work().join("editor-argv.txt")
    }

    fn recorder_script(&self) -> PathBuf {
        let path = self.work().join("plan-editor-recorder.cmd");
        let mut file = std::fs::File::create(&path).expect("recorder script");
        writeln!(file, "@echo %* > \"%~dp0editor-argv.txt\"\r\n@exit /b 0")
            .expect("write recorder script");
        path
    }

    fn open_record(&self) -> PathBuf {
        self.work().join("plan-open-record.txt")
    }

    fn cli(&self, args: &[&str], prompt: &str, open_seam: bool) -> Output {
        self.cli_env(args, prompt, open_seam, None)
    }

    /// [`Fixture::cli`] with `$VISUAL` pinned. `$VISUAL` is the first source
    /// `getExternalEditor` (`editor.ts:164-183`) consults, so it is the only
    /// input the Display arm's hint needs; nothing is spawned either way.
    fn cli_env(
        &self,
        args: &[&str],
        prompt: &str,
        open_seam: bool,
        visual: Option<&str>,
    ) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
        command
            .current_dir(self.work())
            .env("CODENESS_CONFIG_DIR", self.config())
            .env("CLAUDE_CONFIG_DIR", self.legacy_home())
            .env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env("CODENESS_API_KEY", "plan-file-fixture-key")
            // No test may reach a provider. Every prompt is a slash action that
            // returns before the turn loop; the URLs are still pinned so a
            // regression fails fast instead of talking to a real backend.
            .env("CODENESS_BASE_URL", "http://127.0.0.1:9")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("OPENAI_BASE_URL", "http://127.0.0.1:9")
            .env("GEMINI_BASE_URL", "http://127.0.0.1:9")
            .env("CODENESS_MAX_RETRIES", "0")
            .env_remove("VISUAL")
            .env_remove("EDITOR")
            .env_remove("CODENESS_PLAN_OPEN_RECORD")
            .args(["--tools", "", "--model", "fixture"])
            .args(args)
            .args(["-p", prompt]);
        if let Some(visual) = visual {
            command.env("VISUAL", visual);
        }
        if open_seam {
            // Both records: the module seam when wired, the recorder script
            // through the existing editor launcher when not. Neither is a real
            // editor.
            command
                .env("CODENESS_PLAN_OPEN_RECORD", self.open_record())
                .env("VISUAL", self.recorder_script());
        }
        command.output().expect("the codeness binary runs")
    }
}

fn diagnostic(output: &Output) -> String {
    format!(
        "status={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The path line `<PlanDisplay>` prints after its `Current Plan` heading.
fn displayed_plan_path(output: &Output) -> PathBuf {
    let text = stdout(output);
    let mut lines = text.lines();
    assert!(
        lines.any(|line| line == "Current Plan"),
        "the display arm must print `Current Plan`: {}",
        diagnostic(output)
    );
    let path = lines.next().unwrap_or_else(|| {
        panic!(
            "the display arm must print the plan path after `Current Plan`: {}",
            diagnostic(output)
        )
    });
    PathBuf::from(path)
}

fn plan_files(fixture: &Fixture) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(fixture.plans()) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect();
    files.sort();
    files
}

// ---------------------------------------------------------------------------
// Missing plan file
// ---------------------------------------------------------------------------

/// `plan.tsx:95-100`: already in plan mode, no plan content -> the exact
/// "No plan written yet." message, before the `open` arm can reach an editor.
#[test]
fn plan_open_without_a_plan_file_reports_no_plan_written_yet() {
    let fixture = Fixture::new();
    let output = fixture.cli(&["--permission-mode", "plan"], "/plan open", true);
    assert!(output.status.success(), "{}", diagnostic(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Already in plan mode. No plan written yet."),
        "missing plan must use legacy's exact message: {}",
        diagnostic(&output)
    );
    assert!(
        !text.contains("unavailable"),
        "`/plan open` must no longer be the unavailable stub: {}",
        diagnostic(&output)
    );
    assert!(
        !text.contains("Opened plan in editor"),
        "a missing plan must not open an editor: {}",
        diagnostic(&output)
    );
    assert!(
        plan_files(&fixture).is_empty(),
        "a read-only `/plan open` must not invent a plan file: {:?}",
        plan_files(&fixture)
    );
    assert!(
        !fixture.open_record().exists(),
        "the editor seam must not be reached for a missing plan"
    );
    assert!(
        !fixture.recorded_editor().exists(),
        "the recorder editor must not be launched for a missing plan"
    );
}

/// `plan.tsx:97` tests `!planContent`: an empty file is the NoPlan arm, not a
/// blank editor handoff.
#[test]
fn plan_open_with_an_empty_plan_file_reports_no_plan_written_yet() {
    let fixture = Fixture::new();
    fixture.write_plan("empty-plan", "");
    fixture.write_session("empty-fixture", Some("empty-plan"));
    let output = fixture.cli(
        &["--permission-mode", "plan", "--resume", "empty-fixture"],
        "/plan open",
        true,
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Already in plan mode. No plan written yet."),
        "an empty file must use the NoPlan message: {}",
        diagnostic(&output)
    );
    assert!(
        !text.contains("Opened plan in editor"),
        "an empty plan must not reach the editor: {}",
        diagnostic(&output)
    );
    assert!(
        !fixture.open_record().exists() && !fixture.recorded_editor().exists(),
        "neither editor record may be written for an empty plan"
    );
}

/// The control for the test above: the same invocation outside plan mode still
/// enters plan mode and says so; it does not lie about an existing plan.
#[test]
fn plan_without_an_argument_enters_plan_mode_on_a_fresh_session() {
    let fixture = Fixture::new();
    let output = fixture.cli(&[], "/plan", true);
    assert!(output.status.success(), "{}", diagnostic(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Enabled plan mode"),
        "a fresh `/plan` must report plan mode with legacy's bytes: {}",
        diagnostic(&output)
    );
    assert!(
        !text.contains("Submit the planning request"),
        "legacy has no second enable line (`plan.tsx:85,89`): {}",
        diagnostic(&output)
    );
    assert!(
        !text.contains("Current Plan"),
        "a fresh session has no plan to display: {}",
        diagnostic(&output)
    );
}

// ---------------------------------------------------------------------------
// Resume: reuse the slug the session recorded
// ---------------------------------------------------------------------------

/// `copyPlanForResume()` (`plans.ts:164-231`): a resumed session reuses the
/// plan file named by its recorded slug. The fixture seeds both halves and
/// asserts the displayed path is byte-for-byte the seeded file.
#[test]
fn resume_reuses_the_recorded_plan_slug_and_content() {
    let fixture = Fixture::new();
    let seeded = fixture.write_plan("resume-plan", "# Resumed\n\nkeep this\n");
    fixture.write_session("resume-fixture", Some("resume-plan"));

    let output = fixture.cli(
        &["--permission-mode", "plan", "--resume", "resume-fixture"],
        "/plan",
        true,
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let displayed = displayed_plan_path(&output);
    assert_eq!(
        displayed,
        seeded,
        "the resumed session must name the same plan file: {}",
        diagnostic(&output)
    );
    let text = stdout(&output);
    assert!(
        text.contains("# Resumed") && text.contains("keep this"),
        "the current plan content must be shown: {}",
        diagnostic(&output)
    );
}

/// Behaviour-preservation pin for the unified resolver: `metadata.plan_slug`
/// is authoritative for a resumed session, so `/plan` names exactly that file
/// and creates no second one. Reaching this through `--resume` exercises the
/// startup resolver (`main.rs:1999-2031`) that `Action::Resume` now shares
/// (`plan_file::resolve_plan_for_session`, metadata -> transcript -> fresh).
#[test]
fn resume_names_exactly_the_metadata_plan_and_writes_no_other_file() {
    let fixture = Fixture::new();
    let seeded = fixture.write_plan("metadata-plan", "# Metadata plan\n\nkeep\n");
    fixture.write_session("metadata-precedence", Some("metadata-plan"));

    let output = fixture.cli(
        &[
            "--permission-mode",
            "plan",
            "--resume",
            "metadata-precedence",
        ],
        "/plan",
        true,
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    assert_eq!(
        displayed_plan_path(&output),
        seeded,
        "the metadata slug must name the plan file: {}",
        diagnostic(&output)
    );
    let text = stdout(&output);
    assert!(
        text.contains("# Metadata plan") && text.contains("keep"),
        "the metadata plan content must be shown: {}",
        diagnostic(&output)
    );
    assert_eq!(
        plan_files(&fixture),
        vec![seeded],
        "resume must not create a second plan file"
    );
}

/// A resumed session with no recorded slug and no plan file still has a
/// concrete plan path (fresh word slug), not the empty path the old wiring
/// rendered.
#[test]
fn resume_without_a_plan_slug_still_names_a_plan_file() {
    let fixture = Fixture::new();
    fixture.write_session("resume-no-slug", None);
    let output = fixture.cli(&["--resume", "resume-no-slug"], "/plan", true);
    assert!(output.status.success(), "{}", diagnostic(&output));
    // The session is in plan mode only after `/plan`; with no plan file the
    // handler reports the enable arm. That is legacy's `currentMode !== 'plan'`
    // arm, and it must not print a bare slug or an empty path.
    let text = stdout(&output);
    assert!(
        text.contains("Enabled plan mode"),
        "the enable arm must use legacy's bytes (`plan.tsx:89`): {}",
        diagnostic(&output)
    );
    assert!(
        !text.contains("create your plan at  "),
        "no empty plan path may reach the reminder: {}",
        diagnostic(&output)
    );
}

// ---------------------------------------------------------------------------
// Fork: a new slug and a copied file
// ---------------------------------------------------------------------------

/// `copyPlanForFork()` (`plans.ts:239-264`): the fork gets its own plan file
/// with the source content, and the source is untouched.
#[test]
fn fork_copies_the_plan_to_a_new_slug_and_leaves_the_source_alone() {
    let fixture = Fixture::new();
    let source = fixture.write_plan("source-plan", "# Source plan\n\nstep\n");
    fixture.write_session("fork-source", Some("source-plan"));

    let output = fixture.cli(
        &[
            "--permission-mode",
            "plan",
            "--resume",
            "fork-source",
            "--fork-session",
        ],
        "/plan",
        true,
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let displayed = displayed_plan_path(&output);
    assert_ne!(
        displayed,
        source,
        "the fork must not reuse the source's plan file: {}",
        diagnostic(&output)
    );
    assert!(
        displayed.starts_with(fixture.plans()),
        "the fork's plan file must stay in the plans directory: {}",
        diagnostic(&output)
    );
    assert_eq!(
        std::fs::read_to_string(&displayed).unwrap(),
        "# Source plan\n\nstep\n",
        "the fork must carry the source plan content"
    );
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        "# Source plan\n\nstep\n",
        "the source plan must be untouched"
    );
    let files = plan_files(&fixture);
    assert_eq!(
        files.len(),
        2,
        "exactly one source and one fork file: {files:?}"
    );
}

// ---------------------------------------------------------------------------
// Open: the editor handoff, recorded but never launched for real
// ---------------------------------------------------------------------------

/// Legacy's `getPlan()` answers `null` for ANY read failure, not just ENOENT
/// (`plans.ts:135-144`), and `plan.tsx:97` tests `!planContent`. A directory
/// sitting at the plan path is therefore the same "No plan written yet."
/// message — and must never reach the editor.
#[test]
fn plan_open_with_a_directory_at_the_plan_path_reports_no_plan_written_yet() {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.plans()).expect("plans dir");
    let blocked = fixture.plan_file("dir-plan");
    std::fs::create_dir(&blocked).expect("directory at the plan path");
    fixture.write_session("dir-fixture", Some("dir-plan"));

    let output = fixture.cli(
        &["--permission-mode", "plan", "--resume", "dir-fixture"],
        "/plan open",
        true,
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Already in plan mode. No plan written yet."),
        "an unreadable plan path must use legacy's NoPlan message: {}",
        diagnostic(&output)
    );
    assert!(
        !text.contains("Opened plan in editor"),
        "a directory must not be handed to the editor: {}",
        diagnostic(&output)
    );
    assert!(
        !fixture.open_record().exists() && !fixture.recorded_editor().exists(),
        "neither editor record may be written for an unreadable plan"
    );
    assert!(
        blocked.is_dir(),
        "the read-only `/plan open` must not replace the directory"
    );
}

/// `plan.tsx:83-90,103` trims the argument before either branch, so whitespace
/// around `open` must still reach the editor handoff.
#[test]
fn plan_open_trims_surrounding_whitespace_before_the_open_arm() {
    let fixture = Fixture::new();
    let seeded = fixture.write_plan("trim-plan", "# Trim me\n");
    fixture.write_session("trim-fixture", Some("trim-plan"));

    let output = fixture.cli(
        &["--permission-mode", "plan", "--resume", "trim-fixture"],
        "/plan open   ",
        true,
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Opened plan in editor:"),
        "`/plan open` with trailing spaces must reach the handoff: {}",
        diagnostic(&output)
    );
    assert!(
        text.contains(&seeded.to_string_lossy().to_string()),
        "the success line must name the plan path: {}",
        diagnostic(&output)
    );
    let seam = std::fs::read_to_string(fixture.open_record()).ok();
    let recorder = std::fs::read_to_string(fixture.recorded_editor()).ok();
    let recorded = seam
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| recorder.as_deref().map(str::trim))
        .unwrap_or_else(|| {
            panic!(
                "neither the plan_file seam nor the editor recorder saw the launch: {}",
                diagnostic(&output)
            )
        });
    assert!(
        recorded.contains(&seeded.to_string_lossy().to_string()),
        "the recorded target must be the seeded plan path {seeded:?}; got {recorded:?}"
    );
}

/// `/plan open` with an existing plan must hand the EXACT path to the editor.
/// The assertion reads whichever record the binary filled, so it stays valid
/// while `main.rs` moves from `commands::open_file_in_external_editor` to the
/// `plan_file` seam.
#[test]
fn plan_open_records_the_exact_plan_path_without_opening_a_real_editor() {
    let fixture = Fixture::new();
    let seeded = fixture.write_plan("open-plan", "# Open me\n");
    fixture.write_session("open-fixture", Some("open-plan"));

    let output = fixture.cli(
        &["--permission-mode", "plan", "--resume", "open-fixture"],
        "/plan open",
        true,
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Opened plan in editor:"),
        "an existing plan must reach the handoff: {}",
        diagnostic(&output)
    );
    assert!(
        text.contains(&seeded.to_string_lossy().to_string()),
        "the success line must name the plan path: {}",
        diagnostic(&output)
    );

    let seam = std::fs::read_to_string(fixture.open_record()).ok();
    let recorder = std::fs::read_to_string(fixture.recorded_editor()).ok();
    let recorded = seam
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| recorder.as_deref().map(str::trim))
        .unwrap_or_else(|| {
            panic!(
                "neither the plan_file seam nor the editor recorder saw the launch: {}",
                diagnostic(&output)
            )
        });
    assert!(
        recorded.contains(&seeded.to_string_lossy().to_string()),
        "the recorded target must be the seeded plan path {seeded:?}; got {recorded:?}"
    );
}

// ---------------------------------------------------------------------------
// Display: legacy's editor hint
// ---------------------------------------------------------------------------

/// `plan.tsx:113-115`: already in plan mode, `<PlanDisplay>` renders
/// `"/plan open" to edit this plan in <editorName>` — one line, preceded by the
/// blank row its `<Box marginTop={1}>` produces — and only when
/// `getExternalEditor()` answers. `$VISUAL` is that resolver's first source and
/// `toIDEDisplayName` maps `code` to `VS Code` (`editor.ts:164-183`,
/// `ide.ts:1199-1240`).
#[test]
fn plan_display_appends_the_editor_hint_when_an_editor_is_configured() {
    let fixture = Fixture::new();
    let seeded = fixture.write_plan("hint-plan", "# Hint plan\n\nstep\n");
    fixture.write_session("hint-fixture", Some("hint-plan"));

    let output = fixture.cli_env(
        &["--permission-mode", "plan", "--resume", "hint-fixture"],
        "/plan",
        false,
        Some("code --wait"),
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    assert_eq!(
        displayed_plan_path(&output),
        seeded,
        "the hint must not disturb the plan path line: {}",
        diagnostic(&output)
    );

    let text = stdout(&output);
    let hint = "\"/plan open\" to edit this plan in VS Code";
    let lines: Vec<&str> = text.lines().collect();
    let index = lines
        .iter()
        .position(|line| *line == hint)
        .unwrap_or_else(|| {
            panic!(
                "the display arm must append legacy's hint {hint:?} (`plan.tsx:113-115`): {}",
                diagnostic(&output)
            )
        });
    assert_eq!(
        lines.iter().filter(|line| **line == hint).count(),
        1,
        "exactly one hint line: {lines:?}"
    );
    assert!(
        index > 0 && lines[index - 1].is_empty(),
        "`<Box marginTop={{1}}>` puts one blank row before the hint: {lines:?}"
    );
    let step = lines
        .iter()
        .position(|line| *line == "step")
        .unwrap_or_else(|| panic!("the plan content must be shown: {lines:?}"));
    assert!(step < index, "the hint follows the plan content: {lines:?}");
    assert!(
        !fixture.open_record().exists() && !fixture.recorded_editor().exists(),
        "displaying a plan must never launch an editor"
    );
}

/// The control: with neither `$VISUAL` nor `$EDITOR` set, the hint follows
/// `getExternalEditor`'s own answer rather than being invented. On win32 that
/// answer is `start /wait notepad`, which `toIDEDisplayName` spells `Notepad`
/// (`editor.ts:172-176`, `ide.ts:1207-1208`), so this platform has no
/// editor-less display state to assert on.
#[cfg(windows)]
#[test]
fn plan_display_without_a_configured_editor_names_legacys_windows_default() {
    let fixture = Fixture::new();
    fixture.write_plan("default-editor-plan", "# Default editor\n");
    fixture.write_session("default-editor-fixture", Some("default-editor-plan"));

    let output = fixture.cli_env(
        &[
            "--permission-mode",
            "plan",
            "--resume",
            "default-editor-fixture",
        ],
        "/plan",
        false,
        None,
    );
    assert!(output.status.success(), "{}", diagnostic(&output));
    let text = stdout(&output);
    assert!(
        text.lines()
            .any(|line| line == "\"/plan open\" to edit this plan in Notepad"),
        "win32 always resolves an editor, so the hint must name the platform default: {}",
        diagnostic(&output)
    );
    assert!(
        !fixture.open_record().exists() && !fixture.recorded_editor().exists(),
        "the display arm must not launch the default editor either"
    );
}
