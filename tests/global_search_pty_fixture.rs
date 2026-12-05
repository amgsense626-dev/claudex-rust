//! Global search through the shipped Windows TUI. `map_key` accepts both `f`
//! and `F` with Ctrl+Shift. The ConPTY byte encodings tested below do not open
//! search on this host: `0x06` alone does not encode Shift, and the tested
//! extended VT sequences are not equivalent to a native modified key event.
//! The other tests bind Ctrl+B to `app:globalSearch` in an isolated config.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/pty_lifecycle.rs"]
mod lifecycle;
#[path = "../rust/pty.rs"]
mod pty;
#[path = "support/terminal_view.rs"]
mod terminal_view;

use pty::{PtySession, PtySize};
use terminal_view::screen_view;

const PROMPT_FOOTER: &str = "? for shortcuts";
const DIALOG_TITLE: &str = "Global Search";
const PLACEHOLDER: &str = "Type to search…";
const HINTS: &str =
    "↑/↓ navigate · Enter open in editor · Tab mention · shift+tab insert path · Esc cancel";
const OPEN_CHORD: &[u8] = b"\x02";
const NEEDLE_FILE: &str = "needle.txt";
const NEEDLE_LINE: &str = "gspty needle line qv42";
const DRAFT: &str = "unsent draft 71";
const HISTORY: &str = "prior prompt for global search";
const DEAD_URL: &str = "http://127.0.0.1:9";

fn row(screen: &str, text: &str) -> bool {
    screen.lines().any(|line| line.trim() == text)
}

fn composer(screen: &str, draft: &str) -> bool {
    let rule = |s: &str| !s.is_empty() && s.chars().all(|ch| ch == '─');
    screen.lines().collect::<Vec<_>>().windows(3).any(|rows| {
        rule(rows[0])
            && rule(rows[2])
            && rows[1]
                .trim_start()
                .strip_prefix('❯')
                .is_some_and(|body| body.trim() == draft)
    })
}

fn prompt(screen: &str, draft: &str) -> bool {
    composer(screen, draft)
        && (!draft.is_empty() || screen.contains(PROMPT_FOOTER))
        && !row(screen, DIALOG_TITLE)
}

fn dialog(screen: &str) -> bool {
    row(screen, DIALOG_TITLE) && row(screen, HINTS) && !screen.contains(PROMPT_FOOTER)
}

fn reader(screen: &str) -> bool {
    row(screen, &format!("❯ {HISTORY}"))
        && screen.contains("Showing detailed transcript")
        && !row(screen, DIALOG_TITLE)
        && !screen.contains(PROMPT_FOOTER)
}

fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_owned();
    }
    if !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else {
            out.push_str(&"\\".repeat(if ch == '"' { slashes * 2 + 1 } else { slashes }));
            out.push(ch);
            slashes = 0;
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

struct Gs {
    session: PtySession,
    relayed: Vec<u8>,
    cwd: PathBuf,
    history: PathBuf,
    history_bytes: Vec<u8>,
    _scratch: tempfile::TempDir,
}

impl Gs {
    fn start(tag: &str) -> Self {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = manifest.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let scratch = tempfile::Builder::new()
            .prefix(&format!("gs-pty-{tag}-"))
            .tempdir_in(target)
            .unwrap();
        let cwd = scratch.path().join("workspace");
        let config = scratch.path().join("config");
        let home = scratch.path().join("home");
        for dir in [&cwd, &config, &home] {
            std::fs::create_dir(dir).unwrap();
        }
        let mut projects = serde_json::Map::new();
        for path in [manifest, &cwd] {
            projects.insert(
                path.to_string_lossy().replace('\\', "/"),
                serde_json::json!({"hasTrustDialogAccepted":true}),
            );
        }
        std::fs::write(
            config.join("config.json"),
            serde_json::json!({"projects":projects}).to_string(),
        )
        .unwrap();
        std::fs::write(
            config.join("keybindings.json"),
            serde_json::json!({
                "bindings":[{"context":"Global","bindings":{"ctrl+b":"app:globalSearch"}}]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            cwd.join(NEEDLE_FILE),
            format!("first line\n{NEEDLE_LINE}\nthird line\n"),
        )
        .unwrap();
        let canonical = cwd.canonicalize().unwrap();
        let native = canonical.to_str().unwrap();
        let project = native.strip_prefix(r"\\?\").unwrap_or(native);
        let history = config.join("history.jsonl");
        let history_bytes = format!(
            "{}\n",
            serde_json::json!({"project":project,"display":HISTORY,"timestamp":1})
        )
        .into_bytes();
        std::fs::write(&history, &history_bytes).unwrap();

        let mut env: Vec<_> = [
            "SystemRoot",
            "WINDIR",
            "COMSPEC",
            "PATH",
            "PATHEXT",
            "SystemDrive",
        ]
        .into_iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| (name.to_owned(), value))
        })
        .collect();
        for name in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TMP",
            "TEMP",
        ] {
            env.push((name.into(), home.to_string_lossy().into_owned()));
        }
        env.push((
            "CODENESS_CONFIG_DIR".into(),
            config.to_string_lossy().into_owned(),
        ));
        env.push((
            "CLAUDE_CONFIG_DIR".into(),
            config.join("legacy").to_string_lossy().into_owned(),
        ));
        for (name, value) in [
            ("CODENESS_API_KEY", "sk-ant-fake-gs-pty"),
            ("CODENESS_MAX_RETRIES", "0"),
            ("CODENESS_BASE_URL", DEAD_URL),
            ("ANTHROPIC_BASE_URL", DEAD_URL),
            ("CODENESS_KEYBINDING_CUSTOMIZATION", "1"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "0"),
        ] {
            env.push((name.into(), value.into()));
        }
        let env = pty::build_env_block(&env).expect("isolated Windows environment");
        let binary = std::env::var_os("CODENESS_PTY_TEST_BINARY")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_codeness").into());
        let binary = std::fs::canonicalize(binary).unwrap();
        let command = [
            binary.to_str().unwrap(),
            "--model",
            "claude-opus-5",
            "--api-format",
            "anthropic",
            "--base-url",
            DEAD_URL,
        ]
        .map(quote_arg)
        .join(" ");
        let session =
            PtySession::spawn_with_env(&command, &cwd, PtySize::default_size(), Some(&env))
                .unwrap();
        let mut gs = Self {
            session,
            relayed: Vec::new(),
            cwd,
            history,
            history_bytes,
            _scratch: scratch,
        };
        gs.wait("initial composer", |s| prompt(s, ""));
        gs
    }

    fn write(&mut self, bytes: &[u8]) {
        self.session.write_input(bytes).unwrap();
    }

    fn poll(&mut self, timeout: Duration, pred: impl Fn(&str) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut buf = [0; 8192];
        loop {
            if pred(&screen_view(&self.relayed)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            match self.session.output_available() {
                None => return false,
                Some(0) => thread::sleep(Duration::from_millis(15)),
                Some(available) => {
                    let room = buf.len().min(available as usize);
                    let n = self.session.read_output(&mut buf[..room]).unwrap();
                    if n == 0 {
                        return false;
                    }
                    self.relayed.extend_from_slice(&buf[..n]);
                }
            }
        }
    }

    fn wait(&mut self, phase: &str, pred: impl Fn(&str) -> bool) {
        assert!(
            self.poll(Duration::from_secs(20), pred),
            "{phase}:\n{}",
            screen_view(&self.relayed)
        );
    }

    fn open_search(&mut self) {
        self.write(OPEN_CHORD);
        self.wait("global search takes focus", |s| {
            dialog(s) && row(s, PLACEHOLDER)
        });
    }

    fn search_hit(&mut self, query: &str) {
        self.write(query.as_bytes());
        let hit = format!("{NEEDLE_FILE}:2 {NEEDLE_LINE}");
        self.wait("complete query and exact matching file:line/snippet", |s| {
            dialog(s)
                && row(s, query)
                && row(s, "1 matches")
                && !row(s, "No matches")
                && s.lines()
                    .any(|r| r.trim().strip_prefix("❯ ").unwrap_or(r.trim()) == hit)
        });
    }

    fn open_reader(&mut self) {
        self.write(b"\x0f");
        self.wait("reading view with isolated history", reader);
    }

    fn quit(&mut self) {
        self.write(b"\x15");
        self.wait("empty composer before exit", |s| prompt(s, ""));
        self.write(b"\x03");
        thread::sleep(Duration::from_millis(150));
        self.write(b"\x03");
        let (_, code) = self
            .session
            .read_until_exit(Duration::from_secs(30))
            .unwrap();
        assert_eq!(code, 0);
        assert_eq!(
            std::fs::read(&self.history).unwrap(),
            self.history_bytes,
            "a draft was submitted"
        );
    }
}

#[test]
fn ctrl_shift_f_is_not_deliverable_through_a_pseudo_console() {
    let mut gs = Gs::start("hotkey");
    for bytes in [
        &b"\x06"[..],
        b"\x1b[102;6u",
        b"\x1b[70;6u",
        b"\x1b[27;6;102~",
        b"F",
    ] {
        gs.write(bytes);
        assert!(
            !gs.poll(Duration::from_millis(600), |s| row(s, DIALOG_TITLE)),
            "{bytes:?} opened search"
        );
        assert!(
            !gs.relayed
                .windows(DIALOG_TITLE.len())
                .any(|part| part == DIALOG_TITLE.as_bytes()),
            "{bytes:?} transiently painted the dialog"
        );
        assert!(gs.session.try_wait().unwrap().is_none());
    }
    gs.wait("bare F delivered as prompt text", |s| prompt(s, "F"));
    gs.quit();
}

#[test]
fn the_dialog_paints_its_title_placeholder_and_hints() {
    let mut gs = Gs::start("title");
    gs.open_search();
    gs.write(b"\x1b");
    gs.wait("prompt restored", |s| prompt(s, ""));
    gs.quit();
}

#[test]
fn typing_a_query_paints_the_matching_row() {
    let mut gs = Gs::start("query");
    gs.open_search();
    gs.search_hit("needle");
    assert_eq!(
        std::fs::read_to_string(gs.cwd.join(NEEDLE_FILE)).unwrap(),
        format!("first line\n{NEEDLE_LINE}\nthird line\n")
    );
    gs.write(b"\x1b");
    gs.wait("prompt restored", |s| prompt(s, ""));
    gs.quit();
}

#[test]
fn esc_closes_the_dialog_and_the_prompt_returns() {
    let mut gs = Gs::start("esc");
    gs.open_search();
    gs.write(b"\x1b");
    gs.wait("Esc removes dialog and restores prompt frame", |s| {
        prompt(s, "") && !row(s, HINTS)
    });
    gs.quit();
}

#[test]
fn the_dialog_owns_the_keyboard_so_typed_characters_never_reach_the_prompt() {
    let mut gs = Gs::start("keyboard");
    gs.open_search();
    gs.write(b"zzq");
    gs.wait("actual no-match query", |s| {
        dialog(s) && row(s, "zzq") && row(s, "No matches")
    });
    gs.write(b"\x1b");
    gs.wait("no query leaked to draft", |s| {
        prompt(s, "") && !s.contains("zzq")
    });
    gs.write(b"PLK");
    gs.wait("keyboard returned to composer", |s| prompt(s, "PLK"));
    gs.quit();
}

#[test]
fn search_from_reader_owns_q_and_v_then_esc_returns_to_reader_without_editing_draft() {
    let mut gs = Gs::start("reader-cancel");
    gs.write(DRAFT.as_bytes());
    gs.wait("draft before reader", |s| prompt(s, DRAFT));
    gs.open_reader();
    gs.open_search();
    gs.search_hit("qv42");
    gs.write(b"\x1b");
    gs.wait("Esc returns to reader rather than prompt", reader);
    gs.write(b"\x0f");
    gs.wait("untouched draft in composer", |s| prompt(s, DRAFT));
    gs.write(b"!");
    gs.wait("draft remains editable", |s| {
        prompt(s, &format!("{DRAFT}!"))
    });
    gs.quit();
}

#[test]
fn tab_from_reader_mentions_selected_search_result_in_visible_unsent_draft() {
    assert_search_insertion("mention", b"\t", "@needle.txt#L2");
}

#[test]
fn backtab_from_reader_inserts_selected_search_path_in_visible_unsent_draft() {
    assert_search_insertion("path", b"\x1b[Z", "needle.txt:2");
}

fn assert_search_insertion(tag: &str, key: &[u8], insertion: &str) {
    let mut gs = Gs::start(tag);
    gs.write(DRAFT.as_bytes());
    gs.wait("draft before reader", |s| prompt(s, DRAFT));
    gs.open_reader();
    gs.open_search();
    gs.search_hit("needle");
    gs.write(b"\x1b[A");
    gs.wait("selected the exact result", |s| {
        row(s, &format!("❯ {NEEDLE_FILE}:2 {NEEDLE_LINE}"))
    });
    gs.write(key);
    let draft = format!("{DRAFT} {insertion}");
    gs.wait("insertion returns to visible composer", |s| {
        composer(s, &draft) && !row(s, DIALOG_TITLE)
    });
    gs.write(b"end");
    gs.wait("inserted text ends with space and remains editable", |s| {
        composer(s, &format!("{draft} end"))
    });
    gs.quit();
}
