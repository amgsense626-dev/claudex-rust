//! The three-state query lifecycle guard, ported from
//! `src/utils/QueryGuard.ts`.
//!
//! Legacy's class is a synchronous state machine consumed by React's
//! `useSyncExternalStore` in `REPL.tsx:934-950` / `useQueueProcessor.ts:40-46`.
//! Three states decide who may submit a turn:
//!
//! * `Idle` — nothing is in flight; the queue processor may reserve.
//! * `Dispatching` — a queued item was dequeued and the async chain has not
//!   reached `onQuery` yet. `is_active` is already true, so a second queue
//!   effect run cannot re-enter during that gap (`QueryGuard.ts:13-17`).
//! * `Running` — `tryStart` succeeded and a query owns the turn.
//!
//! The transitions are exactly legacy's (`QueryGuard.ts:33-101`):
//!
//! | call | from | to | result |
//! |---|---|---|---|
//! | [`QueryGuard::reserve`] | idle | dispatching | `true` |
//! | [`QueryGuard::cancel_reservation`] | dispatching | idle | notify |
//! | [`QueryGuard::try_start`] | idle or dispatching | running | new generation |
//! | [`QueryGuard::end`] matching generation | running | idle | `true` |
//! | [`QueryGuard::force_end`] | dispatching or running | idle | generation++ |
//!
//! `end` is generation-guarded so a stale `finally` from a cancelled turn
//! cannot end the query that replaced it; `force_end` bumps the generation for
//! the same reason from the cancellation side. The generation only moves on
//! `try_start` and `force_end`, never on `reserve`/`cancel_reservation`/`end`,
//! which is what makes the stale-`end` test meaningful.
//!
//! The React subscribe/snapshot pair is kept as [`QueryGuard::subscribe`] and
//! [`QueryGuard::is_active`]. `subscribe` returns a standard-channel receiver
//! rather than a callback because the Rust front end has no external-store
//! concept; every transition that legacy notifies on sends one unit, and a
//! no-op transition sends nothing.
//!
//! [`QueryGuard::dispatch_next`] is the queue-processor consumer
//! (`useQueueProcessor.ts:48-67` driving `queueProcessor.ts:50-91`): it checks
//! the guard first, reserves it before touching the queue, drains one
//! main-thread item (slash and bash commands individually, other commands as a
//! same-mode batch), and starts the generation. The caller executes the
//! returned commands and releases with [`QueryGuard::end`]. The TUI's
//! `InteractiveState.busy` flag is still its own synchronous gate; this method
//! is the seam that replaces it instead of a second busy marker.

use std::sync::{Mutex, mpsc};

use crate::command_queue::{self, PromptInputMode, PromptValue, QueuedCommand};

/// The three states legacy spells `'idle' | 'dispatching' | 'running'`
/// (`QueryGuard.ts:31`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QueryGuardStatus {
    #[default]
    Idle,
    Dispatching,
    Running,
}

/// What one [`QueryGuard::dispatch_next`] effect run did.
#[derive(Clone, Debug, PartialEq)]
pub enum QueryDispatch {
    /// The guard was active, so the effect returned before reading the queue
    /// (`useQueueProcessor.ts:53`). Nothing was reserved or dequeued.
    Busy,
    /// Nothing addressed to the main thread was queued; the reservation was
    /// released (`queueProcessor.ts:56-60` returning `processed: false`).
    Empty,
    /// The guard reserved, drained and started this batch. The caller executes
    /// `commands` and releases the guard with [`QueryGuard::end`].
    Dispatched {
        generation: u64,
        commands: Vec<QueuedCommand>,
    },
}

/// `isSlashCommand` (`queueProcessor.ts:20-31`) — the processor's private
/// sibling, which looks inside block arrays and ignores `skipSlashCommands`
/// (the manager's exported predicate differs; see `command_queue.rs:1090`).
fn is_queue_processor_slash_command(cmd: &QueuedCommand) -> bool {
    match &cmd.value {
        PromptValue::Text(value) => value.trim_start().starts_with('/'),
        PromptValue::Blocks(blocks) => blocks
            .iter()
            .find_map(|block| {
                (block.get("type").and_then(serde_json::Value::as_str) == Some("text")).then(|| {
                    block
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                })
            })
            .is_some_and(|text| text.trim_start().starts_with('/')),
    }
}

fn is_main_thread(cmd: &QueuedCommand) -> bool {
    cmd.is_main_thread()
}

/// The synchronous query-lifecycle guard.
///
/// `&mut self` on the transitions is deliberate: legacy's class mutates its own
/// fields from one thread, and the borrow checker is a stronger version of the
/// same contract than an interior-mutability cell. The subscriber list is the
/// only shared part, because `subscribe` takes `&self` the way legacy's stable
/// `subscribe` reference does.
#[derive(Debug)]
pub struct QueryGuard {
    status: QueryGuardStatus,
    generation: u64,
    listeners: Mutex<Vec<mpsc::Sender<()>>>,
}

impl Default for QueryGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryGuard {
    pub fn new() -> Self {
        Self {
            status: QueryGuardStatus::Idle,
            generation: 0,
            listeners: Mutex::new(Vec::new()),
        }
    }

    /// `subscribe` (`QueryGuard.ts:103`). Each returned receiver gets one unit
    /// per notified transition; dropping it simply removes it from the list on
    /// the next send. Legacy's signal has no replay, and neither does this.
    pub fn subscribe(&self) -> mpsc::Receiver<()> {
        let (sender, receiver) = mpsc::channel();
        self.listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(sender);
        receiver
    }

    /// `reserve()` (`QueryGuard.ts:37-44`): only an idle guard can be reserved.
    pub fn reserve(&mut self) -> bool {
        if self.status != QueryGuardStatus::Idle {
            return false;
        }
        self.status = QueryGuardStatus::Dispatching;
        self.notify();
        true
    }

    /// `cancelReservation()` (`QueryGuard.ts:50-56`): only a dispatching guard
    /// can be released, and a running query is untouched.
    pub fn cancel_reservation(&mut self) {
        if self.status != QueryGuardStatus::Dispatching {
            return;
        }
        self.status = QueryGuardStatus::Idle;
        self.notify();
    }

    /// `tryStart()` (`QueryGuard.ts:66-74`): returns the new generation, or
    /// `None` when a query is already running. Both idle and dispatching are
    /// accepted, which is how a direct user submission skips the queue path.
    pub fn try_start(&mut self) -> Option<u64> {
        if self.status == QueryGuardStatus::Running {
            return None;
        }
        self.status = QueryGuardStatus::Running;
        self.generation += 1;
        self.notify();
        Some(self.generation)
    }

    /// `end(generation)` (`QueryGuard.ts:82-88`): `true` only for the current
    /// running generation, which tells the caller to perform its cleanup. A
    /// stale `finally` sees `false` and leaves the newer query alone.
    pub fn end(&mut self, generation: u64) -> bool {
        if self.generation != generation {
            return false;
        }
        if self.status != QueryGuardStatus::Running {
            return false;
        }
        self.status = QueryGuardStatus::Idle;
        self.notify();
        true
    }

    /// `forceEnd()` (`QueryGuard.ts:96-101`): cancels whatever is in flight and
    /// bumps the generation so the cancelled query's own `end` is stale.
    pub fn force_end(&mut self) {
        if self.status == QueryGuardStatus::Idle {
            return;
        }
        self.status = QueryGuardStatus::Idle;
        self.generation += 1;
        self.notify();
    }

    /// `isActive` / `getSnapshot` (`QueryGuard.ts:107-119`): true for both
    /// dispatching and running.
    pub fn is_active(&self) -> bool {
        self.status != QueryGuardStatus::Idle
    }

    /// The synchronous consumer of `useQueueProcessor.ts:48-67` and
    /// `queueProcessor.ts:50-91`.
    ///
    /// The gate is this guard rather than a React state value, so the
    /// dispatching window is closed before the queue is read. The reservation
    /// is taken before the dequeue: a second effect run in the same window
    /// sees `is_active` and returns [`QueryDispatch::Busy`] without consuming
    /// another item. An empty (or subagent-only) queue releases it again.
    /// Slash and bash commands drain alone; every other command drains as a
    /// batch of the head's mode (`queueProcessor.ts:64-90`).
    pub fn dispatch_next(&mut self, queue: &mut Vec<QueuedCommand>) -> QueryDispatch {
        if self.is_active() {
            return QueryDispatch::Busy;
        }
        if !self.reserve() {
            return QueryDispatch::Busy;
        }
        let main_thread: &dyn Fn(&QueuedCommand) -> bool = &is_main_thread;
        let Some(next) = command_queue::peek(queue, Some(main_thread)) else {
            self.cancel_reservation();
            return QueryDispatch::Empty;
        };
        let commands =
            if is_queue_processor_slash_command(next) || next.mode == PromptInputMode::Bash {
                let (command, _) = command_queue::dequeue(queue, Some(main_thread));
                command.into_iter().collect()
            } else {
                let target_mode = next.mode;
                let (commands, _) = command_queue::dequeue_all_matching(queue, &|cmd| {
                    cmd.is_main_thread()
                        && !is_queue_processor_slash_command(cmd)
                        && cmd.mode == target_mode
                });
                commands
            };
        if commands.is_empty() {
            self.cancel_reservation();
            return QueryDispatch::Empty;
        }
        match self.try_start() {
            Some(generation) => QueryDispatch::Dispatched {
                generation,
                commands,
            },
            None => {
                self.cancel_reservation();
                QueryDispatch::Busy
            }
        }
    }

    /// `generation` (`QueryGuard.ts:111-113`).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The current state, for callers that need to distinguish the two active
    /// states (legacy only exposes `isActive`; the enum is the port's way of
    /// keeping the table above checkable).
    pub fn status(&self) -> QueryGuardStatus {
        self.status
    }

    fn notify(&self) {
        let mut listeners = self
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A dropped receiver is not an error: legacy's signal also keeps its
        // subscriber list stable across unmounts until the emitter runs.
        listeners.retain(|sender| sender.send(()).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notifications(receiver: &mpsc::Receiver<()>) -> usize {
        let mut count = 0;
        while receiver.try_recv().is_ok() {
            count += 1;
        }
        count
    }

    fn queue(entries: &[(&str, PromptInputMode)]) -> Vec<QueuedCommand> {
        let mut queue = Vec::new();
        for (value, mode) in entries {
            command_queue::enqueue(
                &mut queue,
                QueuedCommand {
                    mode: *mode,
                    ..QueuedCommand::prompt(value)
                },
            );
        }
        queue
    }

    fn texts(commands: &[QueuedCommand]) -> Vec<String> {
        commands
            .iter()
            .map(|cmd| cmd.value.extract_text())
            .collect()
    }

    #[test]
    fn reserve_moves_idle_to_dispatching_and_rejects_every_second_reservation() {
        // `QueryGuard.ts:37-44`: only an idle guard can be reserved, and
        // `isActive` is already true during the async dispatch gap.
        let mut guard = QueryGuard::new();
        let changes = guard.subscribe();
        assert!(!guard.is_active());
        assert_eq!(guard.status(), QueryGuardStatus::Idle);

        assert!(guard.reserve());
        assert!(guard.is_active());
        assert_eq!(guard.status(), QueryGuardStatus::Dispatching);
        assert_eq!(
            guard.generation(),
            0,
            "reserve never advances the generation"
        );
        assert_eq!(notifications(&changes), 1);

        assert!(!guard.reserve(), "a second reserve must be refused");
        assert_eq!(guard.status(), QueryGuardStatus::Dispatching);
        assert_eq!(notifications(&changes), 0, "a refused reserve is silent");
    }

    #[test]
    fn cancel_reservation_only_releases_a_dispatching_guard() {
        // `QueryGuard.ts:50-56`: dispatching -> idle; running and idle are
        // both untouched, and only the real transition notifies.
        let mut guard = QueryGuard::new();
        let changes = guard.subscribe();

        guard.cancel_reservation();
        assert_eq!(guard.status(), QueryGuardStatus::Idle);
        assert_eq!(notifications(&changes), 0);

        assert!(guard.reserve());
        let _ = notifications(&changes);
        guard.cancel_reservation();
        assert_eq!(guard.status(), QueryGuardStatus::Idle);
        assert!(!guard.is_active());
        assert_eq!(notifications(&changes), 1);

        // A running query cannot be cancelled by the reservation release.
        let generation = guard.try_start().expect("idle accepts a start");
        let _ = notifications(&changes);
        guard.cancel_reservation();
        assert_eq!(guard.status(), QueryGuardStatus::Running);
        assert_eq!(guard.generation(), generation);
        assert_eq!(notifications(&changes), 0);
    }

    #[test]
    fn try_start_accepts_idle_and_dispatching_but_not_running() {
        // `QueryGuard.ts:66-74`: the direct-submit path (idle -> running) and
        // the queued path (dispatching -> running) both work; a concurrent
        // start returns null without moving anything.
        let mut guard = QueryGuard::new();
        let changes = guard.subscribe();

        assert_eq!(guard.try_start(), Some(1));
        assert_eq!(guard.status(), QueryGuardStatus::Running);
        assert_eq!(guard.generation(), 1);
        assert_eq!(notifications(&changes), 1);

        assert_eq!(guard.try_start(), None);
        assert_eq!(guard.generation(), 1);
        assert_eq!(notifications(&changes), 0);

        // The queued path reaches the same state from dispatching.
        assert!(guard.end(1));
        let _ = notifications(&changes);
        assert!(guard.reserve());
        let _ = notifications(&changes);
        assert_eq!(guard.try_start(), Some(2));
        assert_eq!(guard.status(), QueryGuardStatus::Running);
        assert_eq!(notifications(&changes), 1);
    }

    #[test]
    fn end_is_generation_guarded_and_only_ends_a_running_query() {
        // `QueryGuard.ts:82-88`: a stale finally (older generation) must not end
        // the current query, and `end` on an idle/dispatching guard is false.
        let mut guard = QueryGuard::new();
        let first = guard.try_start().expect("first start");
        assert!(guard.end(first));
        assert_eq!(guard.status(), QueryGuardStatus::Idle);
        assert!(!guard.end(first), "the same generation cannot end twice");

        // A cancelled query's stale finally: force_end bumps the generation, so
        // the old id no longer matches the running query.
        let second = guard.try_start().expect("second start");
        guard.force_end();
        let third = guard.try_start().expect("third start");
        assert!(
            !guard.end(second),
            "a stale generation must not end the new query"
        );
        assert_eq!(guard.status(), QueryGuardStatus::Running);
        assert!(guard.end(third));
        assert_eq!(guard.status(), QueryGuardStatus::Idle);
    }

    #[test]
    fn force_end_cancels_dispatching_or_running_and_bumps_the_generation() {
        // `QueryGuard.ts:96-101`: idle is a silent no-op; either active state
        // returns to idle and increments, so the cancelled promise's finally
        // sees a mismatch.
        let mut guard = QueryGuard::new();
        let changes = guard.subscribe();

        guard.force_end();
        assert_eq!(guard.status(), QueryGuardStatus::Idle);
        assert_eq!(guard.generation(), 0);
        assert_eq!(notifications(&changes), 0);

        assert!(guard.reserve());
        let _ = notifications(&changes);
        guard.force_end();
        assert_eq!(guard.status(), QueryGuardStatus::Idle);
        assert_eq!(guard.generation(), 1);
        assert_eq!(notifications(&changes), 1);

        let started = guard.try_start().expect("start after a forced reservation");
        let _ = notifications(&changes);
        guard.force_end();
        assert_eq!(guard.status(), QueryGuardStatus::Idle);
        assert_eq!(guard.generation(), started + 1);
        assert_eq!(notifications(&changes), 1);
    }

    #[test]
    fn subscribers_see_every_notified_transition_and_survive_a_dropped_peer() {
        // `QueryGuard.ts:44/:56/:74/:88/:101` all call `_notify`; no-op
        // transitions do not. A dropped receiver is pruned without breaking the
        // ones still listening.
        let mut guard = QueryGuard::new();
        let first = guard.subscribe();
        let second = guard.subscribe();
        drop(first);

        // Six real transitions, so six emissions (`QueryGuard.ts:41`:reserve,
        // `:52`:cancelReservation, `:65`:tryStart, `:78`:end, a second
        // `:41`:reserve, `:92`:forceEnd). Nothing here is a no-op, so a count
        // below six would mean a transition stopped notifying its subscribers.
        assert!(guard.reserve());
        guard.cancel_reservation();
        let generation = guard.try_start().expect("start");
        assert!(guard.end(generation));
        assert!(guard.reserve());
        guard.force_end();

        assert_eq!(notifications(&second), 6);
    }

    #[test]
    fn dispatch_next_is_the_busy_gate_for_queued_input() {
        // `useQueueProcessor.ts:53`: the effect returns while the guard is
        // active, and the reservation taken by the first dispatch is what
        // makes an immediate second run see that state. The queued prompt
        // behind it stays for the next turn.
        let mut guard = QueryGuard::new();
        let mut pending = queue(&[("first", PromptInputMode::Prompt)]);

        let QueryDispatch::Dispatched {
            generation,
            commands,
        } = guard.dispatch_next(&mut pending)
        else {
            panic!("an idle guard with one prompt must dispatch");
        };
        assert_eq!(texts(&commands), ["first"]);
        assert!(guard.is_active());
        assert_eq!(guard.status(), QueryGuardStatus::Running);
        assert!(pending.is_empty());

        command_queue::enqueue(&mut pending, QueuedCommand::prompt("second"));
        assert_eq!(guard.dispatch_next(&mut pending), QueryDispatch::Busy);
        assert_eq!(texts(&pending), ["second"], "a busy guard consumes nothing");

        assert!(guard.end(generation));
        assert!(!guard.is_active());
        let QueryDispatch::Dispatched {
            generation,
            commands,
        } = guard.dispatch_next(&mut pending)
        else {
            panic!("the released guard must dispatch the next prompt");
        };
        assert_eq!(texts(&commands), ["second"]);
        assert_eq!(generation, 2);
    }

    #[test]
    fn dispatch_next_batches_prompts_but_keeps_slash_and_bash_alone() {
        // `queueProcessor.ts:64-90`: slash and bash commands go one at a time;
        // other commands drain every main-thread item of the head's mode.
        let mut guard = QueryGuard::new();
        let mut pending = queue(&[
            ("alpha", PromptInputMode::Prompt),
            ("beta", PromptInputMode::Prompt),
            ("/compact", PromptInputMode::Prompt),
            ("!dir", PromptInputMode::Bash),
        ]);

        let QueryDispatch::Dispatched {
            generation,
            commands,
        } = guard.dispatch_next(&mut pending)
        else {
            panic!("the first prompt batch must dispatch");
        };
        assert_eq!(texts(&commands), ["alpha", "beta"]);
        assert!(guard.end(generation));

        let QueryDispatch::Dispatched {
            generation,
            commands,
        } = guard.dispatch_next(&mut pending)
        else {
            panic!("the slash command must dispatch");
        };
        assert_eq!(texts(&commands), ["/compact"]);
        assert!(guard.end(generation));

        let QueryDispatch::Dispatched { commands, .. } = guard.dispatch_next(&mut pending) else {
            panic!("the bash command must dispatch");
        };
        assert_eq!(texts(&commands), ["!dir"]);
        assert!(pending.is_empty());
    }

    #[test]
    fn dispatch_next_releases_the_reservation_when_nothing_is_ready() {
        // `queueProcessor.ts:56-60`: no main-thread item means `processed:
        // false`; the reservation must not leak, and a subagent notification
        // stays queued rather than being mis-drained as the head.
        let mut guard = QueryGuard::new();
        let mut pending = Vec::new();
        assert_eq!(guard.dispatch_next(&mut pending), QueryDispatch::Empty);
        assert!(!guard.is_active());
        assert_eq!(guard.status(), QueryGuardStatus::Idle);
        assert_eq!(guard.generation(), 0);

        let notification = QueuedCommand {
            mode: PromptInputMode::TaskNotification,
            agent_id: Some("subagent".to_string()),
            ..QueuedCommand::prompt("task done")
        };
        command_queue::enqueue(&mut pending, notification);
        assert_eq!(guard.dispatch_next(&mut pending), QueryDispatch::Empty);
        assert!(!guard.is_active());
        assert_eq!(pending.len(), 1, "a subagent item is not main-thread work");
    }

    #[test]
    fn a_forced_end_makes_the_dispatched_generation_stale() {
        // `REPL.tsx:2150` cancels through `forceEnd`; the dispatched turn's
        // own `end` then sees a mismatch and must not release the successor.
        let mut guard = QueryGuard::new();
        let mut pending = queue(&[("cancelled", PromptInputMode::Prompt)]);
        let QueryDispatch::Dispatched { generation, .. } = guard.dispatch_next(&mut pending) else {
            panic!("the cancelled turn must have started");
        };
        assert_eq!(generation, 1);

        guard.force_end();
        assert!(!guard.is_active());
        command_queue::enqueue(&mut pending, QueuedCommand::prompt("successor"));
        let QueryDispatch::Dispatched {
            generation: successor,
            commands,
        } = guard.dispatch_next(&mut pending)
        else {
            panic!("the successor must dispatch");
        };
        assert_eq!(texts(&commands), ["successor"]);
        assert_eq!(successor, 3);

        assert!(
            !guard.end(generation),
            "the cancelled turn's finally is stale"
        );
        assert!(guard.is_active());
        assert!(guard.end(successor));
        assert!(!guard.is_active());
    }
}
