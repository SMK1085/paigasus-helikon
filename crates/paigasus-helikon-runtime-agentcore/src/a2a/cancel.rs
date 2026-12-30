//! [`CancelRegistry`] — maps a live A2A task id to the run that drives it.
//!
//! `tasks/cancel` needs a way to reach an in-flight run from a task id. A live stream
//! needs to know when that run ends. An entry is registered when a run is spawned. The
//! detached task that owns the run holds a [`RemoveOnDrop`] guard. The guard removes the
//! entry when the task ends, also after a panic, so the map cannot outlive its runs.
//!
//! Two runs can use one task id. The entry then belongs to the newer run. Each run has a
//! [`RunId`], and the guard of the older run does not remove the newer entry.
//!
//! A cancel keeps the entry. The run is still active then: it writes the last events of
//! the task, and a client can call `tasks/resubscribe` before the run ends.
//!
//! A task present in the store but absent here has no live run in *this* container —
//! with a durable [`TaskStore`](crate::TaskStore) that means another microVM ran it, and
//! `tasks/cancel` answers `-32002` rather than pretending to have cancelled anything.

use std::{
    collections::{hash_map::Entry, HashMap},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use paigasus_helikon_core::CancellationToken;

/// The live runs, keyed by A2A task id.
#[derive(Default)]
pub(crate) struct CancelRegistry {
    inner: Mutex<HashMap<String, Run>>,
    /// The number of registered runs. It gives the next [`RunId`].
    runs: AtomicU64,
}

/// The identity of one registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunId(u64);

/// One live run.
struct Run {
    /// The registration that made this entry.
    id: RunId,
    /// Cancels the run.
    token: CancellationToken,
    /// Fires when the driver of the run ends.
    ended: CancellationToken,
    /// `true` after the first cancel.
    cancelled: bool,
}

impl CancelRegistry {
    /// Record the token driving `task_id`'s run.
    ///
    /// A second run for the same id replaces the first one. The first run can no
    /// longer be reached, so its `ended` token fires.
    pub(crate) fn register(&self, task_id: String, token: CancellationToken) -> RunId {
        let id = RunId(self.runs.fetch_add(1, Ordering::Relaxed));
        let run = Run {
            id,
            token,
            ended: CancellationToken::new(),
            cancelled: false,
        };
        let replaced = self.lock().insert(task_id, run);
        if let Some(replaced) = replaced {
            replaced.ended.cancel();
        }
        id
    }

    /// Fire the token for `task_id`. Return `true` for the first cancel of a live run.
    ///
    /// `false` means there is no live run here to cancel — the caller must report that
    /// rather than claiming a cancellation that never happened. A run that already has
    /// a cancel gives `false` too.
    pub(crate) fn cancel(&self, task_id: &str) -> bool {
        let token = match self.lock().get_mut(task_id) {
            Some(run) if !run.cancelled => {
                run.cancelled = true;
                run.token.clone()
            }
            _ => return false,
        };
        token.cancel();
        true
    }

    /// A token that fires when the driver of `task_id` ends. `None` when no driver of
    /// this task is live here.
    pub(crate) fn ended(&self, task_id: &str) -> Option<CancellationToken> {
        self.lock().get(task_id).map(|run| run.ended.clone())
    }

    /// `true` when the entry of `task_id` belongs to a run other than `run`. That run
    /// is newer. No entry gives `false`.
    pub(crate) fn is_replaced(&self, task_id: &str, run: RunId) -> bool {
        self.lock()
            .get(task_id)
            .is_some_and(|entry| entry.id != run)
    }

    /// A guard that removes the entry of `run` when it drops.
    pub(crate) fn remove_on_drop(self: &Arc<Self>, task_id: String, run: RunId) -> RemoveOnDrop {
        RemoveOnDrop {
            cancels: Arc::clone(self),
            task_id,
            run,
        }
    }

    /// Drop the entry of `run` and fire its `ended` token. The entry of a newer run
    /// for `task_id` stays.
    pub(crate) fn remove(&self, task_id: &str, run: RunId) {
        let removed = match self.lock().entry(task_id.to_owned()) {
            Entry::Occupied(entry) if entry.get().id == run => Some(entry.remove()),
            _ => None,
        };
        if let Some(run) = removed {
            run.ended.cancel();
        }
    }

    /// Lock the map, recovering from poisoning.
    ///
    /// A panicking run must not wedge every later cancel: the map is a plain lookup with
    /// no invariant spanning entries, so the data behind a poisoned lock is still sound.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Run>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Removes the entry of a run when it drops. A driver that panics drops it too.
pub(crate) struct RemoveOnDrop {
    cancels: Arc<CancelRegistry>,
    task_id: String,
    run: RunId,
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        self.cancels.remove(&self.task_id, self.run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_a_registered_task_fires_its_token() {
        let reg = CancelRegistry::default();
        let token = CancellationToken::new();
        reg.register("t1".to_owned(), token.clone());
        assert!(reg.cancel("t1"));
        assert!(token.is_cancelled());
    }

    #[test]
    fn cancelling_an_unregistered_task_reports_false() {
        let reg = CancelRegistry::default();
        assert!(
            !reg.cancel("nope"),
            "no live run means nothing was cancelled"
        );
    }

    #[test]
    fn removed_tasks_are_no_longer_cancellable() {
        let reg = CancelRegistry::default();
        let run = reg.register("t1".to_owned(), CancellationToken::new());
        reg.remove("t1", run);
        assert!(!reg.cancel("t1"));
    }

    #[test]
    fn ended_fires_on_remove() {
        let reg = CancelRegistry::default();
        assert!(reg.ended("t1").is_none(), "no run, no token");
        let run = reg.register("t1".to_owned(), CancellationToken::new());
        let ended = reg.ended("t1").expect("a live run");
        assert!(!ended.is_cancelled());
        reg.remove("t1", run);
        assert!(ended.is_cancelled());
        assert!(reg.ended("t1").is_none());
    }

    #[test]
    fn ended_is_there_after_a_cancel() {
        let reg = CancelRegistry::default();
        let run = reg.register("t1".to_owned(), CancellationToken::new());
        assert!(reg.cancel("t1"));
        let ended = reg.ended("t1").expect("the driver is still live");
        assert!(!ended.is_cancelled(), "a cancel does not end the driver");
        reg.remove("t1", run);
        assert!(ended.is_cancelled());
    }

    #[test]
    fn a_second_cancel_reports_false() {
        let reg = CancelRegistry::default();
        reg.register("t1".to_owned(), CancellationToken::new());
        assert!(reg.cancel("t1"));
        assert!(!reg.cancel("t1"));
    }

    #[test]
    fn a_new_register_for_one_id_fires_the_old_ended() {
        let reg = CancelRegistry::default();
        reg.register("t1".to_owned(), CancellationToken::new());
        let old = reg.ended("t1").expect("a live run");
        reg.register("t1".to_owned(), CancellationToken::new());
        assert!(old.is_cancelled());
        assert!(!reg.ended("t1").expect("a live run").is_cancelled());
    }

    #[test]
    fn the_guard_of_a_replaced_run_keeps_the_new_entry() {
        let reg = Arc::new(CancelRegistry::default());
        let first = reg.register("t1".to_owned(), CancellationToken::new());
        let first = reg.remove_on_drop("t1".to_owned(), first);
        let token = CancellationToken::new();
        let second = reg.register("t1".to_owned(), token.clone());
        let ended = reg.ended("t1").expect("a live run");

        assert!(!reg.is_replaced("t1", second));

        drop(first);
        assert!(!ended.is_cancelled(), "the second run is still live");
        assert!(reg.cancel("t1"), "the second run can be cancelled");
        assert!(token.is_cancelled());

        drop(reg.remove_on_drop("t1".to_owned(), second));
        assert!(ended.is_cancelled());
        assert!(reg.ended("t1").is_none());
    }

    #[test]
    fn only_a_newer_live_run_replaces_a_run() {
        let reg = CancelRegistry::default();
        let first = reg.register("t1".to_owned(), CancellationToken::new());
        assert!(!reg.is_replaced("t1", first), "the entry is its own");
        let second = reg.register("t1".to_owned(), CancellationToken::new());
        assert!(reg.is_replaced("t1", first));
        reg.remove("t1", second);
        assert!(!reg.is_replaced("t1", first), "no entry");
    }
}
