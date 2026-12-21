//! Poll a stream for an item that is ready at once.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use futures_core::Stream;

/// The most self-woken `Pending` polls that `poll_ready_now` accepts in a row.
pub(crate) const MAX_SELF_WAKES: usize = 1024;

/// The result of one `poll_ready_now` call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReadyNow<T> {
    /// The stream had an item ready.
    Item(T),
    /// The stream ended.
    Ended,
    /// The stream has no item ready now.
    NotReady,
}

/// A waker that only records that a wake happened.
struct FlagWaker(AtomicBool);

impl Wake for FlagWaker {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Poll `stream` for an item that is ready at once.
///
/// A combined stream such as `select_all` wakes itself and returns `Pending`
/// while other items are still ready. This function polls again after such a
/// self-wake, up to `MAX_SELF_WAKES` times in a row. A `Pending` poll with no
/// wake gives `NotReady`.
///
/// The waker does not forward to any outer waker. The caller must stop polling
/// the stream after its drain, because no wake of this stream reaches the caller.
pub(crate) fn poll_ready_now<S: Stream + Unpin + ?Sized>(stream: &mut S) -> ReadyNow<S::Item> {
    let flag = Arc::new(FlagWaker(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&flag));
    let mut cx = Context::from_waker(&waker);
    let mut self_wakes = 0usize;
    loop {
        flag.0.store(false, Ordering::SeqCst);
        match Pin::new(&mut *stream).poll_next(&mut cx) {
            Poll::Ready(Some(item)) => return ReadyNow::Item(item),
            Poll::Ready(None) => return ReadyNow::Ended,
            Poll::Pending => {
                if flag.0.load(Ordering::SeqCst) && self_wakes < MAX_SELF_WAKES {
                    self_wakes += 1;
                } else {
                    return ReadyNow::NotReady;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream::{self, StreamExt};

    #[test]
    fn select_all_of_three_ready_streams_gives_every_event() {
        let streams = (0..3usize).map(|i| stream::iter(0..4u8).map(move |n| (i, n)).boxed());
        let mut all = stream::select_all(streams);
        let mut count = 0;
        loop {
            match poll_ready_now(&mut all) {
                ReadyNow::Item(_) => count += 1,
                ReadyNow::Ended => break,
                ReadyNow::NotReady => panic!("stopped early after {count} items"),
            }
        }
        assert_eq!(count, 12);
    }

    #[test]
    fn pending_stream_is_not_ready() {
        let mut s = stream::pending::<u8>();
        assert_eq!(poll_ready_now(&mut s), ReadyNow::NotReady);
    }

    #[test]
    fn ended_stream_is_ended() {
        let mut s = stream::empty::<u8>();
        assert_eq!(poll_ready_now(&mut s), ReadyNow::Ended);
    }

    struct SelfWaking {
        polls: usize,
    }

    impl Stream for SelfWaking {
        type Item = u8;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<u8>> {
            self.polls += 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }

    #[test]
    fn always_self_waking_stream_stops_after_the_bound() {
        let mut s = SelfWaking { polls: 0 };
        assert_eq!(poll_ready_now(&mut s), ReadyNow::NotReady);
        assert_eq!(s.polls, MAX_SELF_WAKES + 1);
    }
}
