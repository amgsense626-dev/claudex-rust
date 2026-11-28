//! Busy-turn keyboard: the prompt stays live while a turn is in flight.
//!
//! ## The defect this closes
//!
//! `run_tui`'s event loop runs a turn *inline*: the `Submit` arm parks the
//! loop inside the host handler, so `event::read` never runs again until the
//! answer is printed. The queue's busy-enqueue producer
//! (`InteractiveState::submit`'s `self.busy` branch, porting
//! `handlePromptSubmit.ts:314-351`) was therefore runtime-dead: a real user
//! typing "while Claude is thinking" hit a terminal that answered nothing,
//! and no keystroke ever reached the shared [`TurnQueue`]. The drain side was
//! fully wired and test-pinned (`tests/command_queue_e2e.rs`); only this
//! producer was unreachable.
//!
//! ## The legacy contract this restores
//!
//! * `src/utils/handlePromptSubmit.ts:314-351` - while `queryGuard.isActive`,
//!   Enter routes the trimmed buffer to `enqueue({value, mode:'prompt'})`
//!   (default priority `next`, `messageQueueManager.ts:128-135`), clears the
//!   buffer, and starts no nested query.
//! * `src/hooks/useCancelRequest.ts:87-167` - while a task runs, Esc
//!   (`chat:cancel`) and Ctrl+C (`app:interrupt`) abort *only* the task; the
//!   queue and the draft survive (`handleCancel` priority 1, `:95-102`). The
//!   pop-queue branch (`:104-110`) belongs to the idle loop (wired in
//!   `InteractiveState::apply`'s Cancel/Interrupt arms), as does the
//!   double-press exit: neither is reachable from here by design.
//! * The prompt stays visible during the turn (`REPL.tsx` keeps `PromptInput`
//!   mounted while `isLoading`); this port paints the draft as rows under
//!   the live stream band.
//!
//! ## Shape: a pure state machine plus one reader thread
//!
//! [`BusyKeyboard`] is the key-buffer-queue machine: no terminal, no clock,
//! no I/O, driven by [`BusyKeyboard::handle`] exactly like
//! [`InteractiveState::apply`] is on the idle path. [`start`] spawns the one
//! reader thread the architecture allows: crossterm keeps a *single*
//! process-wide input source behind a mutex, so while the pump runs, no other
//! code may read events - the permission dialog path therefore pauses the
//! pump (joining the reader, [`DialogPause`]) around itself and resumes it
//! after. The pump's only screen writes go through
//! [`super::publish_busy_draft`], which takes the band's own lock, so its
//! paints serialize with [`super::report_turn_event`] and can never
//! interleave an erase-and-reprint pair.
//!
//! ## The raw-mode platform split
//!
//! * **Windows**: crossterm's raw mode flips *input* console flags only
//!   (`ENABLE_PROCESSED_INPUT|LINE_INPUT|ECHO_INPUT`); there is no output
//!   side to raw, so the host's plain `\n` stdout writes are unaffected
//!   while the pump holds raw, the driver echo is off (the draft block *is*
//!   the input display), and Ctrl+C arrives as a *key* routed through
//!   [`BusyKeyboard::handle`] instead of the console CTRL_C event (raw
//!   suppresses it). This is the full live busy-typing UX: per key, painted.
//! * **Unix**: the pump does not run at all (`start` is gated on
//!   `cfg!(windows)` in `run_tui`). Neither console mode is safe for a
//!   second reader while the live band paints: `enable_raw_mode` is
//!   `cfmakeraw`, which clears `OPOST` and staircases every plain `\n` the
//!   *host* writes during the turn; and cooked mode's tty echo paints typed
//!   characters at a cursor position below the band that the band's
//!   `visible` row count never learns, so the next `report_turn_event`
//!   erase walks back over the wrong number of rows - the exact scrollback
//!   corruption [`LiveBand`]'s doc forbids. (With `publish_busy_draft`
//!   gated to non-painting on Unix the pump's *own* writes stay harmless,
//!   but the echoed input already breaks the band arithmetic on its own.)
//!   Legacy dodges this because *all* output flows through Ink's one raw
//!   writer; this port's host writes raw stdout inside the handler, so Unix
//!   needs a coordinated writer (or a termios half-raw: ECHO|ICANON off,
//!   OPOST on - which needs a libc/rustix dependency this crate does not
//!   have) before a busy pump can join. Ctrl+C on Unix keeps its existing
//!   SIGINT route, which already cancels the provider token; busy typing
//!   there keeps its pre-existing unreachability.
//!
//! ## Known gaps (reported, not papered over)
//!
//! * **Unix busy typing is still unreachable** (the platform split above).
//!   The P0 producer is fixed on Windows; Unix needs a coordinated writer or
//!   a half-raw termios dependency first. The idle-loop pop-queue wiring and
//!   the queue itself are platform-independent.
//! * The pump starts only for prompt turns. A slash turn's handler owns its
//!   own event-reading UX (pickers, confirmations) and crossterm serves one
//!   reader, so slash turns keep the pre-existing behaviour.
//! * On a terminal too short to arm the live band there is no geometry for
//!   the draft, and the pump does not start.
//! * A provider request that has parked in a blocking call between two
//!   `cancel.check()` boundaries only unwinds once it reaches the next one
//!   (`api.rs`'s transport workers poll the flag between reads; `reqwest`'s
//!   socket is never aborted mid-read - the same bound SIGINT already lives
//!   under).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
#[cfg(windows)]
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

use super::{BandRow, InputEvent, InteractiveState, MultiLineInput, map_key, prompt_editor};
use crate::command_queue::TurnQueue;

/// Rows the busy draft block asks for at most (prompt line + status line).
/// The band trims the request to the rows its answer leaves free, so answer
/// + draft never scroll the last screen row.
pub(crate) const BUSY_DRAFT_MAX_ROWS: usize = 3;

/// The pump's poll cadence while waiting for a keystroke.
const PUMP_POLL: Duration = Duration::from_millis(50);

/// How long [`stop_and_join`] waits for the reader to leave the terminal.
/// Must exceed [`PUMP_POLL`] so a blocked poll always has time to notice the
/// stop flag.
const PUMP_JOIN: Duration = Duration::from_millis(400);

/// What a busy-turn keystroke resolved to, after the buffer/queue work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BusyKeyAction {
    /// Ordinary editing (or a dropped key): the draft block may have changed.
    Redraw,
    /// Enter committed the draft; it is already in the shared queue.
    Queued(String),
    /// Esc/Ctrl+C with a live task: abort it. The draft and the queue stay
    /// untouched (`useCancelRequest.ts:95-102`).
    Interrupt,
}

/// Which layer owns a busy-turn key, before any buffer work.
///
/// Two handlers share one keyboard during a turn - the prompt (this module)
/// and the global screen handlers (`app:toggleTranscript` etc., registered
/// unconditionally in legacy). Keeping the split in one pure function makes
/// the difference between the busy and idle meaning of the *same physical
/// key* explicit - Enter: nested turn vs. enqueue; Esc: clear-buffer vs.
/// cancel - and keeps keys the prompt must never eat from being silently
/// swallowed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BusyRoute {
    /// Not prompt editing: the busy pump must not consume it. The pump has
    /// no way to forward such a key to the parked main loop, so it is
    /// dropped for the duration of the turn - the route exists to make that
    /// loss explicit and testable.
    NonPrompt,
    /// The busy pump owns the key.
    Prompt(InputEvent),
}

/// The busy-turn key table. See [`BusyRoute`].
pub(crate) fn busy_key_route(event: InputEvent) -> BusyRoute {
    match event {
        // Global screen handlers register alongside the prompt in legacy
        // (`useGlobalKeybindings.tsx`, `useCancelRequest.ts:156-220`) - the
        // prompt never claims ctrl+O / ctrl+T / shift+tab / ctrl+L.
        InputEvent::ToggleTranscript
        | InputEvent::ToggleTodos
        | InputEvent::Redraw
        | InputEvent::ToggleTeammatePreview
        | InputEvent::ScrollUp
        | InputEvent::ScrollDown
        | InputEvent::ScrollToTop
        | InputEvent::ScrollToBottom
        | InputEvent::CopySelection
        | InputEvent::CycleMode
        | InputEvent::ModelPicker
        | InputEvent::FastMode
        | InputEvent::ThinkingToggle
        | InputEvent::Picker(_)
        | InputEvent::ToggleShowAll
        | InputEvent::ExitTranscript => BusyRoute::NonPrompt,
        // Ctrl+D during a turn is an exit gesture the pump may not eat; the
        // double-press quit logic lives in the idle loop.
        InputEvent::Eof => BusyRoute::NonPrompt,
        _ => BusyRoute::Prompt(event),
    }
}

/// The busy draft buffer plus the turn's keyboard bookkeeping.
///
/// Pure state machine: [`BusyKeyboard::handle`] takes a mapped [`InputEvent`]
/// and answers from its own [`TurnQueue`] clone; the pump feeds real
/// keystrokes, tests feed recorded ones. No clock, no terminal, no I/O.
#[derive(Debug)]
pub(crate) struct BusyKeyboard {
    input: MultiLineInput,
    status: Option<String>,
    /// Enter commits, in submission order. Replayed into the real history
    /// store at the fold (the pump's in-memory pushes would race the main
    /// loop's writer for `history.jsonl`).
    commits: Vec<String>,
    queue: TurnQueue,
    /// Bumped by every visible change; the pump repaints the draft when it
    /// moves and parks the counter when the rows land on screen.
    version: u64,
    painted_version: u64,
    /// Esc/Ctrl+C fired at least once this turn.
    interrupted: bool,
}

impl BusyKeyboard {
    pub fn new(queue: TurnQueue) -> Self {
        Self {
            input: MultiLineInput::new(),
            status: None,
            commits: Vec::new(),
            queue,
            version: 0,
            painted_version: 0,
            interrupted: false,
        }
    }

    /// The following three accessors are the fold result's fields surfaced on
    /// the live keyboard for the lifecycle tests; production reads them off
    /// [`BusyFold`] from [`fold`], which is why they look unused outside
    /// `cfg(test)`.
    #[allow(dead_code)]
    pub fn input(&self) -> &MultiLineInput {
        &self.input
    }

    #[allow(dead_code)]
    pub fn commits(&self) -> &[String] {
        &self.commits
    }

    #[allow(dead_code)]
    pub fn interrupted(&self) -> bool {
        self.interrupted
    }

    /// Whether the draft block changed since the pump last painted it.
    pub fn draft_dirty(&self) -> bool {
        self.version != self.painted_version
    }

    /// The draft rows to paint under the band's answer text: the prompt line
    /// (always, so the human sees the draft line exists) and the status line
    /// (a commit or a cancel notice).
    pub fn draft_rows(&self, width: u16) -> Vec<BandRow> {
        let mut rows: Vec<BandRow> = Vec::new();
        let draft = self.input.text();
        // The `>` gutter marks the busy draft as *not* the idle prompt line,
        // the way legacy separates the queued-commands surface.
        let body = if draft.is_empty() {
            "> ".to_owned()
        } else {
            format!("> {draft}")
        };
        push_wrapped(&mut rows, &body, width);
        if let Some(status) = &self.status {
            push_wrapped(&mut rows, status, width);
        }
        if rows.len() > BUSY_DRAFT_MAX_ROWS {
            let skip = rows.len() - BUSY_DRAFT_MAX_ROWS;
            rows.drain(..skip);
        }
        rows
    }

    /// Apply one mapped input event while the turn is busy.
    ///
    /// `task_live` is the `abortSignal` answer of
    /// `useCancelRequest.ts:129-153`: while true, Esc/Ctrl+C abort the task
    /// and keep the queue; the pop-queue branch is the idle loop's.
    pub fn handle(&mut self, event: InputEvent, task_live: bool) -> BusyKeyAction {
        match busy_key_route(event) {
            BusyRoute::NonPrompt => BusyKeyAction::Redraw,
            BusyRoute::Prompt(event) => match event {
                InputEvent::Char(character) => {
                    self.input.insert_char(character);
                    self.status = None;
                    self.bump()
                }
                InputEvent::Paste(text) => {
                    // Strip control characters EXCEPT the line-editor ones:
                    // the busy draft is multiline (a pasted paragraph is
                    // normal, `handlePromptSubmit` carries newlines straight
                    // into the queued value), unlike the approval dialog's
                    // single-line feedback field that filters `is_control()`
                    // wholesale. `\r` drops (line endings arrive as `\n` on
                    // the wire), `\t` stays and renders as spaces at paint.
                    let clean: String = text
                        .chars()
                        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                        .collect();
                    self.input.insert_str(&clean);
                    self.status = None;
                    self.bump()
                }
                InputEvent::Newline => {
                    self.input.newline();
                    self.bump()
                }
                InputEvent::Backspace => {
                    self.input.backspace();
                    self.bump()
                }
                InputEvent::Delete => {
                    self.input.delete();
                    self.bump()
                }
                InputEvent::Left => {
                    self.input.move_left();
                    self.bump()
                }
                InputEvent::Right => {
                    self.input.move_right();
                    self.bump()
                }
                InputEvent::Home => {
                    self.input.home();
                    self.bump()
                }
                InputEvent::End | InputEvent::CtrlE => {
                    self.input.end();
                    self.bump()
                }
                InputEvent::Up | InputEvent::Down => {
                    // History recall while busy is a deliberate no-op: the
                    // busy draft is queue-entry material, not the session
                    // prompt, and the idle navigator must not double-consume.
                    self.bump()
                }
                InputEvent::Tab | InputEvent::BackTab => self.bump(),
                InputEvent::ToggleHelp => {
                    // `map_key` routes `?` here, and the idle prompt decides
                    // "empty -> open help / text -> insert". The pump has no
                    // help panel, so while busy `?` always means the literal
                    // character - a human composing "what?" mid-turn gets
                    // their `?`.
                    self.input.insert_char('?');
                    self.status = None;
                    self.bump()
                }
                InputEvent::Submit => {
                    // `handlePromptSubmit.ts:314-351`: trim, enqueue
                    // `prompt`/`next`, clear the buffer. No nested turn is
                    // started - the commit belongs to the queue.
                    let raw = self.input.text();
                    let trimmed = raw.trim();
                    if trimmed.is_empty() || trimmed == "/" {
                        return self.bump();
                    }
                    let submitted = prompt_editor::expand_pasted_text(trimmed, &Default::default());
                    if self.queue.enqueue_user_prompt(&submitted).is_some() {
                        self.input.clear();
                        self.status = Some("queued for next turn".into());
                        self.commits.push(submitted.clone());
                        self.bump();
                        return BusyKeyAction::Queued(submitted);
                    }
                    // `enqueue_user_prompt` returns None only for empty
                    // input, which the guard above already rejected.
                    self.bump()
                }
                InputEvent::Interrupt | InputEvent::Cancel => {
                    if task_live {
                        // `useCancelRequest.ts:95-102`: abort only the task;
                        // the draft and every queued entry survive.
                        self.interrupted = true;
                        self.status = Some("interrupting...".into());
                        self.bump();
                        return BusyKeyAction::Interrupt;
                    }
                    // Task already ended: `handleCancel` priority 2 (pop the
                    // queue into the prompt) is the idle loop's job.
                    self.bump()
                }
                _ => self.bump(),
            },
        }
    }

    /// The turn's fold result: the unsubmitted draft, the committed texts,
    /// the last status line, and whether the turn was interrupted.
    fn into_fold(self) -> BusyFold {
        BusyFold {
            draft: self.input.text(),
            commits: self.commits,
            status: self.status,
            interrupted: self.interrupted,
        }
    }

    fn bump(&mut self) -> BusyKeyAction {
        self.version = self.version.wrapping_add(1);
        BusyKeyAction::Redraw
    }
}

/// What a finished turn hands back to the main loop.
pub(crate) struct BusyFold {
    pub draft: String,
    pub commits: Vec<String>,
    pub status: Option<String>,
    pub interrupted: bool,
}

fn push_wrapped(rows: &mut Vec<BandRow>, text: &str, width: u16) {
    for row in super::wrap_band_text(text, width) {
        rows.push(BandRow {
            prefix: String::new(),
            text: row,
        });
    }
}

// ---------------------------------------------------------------------------
// The turn-interrupt registration: how Esc/Ctrl+C aborts a running request
// ---------------------------------------------------------------------------

struct InterruptSlot {
    token: crate::api::CancellationToken,
}

fn interrupt_slot() -> &'static Mutex<Option<InterruptSlot>> {
    static SLOT: OnceLock<Mutex<Option<InterruptSlot>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Register the provider cancellation token of the turn about to run, so the
/// busy keyboard can abort it (`useCancelRequest.ts`'s `abortSignal.abort()`).
/// The stored clone shares the `Arc<AtomicBool>` the provider's transport
/// workers poll between reads (`crate::api::CancellationToken` and the
/// `check()`/`recv_timeout` loops in `api.rs`), so cancelling it stops
/// in-flight reads without a socket abort - the same effect SIGINT has today.
///
/// Nesting is stack-disciplined: a newer registration overwrites the slot and
/// stores the previous occupant, and its guard restores that on drop, so a
/// subagent turn finishing never strands the outer turn's cancellation.
///
/// `pub(crate)` for the `main.rs` host wiring: `ask_with_cancel` calls this for
/// every turn the busy keyboard owns (gated on [`busy_turn_active`], since the
/// slot's only consumer is the pump and `-p`/piped/headless routes have none).
/// The `#[allow(dead_code)]` that covered the delivered-but-unapplied window is
/// deliberately gone: if the call site is ever removed, the compiler should say
/// so instead of the attribute hiding an unwiring.
pub(crate) fn register_turn_interrupt(token: &crate::api::CancellationToken) -> TurnInterruptGuard {
    let previous = if let Ok(mut slot) = interrupt_slot().lock() {
        slot.replace(InterruptSlot {
            token: token.clone(),
        })
    } else {
        None
    };
    TurnInterruptGuard(previous)
}

/// Releases the turn's interrupt registration; see [`register_turn_interrupt`].
/// Cleared when the prompt function returns, so a finished turn can never be
/// cancelled twice and a `-p` run never sees a stale registration. Holds the
/// slot's previous occupant and restores it on drop (stack discipline).
pub(crate) struct TurnInterruptGuard(Option<InterruptSlot>);

impl Drop for TurnInterruptGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = interrupt_slot().lock() {
            *slot = self.0.take();
        }
    }
}

/// Whether a registered live turn can still be interrupted - the busy
/// handler's `task_live` gate. A token already flipped by Ctrl+C or a real
/// SIGINT reads as not-live: there is nothing left to cancel, and
/// `useCancelRequest.ts:129` requires `!abortSignal.aborted` to claim the key.
pub(crate) fn turn_is_live() -> bool {
    interrupt_slot()
        .lock()
        .map(|slot| {
            slot.as_ref()
                .map(|registered| !registered.token.is_cancelled())
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// Set when the *keyboard* (not a signal, not a dialog) cancelled the turn.
/// The `run_tui` submit arm takes this flag to turn the provider's
/// cancellation error back into a normal "return to the prompt" outcome -
/// legacy's cancel ends the task and keeps the REPL, it never exits the app.
static KEYBOARD_CANCELLED: AtomicBool = AtomicBool::new(false);

/// Fire the registered turn's cancellation. Returns whether a live turn was
/// actually aborted (the draft and the queue are never touched here -
/// `useCancelRequest.ts` keeps both).
pub(crate) fn cancel_registered_turn() -> bool {
    let cancelled = {
        let Ok(slot) = interrupt_slot().lock() else {
            return false;
        };
        let Some(registered) = slot.as_ref() else {
            return false;
        };
        if registered.token.is_cancelled() {
            false
        } else {
            registered.token.cancel();
            true
        }
    };
    if cancelled {
        KEYBOARD_CANCELLED.store(true, Ordering::SeqCst);
    }
    cancelled
}

/// Take the keyboard-cancel flag (read + reset). True only if the *last*
/// cancellation of a live turn came from this module's Esc/Ctrl+C path, so a
/// SIGINT- or dialog-driven unwind is never mistaken for a busy-key cancel.
pub(crate) fn take_keyboard_cancel() -> bool {
    KEYBOARD_CANCELLED.swap(false, Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// The pump thread
// ---------------------------------------------------------------------------

fn keyboard_slot() -> &'static Mutex<Option<BusyKeyboard>> {
    static KEYBOARD: OnceLock<Mutex<Option<BusyKeyboard>>> = OnceLock::new();
    KEYBOARD.get_or_init(|| Mutex::new(None))
}

fn reader_slot() -> &'static Mutex<Option<JoinHandle<()>>> {
    static READER: OnceLock<Mutex<Option<JoinHandle<()>>>> = OnceLock::new();
    READER.get_or_init(|| Mutex::new(None))
}

static PUMP_RUNNING: AtomicBool = AtomicBool::new(false);

/// Whether the busy pump owns the keyboard.
pub(crate) fn pump_is_running() -> bool {
    PUMP_RUNNING.load(Ordering::SeqCst)
}

/// Start the busy keyboard pump for the turn that just armed the live band.
///
/// Only `run_tui` calls it, and only when [`super::stream_band_live`] is
/// true and the action is a plain prompt turn. Installs a fresh
/// [`BusyKeyboard`] sharing the host's [`TurnQueue`], then spawns the reader.
pub(crate) fn start(queue: TurnQueue) {
    install(queue);
    spawn_reader();
}

/// Install a fresh keyboard for the turn and stop any leaked previous
/// reader, without spawning. Split out so the lifecycle tests exercise the
/// slot protocol without ever touching a console.
fn install(queue: TurnQueue) {
    stop_and_join();
    // A cancel that was never folded (a handler that returned early with `?`)
    // must not mislabel the next turn's outcome.
    KEYBOARD_CANCELLED.store(false, Ordering::SeqCst);
    if let Ok(mut slot) = keyboard_slot().lock() {
        *slot = Some(BusyKeyboard::new(queue));
    }
}

/// Whether a busy keyboard is installed for the current turn (pump running
/// or paused by a dialog). `run_tui` uses this to decide whether to fold.
pub(crate) fn busy_turn_active() -> bool {
    keyboard_slot()
        .lock()
        .map(|slot| slot.is_some())
        .unwrap_or(false)
}

fn spawn_reader() {
    // Platform split, deliberate - see the module docs. On Windows the pump
    // holds raw mode (input flags only; host output is unaffected) and owns
    // the keyboard per key. On Unix the console stays cooked so the host's
    // bare-`\n` stdout writes are never exposed to `cfmakeraw`; input then
    // arrives line-buffered and the pump still queues whole typed lines at
    // their Enter, with Ctrl+C flowing through the existing SIGINT bridge.
    #[cfg(windows)]
    if enable_raw_mode().is_err() {
        return;
    }
    PUMP_RUNNING.store(true, Ordering::SeqCst);
    match thread::Builder::new()
        .name("claudex-busy-keyboard".into())
        .spawn(pump_loop)
    {
        Ok(handle) => {
            if let Ok(mut slot) = reader_slot().lock() {
                *slot = Some(handle);
            }
        }
        Err(_) => {
            PUMP_RUNNING.store(false, Ordering::SeqCst);
            #[cfg(windows)]
            let _ = disable_raw_mode();
        }
    }
}

/// Stop the pump (leaving the keyboard installed so a dialog can resume it).
fn stop_and_join() {
    if !PUMP_RUNNING.swap(false, Ordering::SeqCst) {
        return;
    }
    let handle = reader_slot().lock().ok().and_then(|mut slot| slot.take());
    // The reader notices the flag within one poll ([`PUMP_POLL`]); the join
    // bound tolerates a terminal that answers nothing by giving up - the
    // abandoned thread holds no lock at that point (paints go through the
    // band lock, which it only ever takes for one keystroke).
    if let Some(handle) = handle {
        let deadline = Instant::now() + PUMP_JOIN;
        while Instant::now() < deadline {
            if handle.is_finished() {
                let _ = handle.join();
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
    // The pump owned raw mode on Windows (input flags only); give the cooked
    // console back so the dialog's own enable-drive-restore sequence sees
    // the handoff contract it documents. On Unix the pump never touched the
    // mode, and there is nothing to restore.
    #[cfg(windows)]
    let _ = disable_raw_mode();
}

/// Fold the pump result. Stops the reader, releases raw mode, and takes the
/// [`BusyKeyboard`] out so the main loop owns the draft again. Returns `None`
/// when no pump ran this turn, so the caller can fold unconditionally.
pub(crate) fn fold() -> Option<BusyFold> {
    stop_and_join();
    let keyboard = keyboard_slot()
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())?;
    // Draft rows still on screen are the band's to carry: the band slot is
    // released by the turn's guard before the viewport repaints, and stray
    // draft lines are ordinary scrollback of prompt text the human typed -
    // the same contract a committed tool row gets (`StreamBandGuard`'s doc).
    Some(keyboard.into_fold())
}

/// Resume the pump after a pause (the dialog closed, the turn continues).
/// No-op when the keyboard was already folded away (the turn ended while the
/// dialog was up) or the pump already runs.
fn resume_reader() {
    if pump_is_running() {
        return;
    }
    let installed = keyboard_slot()
        .lock()
        .map(|slot| slot.is_some())
        .unwrap_or(false);
    if installed {
        spawn_reader();
    }
}

/// RAII pause for the approval/trust dialog paths: stops the reader before
/// the dialog paints or reads, and resumes it when the dialog is done. While
/// the guard is alive the busy keyboard is frozen - the dialog owns the
/// terminal, and its own Esc/`n` is the abort path for the tool it guards.
pub(crate) struct DialogPause {
    was_running: bool,
}

impl DialogPause {
    pub(crate) fn new() -> Self {
        let was_running = pump_is_running();
        if was_running {
            stop_and_join();
        }
        Self { was_running }
    }
}

impl Default for DialogPause {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DialogPause {
    fn drop(&mut self) {
        // A dialog can outlive the turn that opened it: the tool result and
        // the final assistant message may both land before `ask()` returns.
        // `fold()` has then already cleared the interrupt token, and
        // restarting the pump here would hand it the keyboard forever —
        // `/exit` and the double Ctrl-C would be swallowed as draft text.
        // Resume only while the turn is still live; otherwise the main loop
        // owns stdin again.
        if self.was_running && turn_is_live() {
            resume_reader();
        }
    }
}

/// The reader loop: own the terminal's events while the main thread is parked
/// in the host handler, route them through the pure [`BusyKeyboard`] state
/// machine, and repaint the draft through [`super::publish_busy_draft`] -
/// the band lock, the only paint path that is safe against
/// `report_turn_event`'s erase-and-reprint pairs.
///
/// The poll timeout doubles as the busy frame's clock ([`super::publish_turn_tick`]).
/// This thread is the only thing in the program that runs on a timer while a turn
/// is in flight, and audit §7 #1's frame needs exactly that: the input loop's own
/// `Tick` - the only thing that advances the spinner - cannot fire because the
/// loop is parked in the handler, so a frame painted once would have shown the
/// same glyph for the whole turn. Painting through the band lock is what makes
/// this safe: a tick and an answer paint serialize and can never interleave an
/// erase-and-reprint pair.
fn pump_loop() {
    while PUMP_RUNNING.load(Ordering::SeqCst) {
        let Ok(true) = event::poll(PUMP_POLL) else {
            // A poll *failure* (a vanished console) ends the thread; a
            // timeout loops on and re-checks the stop flag.
            if event::poll(Duration::ZERO).is_err() {
                return;
            }
            // Nothing to read is the idle tick: advance the busy frame if its
            // interval has come round. Cheap and self-cancelling - with no frame
            // live, and on any path where no band is armed at all, it paints zero
            // bytes.
            super::publish_turn_tick();
            continue;
        };
        let Ok(ev) = event::read() else {
            return;
        };
        let changed = match &ev {
            Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                route_key(key)
            }
            Event::Paste(text) => {
                let text = text.clone();
                with_keyboard(|kb| kb.handle(InputEvent::Paste(text), turn_is_live())).is_some()
            }
            _ => false,
        };
        if changed {
            refresh_draft();
        }
    }
}

/// Route one key through the state machine. The interrupt fires outside the
/// keyboard lock (the provider token slot is a different lock; holding both
/// would invite an order the band lock could deadlock against).
fn route_key(key: &KeyEvent) -> bool {
    let event = map_key(key);
    let Some(action) = with_keyboard(|kb| kb.handle(event, turn_is_live())) else {
        return false;
    };
    match action {
        BusyKeyAction::Interrupt => {
            cancel_registered_turn();
            true
        }
        BusyKeyAction::Queued(_) | BusyKeyAction::Redraw => true,
    }
}

fn with_keyboard<R>(f: impl FnOnce(&mut BusyKeyboard) -> R) -> Option<R> {
    let Ok(mut slot) = keyboard_slot().lock() else {
        return None;
    };
    slot.as_mut().map(f)
}

/// Repaint the draft block even when the state machine did not move: a tool
/// commit (`record_transcript`) erases the band *including* the draft, and
/// the pump would otherwise not notice until the next keystroke. Forces a
/// snapshot of the current rows and publishes them.
pub(crate) fn republish_draft() {
    if !pump_is_running() && !busy_turn_active() {
        return;
    }
    // `TurnFinished` clears both the frame and the draft. A tool result that is
    // committed right after it (a local slash-command result goes through the
    // same path) must not resurrect the empty `>` prompt line into scrollback.
    if !super::band_frame_live() {
        return;
    }
    super::publish_busy_draft(&|width| {
        with_keyboard(|kb| {
            let rows = kb.draft_rows(width);
            kb.painted_version = kb.version;
            rows
        })
        .unwrap_or_default()
        .into_iter()
        .map(|row| format!("{}{}", row.prefix, row.text))
        .collect()
    });
}

/// Repaint the draft block if the state machine moved since the last paint.
/// The row build runs inside [`super::publish_busy_draft`]'s band-lock scope,
/// so geometry and paint see the same frame.
fn refresh_draft() {
    if !with_keyboard(|kb| kb.draft_dirty()).unwrap_or(false) {
        return;
    }
    republish_draft();
}

/// Fold the pump result into the viewport owner: the unsubmitted draft goes
/// back into the live prompt (legacy keeps `PromptInput` mounted across the
/// busy period, so a half-typed note is not lost when the answer lands), the
/// committed texts join the history the way `submit()` records them, and the
/// last status line carries over so "queued for next turn" / "interrupting"
/// survives into the idle frame.
pub(crate) fn apply_fold(state: &mut InteractiveState, folded: BusyFold) {
    let BusyFold {
        draft,
        commits,
        status,
        interrupted,
    } = folded;
    for text in commits {
        // Parity with `InteractiveState::submit`'s history push, replayed
        // through the real store now that the main thread owns the writer.
        if let Err(error) = state.history.push(&text) {
            state.status = Some(format!("history not saved: {error:#}"));
        }
    }
    if let Some(status) = status {
        state.status = Some(status);
    }
    if interrupted && state.status.is_none() {
        state.status = Some("turn interrupted - queued prompts kept".into());
    }
    let trimmed = draft.trim();
    if !trimmed.is_empty() && state.input.is_empty() {
        state.input.set_text(&draft);
        state.maybe_truncate_input_to_placeholder();
        state.input.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_queue::{PromptInputMode, QueuePriority};
    use crate::tty::{HistoryStore, InteractiveState};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    /// The pump's state lives in process-wide slots (the turn registration,
    /// the keyboard, the band), exactly like the real loop runs one
    /// interactive TUI per process. `cargo test` runs test fns on parallel
    /// threads, so the slot-touching tests below take this lock - the
    /// serialization the production code gets from running one loop per
    /// process, re-created for the test harness.
    static SLOT_LOCK: Mutex<()> = Mutex::new(());

    /// Lock the process-wide slots for one test. Poisoned-on-panic recovery:
    /// an assertion failure here already failed the test, and the slots hold
    /// no invariant the next test cannot reset (`install`/`fold` clear them).
    fn slots() -> std::sync::MutexGuard<'static, ()> {
        SLOT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn typed(text: &str) -> Vec<Event> {
        text.chars().map(|c| press(KeyCode::Char(c))).collect()
    }

    fn queued_texts(queue: &TurnQueue) -> Vec<String> {
        queue
            .snapshot()
            .iter()
            .map(|cmd| cmd.value.extract_text())
            .collect()
    }

    fn keyboard() -> (BusyKeyboard, TurnQueue) {
        let queue = TurnQueue::new();
        (BusyKeyboard::new(queue.clone()), queue)
    }

    /// A drive over recorded events - the same seam
    /// `approval_dialog::drive` uses, no thread and no terminal.
    fn drive(kb: &mut BusyKeyboard, events: Vec<Event>, task_live: bool) -> Vec<BusyKeyAction> {
        events
            .into_iter()
            .filter_map(|ev| match ev {
                Event::Key(key)
                    if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                {
                    Some(kb.handle(map_key(&key), task_live))
                }
                Event::Paste(text) => Some(kb.handle(InputEvent::Paste(text), task_live)),
                _ => None,
            })
            .collect()
    }

    // -----------------------------------------------------------------
    // The producer: typing while busy, Enter enqueues
    // -----------------------------------------------------------------

    #[test]
    fn characters_edit_the_draft_and_enter_enqueues_a_next_priority_prompt() {
        let (mut kb, queue) = keyboard();
        for c in "hello".chars() {
            assert_eq!(kb.handle(InputEvent::Char(c), true), BusyKeyAction::Redraw);
        }
        assert_eq!(kb.input().text(), "hello");
        assert!(queue.is_empty(), "no commit before Enter");
        assert_eq!(
            kb.handle(InputEvent::Submit, true),
            BusyKeyAction::Queued("hello".into())
        );
        // handlePromptSubmit.ts:314-344 -> messageQueueManager.ts:128-135:
        // enqueue({value, mode:'prompt'}) with the default priority `next`.
        assert_eq!(queued_texts(&queue), vec!["hello"]);
        let snapshot = queue.snapshot();
        assert_eq!(snapshot[0].mode, PromptInputMode::Prompt);
        assert_eq!(snapshot[0].effective_priority(), QueuePriority::Next);
        // :346-350: the buffer clears after enqueue.
        assert!(kb.input().is_empty());
        assert_eq!(kb.status.as_deref(), Some("queued for next turn"));
        assert!(kb.draft_dirty(), "the paint must follow the commit");
    }

    #[test]
    fn empty_and_bare_slash_submits_are_swallowed_like_the_idle_path() {
        let (mut kb, queue) = keyboard();
        kb.handle(InputEvent::Char(' '), true);
        assert_eq!(
            kb.handle(InputEvent::Submit, true),
            BusyKeyAction::Redraw,
            "whitespace-only input never enqueues (submit()'s trim guard)"
        );
        assert!(queue.is_empty());
        kb.handle(InputEvent::Char('/'), true);
        assert_eq!(
            kb.handle(InputEvent::Submit, true),
            BusyKeyAction::Redraw,
            "a bare `/` keeps the command list alive instead of submitting"
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn caret_and_erase_edits_survive_until_the_commit() {
        let (mut kb, queue) = keyboard();
        for c in "first second".chars() {
            kb.handle(InputEvent::Char(c), true);
        }
        // Cursor after "second"; one Left parks it before the `d`, and the
        // Backspace eats the `n` behind it - the same arithmetic as the idle
        // prompt's readline edit (delete-before-cursor).
        kb.handle(InputEvent::Left, true);
        kb.handle(InputEvent::Backspace, true);
        assert_eq!(kb.input().text(), "first secod");
        kb.handle(InputEvent::Submit, true);
        assert_eq!(queued_texts(&queue), vec!["first secod"]);
    }

    #[test]
    fn multiple_commits_keep_the_queue_order_and_the_draft() {
        let (mut kb, queue) = keyboard();
        for text in ["one", "two"] {
            for c in text.chars() {
                kb.handle(InputEvent::Char(c), true);
            }
            kb.handle(InputEvent::Submit, true);
        }
        assert_eq!(queued_texts(&queue), vec!["one", "two"]);
        assert_eq!(kb.commits(), ["one", "two"]);
        // More typing after a commit stays unsubmitted.
        for c in "next".chars() {
            kb.handle(InputEvent::Char(c), true);
        }
        let folded = kb.into_fold();
        assert_eq!(folded.draft, "next");
        assert_eq!(folded.commits.len(), 2);
        assert!(!folded.interrupted);
    }

    #[test]
    fn paste_while_busy_folds_into_the_draft_and_commits_like_typing() {
        let (mut kb, queue) = keyboard();
        kb.handle(InputEvent::Paste("line one\nline two\r".into()), true);
        assert_eq!(kb.input().text(), "line one\nline two");
        kb.handle(InputEvent::Submit, true);
        assert_eq!(queued_texts(&queue), vec!["line one\nline two"]);
    }

    // -----------------------------------------------------------------
    // Esc / Ctrl+C: the useCancelRequest.ts priority table
    // -----------------------------------------------------------------

    #[test]
    fn cancel_while_task_live_interrupts_and_keeps_buffer_and_queue() {
        let (mut kb, queue) = keyboard();
        queue.enqueue_user_prompt("earlier note");
        for c in "un".chars() {
            kb.handle(InputEvent::Char(c), true);
        }
        for event in [InputEvent::Cancel, InputEvent::Interrupt] {
            let label = format!("{event:?}");
            assert_eq!(
                kb.handle(event, true),
                BusyKeyAction::Interrupt,
                "{label}: the abortSignal branch fires first (:95-102)"
            );
            assert_eq!(kb.input().text(), "un", "the draft survives the cancel");
            assert_eq!(
                queued_texts(&queue),
                vec!["earlier note"],
                "ESC while a task runs leaves the queue intact"
            );
            assert!(kb.interrupted());
        }
    }

    #[test]
    fn cancel_after_the_task_ends_leaves_queue_and_draft_to_the_idle_loop() {
        // `handleCancel` priority 2 (popAllEditable) belongs to the idle
        // React tree; the busy pump must not pop while the main loop still
        // owns the prompt buffer.
        let (mut kb, queue) = keyboard();
        queue.enqueue_user_prompt("pending");
        for c in "keep".chars() {
            kb.handle(InputEvent::Char(c), true);
        }
        assert_eq!(kb.handle(InputEvent::Cancel, false), BusyKeyAction::Redraw);
        assert_eq!(queued_texts(&queue), vec!["pending"]);
        assert_eq!(kb.input().text(), "keep");
        assert!(!kb.interrupted());
    }

    // -----------------------------------------------------------------
    // The route table
    // -----------------------------------------------------------------

    #[test]
    fn route_hands_global_screen_keys_back_to_the_main_loop() {
        assert_eq!(
            busy_key_route(InputEvent::ToggleTranscript),
            BusyRoute::NonPrompt
        );
        assert_eq!(
            busy_key_route(InputEvent::Redraw),
            BusyRoute::NonPrompt,
            "ctrl+l is app:redraw, not prompt editing"
        );
        assert_eq!(
            busy_key_route(InputEvent::Eof),
            BusyRoute::NonPrompt,
            "ctrl+d during a turn is an exit gesture the pump may not eat"
        );
        assert_eq!(
            busy_key_route(InputEvent::Char('a')),
            BusyRoute::Prompt(InputEvent::Char('a'))
        );
        assert_eq!(
            busy_key_route(InputEvent::Submit),
            BusyRoute::Prompt(InputEvent::Submit)
        );
    }

    #[test]
    fn non_prompt_keys_never_reach_the_queue() {
        let (mut kb, queue) = keyboard();
        for c in "text".chars() {
            kb.handle(InputEvent::Char(c), true);
        }
        kb.handle(InputEvent::ToggleTranscript, true);
        kb.handle(InputEvent::CycleMode, true);
        kb.handle(InputEvent::Eof, true);
        assert_eq!(kb.input().text(), "text", "the draft is untouched");
        assert!(queue.is_empty());
    }

    // -----------------------------------------------------------------
    // The draft block: rows under the band
    // -----------------------------------------------------------------

    #[test]
    fn draft_rows_always_show_the_prompt_line_and_stay_inside_the_budget() {
        let (mut kb, _) = keyboard();
        let empty = kb.draft_rows(40);
        assert_eq!(empty.len(), 1);
        // The wrap collapses the trailing space (`wrap_band_text` drops runs
        // of whitespace), so the caret line reads as a bare `>`.
        assert_eq!(empty[0].text, ">");
        for c in "a long queued note with several words that will wrap around".chars() {
            kb.handle(InputEvent::Char(c), true);
        }
        let rows = kb.draft_rows(40);
        assert!(
            rows.len() <= BUSY_DRAFT_MAX_ROWS,
            "the draft asks for at most its own budget: {rows:?}"
        );
        for row in &rows {
            assert!(
                ratatui::text::Span::raw(&row.text).width() <= 40,
                "row {:?} overflows the width",
                row.text
            );
        }
    }

    #[test]
    fn question_mark_inserts_while_busy_like_a_typing_human() {
        let (mut kb, _) = keyboard();
        kb.handle(InputEvent::ToggleHelp, true);
        assert_eq!(kb.input().text(), "?");
    }

    // -----------------------------------------------------------------
    // The interrupt registration (the main.rs seam, tty side)
    // -----------------------------------------------------------------

    #[test]
    fn cancel_registered_turn_flips_the_providers_flag() {
        let _slots = slots();
        use crate::api::CancellationToken as ApiToken;
        let token = ApiToken::new();
        assert!(!turn_is_live());
        let _guard = register_turn_interrupt(&token);
        assert!(turn_is_live());
        assert!(!token.is_cancelled());
        assert!(
            cancel_registered_turn(),
            "a live registration is cancellable"
        );
        assert!(
            token.is_cancelled(),
            "the provider's own token flipped: in-flight reads stop"
        );
        assert!(
            !cancel_registered_turn(),
            "a cancelled turn is not cancelled twice"
        );
        assert!(!turn_is_live(), "a cancelled token is no longer live");
        assert!(take_keyboard_cancel(), "the keyboard owns this cancel");
        assert!(!take_keyboard_cancel(), "and the flag is one-shot");
        drop(_guard);
        assert!(!turn_is_live(), "the guard released the slot");
        assert!(!cancel_registered_turn(), "nothing to cancel after release");
    }

    #[test]
    fn nested_registration_releases_only_its_own_generation() {
        let _slots = slots();
        use crate::api::CancellationToken as ApiToken;
        let outer = ApiToken::new();
        let inner = ApiToken::new();
        let outer_guard = register_turn_interrupt(&outer);
        let inner_guard = register_turn_interrupt(&inner);
        assert!(turn_is_live());
        drop(inner_guard);
        assert!(turn_is_live(), "the outer turn's registration survives");
        assert!(cancel_registered_turn());
        assert!(outer.is_cancelled(), "and it is the outer token");
        drop(outer_guard);
        assert!(!turn_is_live());
        let _ = take_keyboard_cancel();
    }

    #[test]
    fn interrupt_through_the_keyboard_fires_the_registered_turn() {
        let _slots = slots();
        use crate::api::CancellationToken as ApiToken;
        let token = ApiToken::new();
        let _guard = register_turn_interrupt(&token);
        let (mut kb, _queue) = keyboard();
        assert_eq!(
            kb.handle(InputEvent::Cancel, turn_is_live()),
            BusyKeyAction::Interrupt
        );
        assert!(cancel_registered_turn());
        assert!(
            token.is_cancelled(),
            "the pump's Esc cancelled the provider"
        );
        let _ = take_keyboard_cancel();
    }

    // -----------------------------------------------------------------
    // Fold-back into the viewport owner
    // -----------------------------------------------------------------

    fn fixture_state() -> InteractiveState {
        InteractiveState::with_history(HistoryStore::in_memory("fixture", None), (80, 24))
    }

    #[test]
    fn fold_restores_the_draft_and_records_commits_like_a_busy_submit() {
        let (mut kb, queue) = keyboard();
        for c in "note one".chars() {
            kb.handle(InputEvent::Char(c), true);
        }
        kb.handle(InputEvent::Submit, true);
        for c in "half typed".chars() {
            kb.handle(InputEvent::Char(c), true);
        }
        let folded = kb.into_fold();
        let mut state = fixture_state();
        apply_fold(&mut state, folded);
        // The draft returns to the live prompt, caret at the end - the human
        // who typed "half typed" while busy finishes it now.
        assert_eq!(state.input.text(), "half typed");
        // The commit landed in the queue during the turn (the producer side)
        // and in history at the fold (parity with `submit()`'s push).
        assert_eq!(queued_texts(&queue), vec!["note one"]);
        assert!(
            state
                .history
                .entries()
                .iter()
                .any(|entry| entry.display == "note one")
        );
    }

    /// Probe-settled against `bun .tmp-vim-probe/paste-oracle.ts` and
    /// `paste-oracle-2.ts` (W2-6): a busy draft over 10000 UTF-16 units is a
    /// set input to the already-mounted prompt, so `apply_fold` runs the same
    /// `useMaybeTruncateInput` post-pass legacy's prompt input fires for ANY
    /// set value. Oracle: `parseReferences` prints
    /// `"[...Truncated text #5 +9 lines...]" => id 5` (the truncation ref
    /// parses back as a pasted-content id), `truncate 10001 chars` is a
    /// 1034-unit `truncatedText` (500 head + 34 ref + 500 tail) with a
    /// 9001-unit body, and `truncateIds` is `max(existing) + 1`.
    #[test]
    fn fold_truncates_an_over_threshold_draft_to_the_placeholder() {
        let mut state = fixture_state();
        apply_fold(
            &mut state,
            BusyFold {
                draft: "a".repeat(10_001),
                commits: Vec::new(),
                status: None,
                interrupted: false,
            },
        );
        let text = state.input.text();
        assert_eq!(text.chars().count(), 1034, "500 head + 34 ref + 500 tail");
        assert!(text.starts_with(&"a".repeat(500)));
        assert!(text.contains("[...Truncated text #1 +0 lines...]"));
        assert_eq!(state.pasted_contents.len(), 1);
        assert_eq!(state.pasted_contents["1"]["id"], 1);
        assert_eq!(
            state.pasted_contents["1"]["content"]
                .as_str()
                .unwrap()
                .len(),
            9_001
        );
        assert_eq!(state.input.offset(), text.chars().count(), "cursor at end");
    }

    #[test]
    fn fold_never_clobbers_a_prompt_the_human_was_already_typing() {
        let mut state = fixture_state();
        state.input.set_text("kept");
        state.input.set_offset(4);
        apply_fold(
            &mut state,
            BusyFold {
                draft: "stale busy draft".into(),
                commits: Vec::new(),
                status: None,
                interrupted: false,
            },
        );
        assert_eq!(
            state.input.text(),
            "kept",
            "the idle buffer wins when it is not empty"
        );
    }

    #[test]
    fn fold_carries_the_interrupt_notice_and_the_status_line() {
        let mut state = fixture_state();
        apply_fold(
            &mut state,
            BusyFold {
                draft: String::new(),
                commits: Vec::new(),
                status: Some("queued for next turn".into()),
                interrupted: true,
            },
        );
        assert_eq!(state.status.as_deref(), Some("queued for next turn"));
        let mut second = fixture_state();
        apply_fold(
            &mut second,
            BusyFold {
                draft: String::new(),
                commits: Vec::new(),
                status: None,
                interrupted: true,
            },
        );
        assert_eq!(
            second.status.as_deref(),
            Some("turn interrupted - queued prompts kept")
        );
    }

    // -----------------------------------------------------------------
    // Pump lifecycle against the shared slots (no console: the reader thread
    // cannot be exercised here, but the slot protocol can)
    // -----------------------------------------------------------------

    #[test]
    fn install_fold_round_trip_the_keyboard_without_a_terminal() {
        let _slots = slots();
        let queue = TurnQueue::new();
        queue.enqueue_user_prompt("from a prior producer");
        // No console in a test process: exercise the slot protocol through
        // `install` directly (the spawn half of `start` is guarded on raw
        // mode by the platform and on the join bound by `stop_and_join`).
        install(queue.clone());
        assert!(busy_turn_active());
        // Simulate what the reader thread would have written.
        with_keyboard(|kb| {
            kb.handle(InputEvent::Char('z'), true);
            kb.handle(InputEvent::Submit, true);
        })
        .expect("the installed keyboard is reachable");
        let folded = fold().expect("the keyboard survives for the fold");
        assert_eq!(folded.draft, "");
        assert_eq!(queued_texts(&queue), vec!["from a prior producer", "z"]);
        assert!(fold().is_none(), "a second fold takes nothing");
        assert!(!busy_turn_active());
    }

    #[test]
    fn install_replaces_the_previous_keyboard() {
        let _slots = slots();
        let first = TurnQueue::new();
        let second = TurnQueue::new();
        install(first.clone());
        install(second.clone());
        with_keyboard(|kb| {
            kb.handle(InputEvent::Char('q'), true);
            kb.handle(InputEvent::Submit, true);
        })
        .unwrap();
        let folded = fold().unwrap();
        assert_eq!(queued_texts(&second), vec!["q"]);
        assert!(first.is_empty(), "the replaced queue receives nothing");
        assert_eq!(folded.commits, ["q"]);
    }

    #[test]
    fn dialog_pause_is_a_noop_without_a_pump() {
        let _slots = slots();
        // The approval dialog path runs in plain `-p` and test processes too;
        // a pause with no pump must not spawn or join anything.
        assert!(!pump_is_running());
        let pause = DialogPause::new();
        assert!(!pump_is_running());
        drop(pause);
        assert!(!pump_is_running());
    }

    #[test]
    fn drive_helper_walks_recorded_events_like_the_real_pump() {
        let (mut kb, queue) = keyboard();
        let mut events = typed("pump me");
        events.push(press(KeyCode::Enter));
        let actions = drive(&mut kb, events, true);
        assert_eq!(
            actions.last(),
            Some(&BusyKeyAction::Queued("pump me".into()))
        );
        assert_eq!(queued_texts(&queue), vec!["pump me"]);
    }
}
