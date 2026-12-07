//! Crate-wide WARN-event capture for this crate's `tracing` tests.
//!
//! **Why one shared, process-global subscriber rather than a
//! `with_default` per test.** A callsite caches one `Interest` for the whole
//! process. A scoped `with_default` capture can lose a race against another
//! test thread. This is the cause (SMA-904), from `tracing` 0.1.44 and
//! `tracing-core` 0.1.36:
//!
//! - Before any `Dispatch` exists, the global max level is `OFF`
//!   (`tracing-core/src/metadata.rs:245`). A `warn!` then does not register
//!   its callsite. So an unsubscribed first hit is not the cause.
//! - `with_default` calls `Dispatch::new`. That call registers the dispatcher
//!   and rebuilds the interest of every registered callsite
//!   (`tracing-core/src/dispatcher.rs:472-481`). It also raises the max level.
//! - The failure window is after that call and before the capture test
//!   reaches its own `warn!`. A sibling test on another thread can reach the
//!   callsite for the first time in this window. Only one dispatcher is live,
//!   so the registration uses the `JustOne` rebuilder. It asks the default
//!   dispatcher of the *sibling's* thread
//!   (`tracing-core/src/callsite.rs:316-320`, `544-566`). That default is the
//!   no-op dispatcher, so the callsite caches `Interest::never()`. The
//!   capture test then skips its `warn!`.
//! - In this crate the sibling is
//!   `native_text_then_blank_anchor_gives_no_braces`. It reaches the same
//!   anchor `warn!` as the capture tests.
//!
//! This failed one time on the `test (windows-latest, stable)` leg (CI run
//! 47665282683). The captured log was empty.
//!
//! The fix is to install the capture as the process-wide default before any
//! assertion runs, and to never remove it. Then every callsite registers
//! against a subscriber that enables WARN, and the cache stays correct.
//!
//! **Why `start` rebuilds the interest cache on every call.** A sibling can
//! register a callsite between the max-level raise and the global install. It
//! then reads the no-op default and caches `never`. `start()` rebuilds the
//! interest cache on every call. After the install, the default dispatcher of
//! every thread is the capture, so each rebuild computes the correct interest
//! from any thread. This repairs a callsite that a thread stored as `never`
//! from a computation made before the install. A test can still lose its own
//! events only if such a stale store lands between its own rebuild and its own
//! `warn!`. That can happen at most at the start of the process, and the next
//! `start()` repairs it.
//!
//! This is not the rejected SMA-619 approach. That approach rebuilt the cache
//! while each test used a scoped (thread-local) subscriber. A rebuild on
//! another thread could then compute `never` again. Here the subscriber is
//! global, so a rebuild cannot compute `never` for an enabled level.
//! This copy is different from the openai and litellm copies, which have
//! neither the rebuild nor the dispatcher assertion.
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
    /// WARN-or-above events recorded on *this* thread, as
    /// `(target, rendered fields)`.
    static CAPTURED: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

/// Renders every field of one event as `name=value;`.
struct FieldSink(String);

impl Visit for FieldSink {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{}={:?};", field.name(), value);
    }
}

/// Records every WARN-or-above event into the emitting thread's buffer.
///
/// Filtering in `enabled` rather than in `on_event` keeps unrelated
/// `debug!`/`trace!`/`info!` calls on the exercised code paths out of the
/// capture entirely.
struct WarnCapture;

impl<S: tracing::Subscriber + for<'l> LookupSpan<'l>> Layer<S> for WarnCapture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let mut sink = FieldSink(String::new());
        event.record(&mut sink);
        let target = event.metadata().target().to_owned();
        // The buffer is gone while the thread shuts down. Ignore that error.
        let _ = CAPTURED.try_with(|c| c.borrow_mut().push((target, sink.0)));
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
    CAPTURED.with(|c| c.borrow().clone())
}
