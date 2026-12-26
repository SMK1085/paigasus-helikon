//! Crate-wide event capture for this crate's `tracing` tests.
//!
//! The capture records DEBUG and above. [`captured`] and [`targets`] return
//! only WARN and above, so a new `debug!` line cannot change a test that
//! counts warnings. [`captured_with_debug`] also returns DEBUG events, for
//! the tests that prove no log line holds a payload (SMA-893).
//!
//! **Why one shared, process-global subscriber rather than a
//! `with_default` per test.** A callsite caches one `Interest` for the whole
//! process. A scoped `with_default` capture can lose a race against another
//! test thread. This is the cause, from `tracing` 0.1.44 and `tracing-core`
//! 0.1.36. The full mechanism is in `docs/runbooks/tracing-test-capture.md`.
//!
//! - Before any `Dispatch` exists, the global max level is `OFF`
//!   (`tracing-core/src/metadata.rs:245`). A `warn!` then does not register
//!   its callsite. In that state, an unsubscribed first hit is not the cause.
//! - The first hit after that registers the callsite and computes its
//!   interest. If at most one dispatcher was live at the last
//!   `Dispatch::new`, the `JustOne` rebuilder asks the default dispatcher of
//!   the *calling* thread (`tracing-core/src/callsite.rs:544-549`,
//!   `561-566`). Otherwise the rebuilder asks every live registered
//!   dispatcher, and gives `never` if none is live (`callsite.rs:496-505`).
//! - So the callsite caches `Interest::never()` if the calling thread's own
//!   default is the no-op dispatcher under `JustOne`. The macro then skips
//!   the event on every thread.
//! - `Dispatch::new` rebuilds the interest of every registered callsite
//!   against every live dispatcher (`tracing-core/src/dispatcher.rs:472-481`,
//!   `callsite.rs:484-488`). This repairs an old `never`. Each rebuild also
//!   sets the max level from the dispatchers that it asks
//!   (`callsite.rs:407-421`). Dropping a dispatcher does not change it.
//! - The failure window for a scoped capture: the capture is the only live
//!   dispatcher, and a sibling test with no subscriber reaches the callsite
//!   for the first time. The sibling caches `never`, and the capture test
//!   then skips its own `warn!`.
//!
//! In this crate the capture test is
//! `withheld_upgrade_warn::a_withheld_upgrade_warns_once_naming_the_discarded_id`
//! (SMA-619). Its sibling is
//! `a_real_id_does_not_replace_a_blank_one_after_the_index_emitted`. It
//! reaches the same withheld-upgrade `warn!` with no capture. This copy never
//! failed under measurement. Its litellm twin failed 52 times in 200 runs of
//! that crate's lib suite and turned `test (macos-latest, stable)` red in CI.
//! Fewer tests reach this callsite with no capture here, so the capture test
//! wins the race more often. It is the same race.
//!
//! The fix is to install the capture as the process-wide default before any
//! assertion runs, and to never remove it. Then every callsite registers
//! against a subscriber that enables DEBUG, and the cache stays correct
//! after the install.
//!
//! **Why `start` rebuilds the interest cache on every call.**
//! `set_global_default` calls `Dispatch::new` before it stores the global
//! (`tracing/src/subscriber.rs:42`, `tracing-core/src/dispatcher.rs:299-327`).
//! A sibling can register a callsite between the two. It then reads the
//! no-op default and caches `never`. `start()` rebuilds the interest cache on
//! every call. After the install, the default dispatcher of every thread is
//! the capture, so each rebuild computes the correct interest from any
//! thread. This repairs a callsite that a thread stored as `never` from a
//! computation made before the install. A test can still lose its own events
//! only if such a stale store lands between its own rebuild and its own
//! `warn!`. That can happen at most at the start of the process, and the next
//! `start()` repairs it.
//!
//! This is not the rejected SMA-619 approach. That approach rebuilt the cache
//! while each test used a scoped (thread-local) subscriber, and it only
//! reduced the litellm failures from 52 to 35 in 200 runs. With a scoped
//! capture, a rebuild does not close the window. A sibling with no capture can
//! register the callsite, or store a stale `never`, after the rebuild and
//! before the capture test's `warn!`. A rebuild on a thread with no capture
//! also writes `never`. Here the subscriber is global, so a rebuild from a normal test thread cannot compute `never` for
//! an enabled level. Two exceptions remain: a caller whose scoped default is
//! `Dispatch::none()`, and a re-entrant caller
//! (`tracing-core/src/dispatcher.rs:389-397`). No test in this crate does
//! either.
//!
//! **Why only one global per crate.** A process has one global default. A
//! second `set_global_default` fails, and its test then asserts against an
//! empty buffer. Every tracing test in this crate goes through [`start`].
//!
//! **The same-thread rule.** The buffer is thread-local. A test must emit the
//! events it asserts on its own thread. Events from a spawned thread are not
//! in the test's buffer. An async test must use the default current-thread
//! `#[tokio::test]`.
//!
//! **The dispatcher assertion.** [`start`] asserts that the capture is the
//! active dispatcher on the calling thread. If another global default was
//! installed first, every capture test fails. This includes a negative test,
//! which would otherwise pass against an empty buffer.

use std::cell::RefCell;
use std::sync::Once;

use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, Layered, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::Registry;

thread_local! {
    /// DEBUG-or-above events recorded on *this* thread, as
    /// `(level, target, rendered fields)`.
    static CAPTURED: RefCell<Vec<(tracing::Level, String, String)>> = const { RefCell::new(Vec::new()) };
}

/// Renders every field of one event as `name=value;`.
struct FieldSink(String);

impl Visit for FieldSink {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{}={:?};", field.name(), value);
    }
}

/// Records every DEBUG-or-above event into the emitting thread's buffer.
///
/// TRACE stays out in `enabled`. INFO and DEBUG events are recorded, but
/// [`captured`] and [`targets`] drop them, so a routine unrelated log
/// addition cannot make a test that counts warnings fail.
struct WarnCapture;

impl<S: tracing::Subscriber + for<'l> LookupSpan<'l>> Layer<S> for WarnCapture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        *metadata.level() <= tracing::Level::DEBUG
    }

    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let mut sink = FieldSink(String::new());
        event.record(&mut sink);
        let level = *event.metadata().level();
        let target = event.metadata().target().to_owned();
        // The buffer is gone while the thread shuts down. Ignore that error.
        let _ = CAPTURED.try_with(|c| c.borrow_mut().push((level, target, sink.0)));
    }
}

static INSTALL: Once = Once::new();

/// Install the capture (once per test binary) and clear this thread's buffer.
///
/// Call at the top of every test that asserts on captured events.
///
/// # Panics
///
/// Panics if the capture is not the active subscriber on this thread. That
/// happens when another global default was installed first.
pub(crate) fn start() {
    INSTALL.call_once(|| {
        let _ = tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(WarnCapture),
        );
    });
    tracing::callsite::rebuild_interest_cache();
    assert!(
        tracing::dispatcher::get_default(|d| d.is::<Layered<WarnCapture, Registry>>()),
        "test_tracing: the capture is not the active subscriber; another global default was installed first",
    );
    CAPTURED.with(|c| c.borrow_mut().clear());
}

/// `(target, rendered fields)` for every WARN-or-above event on this thread
/// since [`start`].
pub(crate) fn captured() -> Vec<(String, String)> {
    CAPTURED.with(|c| {
        c.borrow()
            .iter()
            .filter(|(l, _, _)| *l <= tracing::Level::WARN)
            .map(|(_, t, f)| (t.clone(), f.clone()))
            .collect()
    })
}

/// `(target, rendered fields)` for every DEBUG-or-above event on this thread
/// since [`start`].
pub(crate) fn captured_with_debug() -> Vec<(String, String)> {
    CAPTURED.with(|c| {
        c.borrow()
            .iter()
            .map(|(_, t, f)| (t.clone(), f.clone()))
            .collect()
    })
}

/// `(target, rendered fields)` for every INFO event, and only INFO, on this
/// thread since [`start`].
pub(crate) fn captured_info() -> Vec<(String, String)> {
    CAPTURED.with(|c| {
        c.borrow()
            .iter()
            .filter(|(l, _, _)| *l == tracing::Level::INFO)
            .map(|(_, t, f)| (t.clone(), f.clone()))
            .collect()
    })
}

/// Just the targets of [`captured`], in emission order.
pub(crate) fn targets() -> Vec<String> {
    captured().into_iter().map(|(t, _)| t).collect()
}
