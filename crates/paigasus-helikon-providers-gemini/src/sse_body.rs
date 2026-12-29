//! The only way from a response body to the SSE parser (RUSTSEC-2026-0733).
//!
//! `eventsource-stream` 0.2.3 panics when the first text that it reads starts
//! with a byte order mark. [`sse_events`] guards the parser against this. Do
//! not call `.eventsource()` in another place.
//!
//! The Anthropic, Gemini, LiteLLM and OpenAI provider crates each hold a copy
//! of this file, because a shared item would be public API. The test
//! `tests/provider-stream-conformance/tests/byte_order_mark.rs` fails when the
//! copies differ, and it tests the behaviour.

use std::pin::Pin;
use std::task::{ready, Context, Poll};

use eventsource_stream::{EventStream, Eventsource};
use futures_core::Stream;

const BYTE_ORDER_MARK: &[u8] = b"\xEF\xBB\xBF";

/// Parse a response body as server-sent events. One leading byte order mark
/// is removed, as the event stream format says.
pub(crate) fn sse_events<S, B, E>(body: S) -> EventStream<GuardedBody<S>>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    GuardedBody {
        body,
        state: State::Start,
    }
    .eventsource()
}

/// A response body that is safe for the parser.
///
/// The first chunk is a line feed that is not from the body. An empty line
/// before the first field has no effect on the events. The parser examines
/// only its first text for a mark, so it never examines the bytes of the body.
/// Without this chunk, a body that starts with two marks would still panic.
pub(crate) struct GuardedBody<S> {
    body: S,
    state: State,
}

enum State {
    /// The line feed is not sent.
    Start,
    /// The bytes of the body until now, which can be the start of a mark.
    Head(Vec<u8>),
    /// The start of the body is sent.
    Rest,
    /// The body ended.
    End,
}

impl<S, B, E> Stream for GuardedBody<S>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    type Item = Result<Vec<u8>, E>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            match &mut this.state {
                State::Start => {
                    this.state = State::Head(Vec::new());
                    return Poll::Ready(Some(Ok(b"\n".to_vec())));
                }
                State::Head(head) => match ready!(Pin::new(&mut this.body).poll_next(cx)) {
                    Some(Ok(chunk)) => {
                        head.extend_from_slice(chunk.as_ref());
                        if head.len() < BYTE_ORDER_MARK.len() && BYTE_ORDER_MARK.starts_with(head) {
                            continue;
                        }
                        let mut head = std::mem::take(head);
                        if head.starts_with(BYTE_ORDER_MARK) {
                            head.drain(..BYTE_ORDER_MARK.len());
                        }
                        this.state = State::Rest;
                        return Poll::Ready(Some(Ok(head)));
                    }
                    Some(Err(e)) => return Poll::Ready(Some(Err(e))),
                    None => {
                        // A part of a mark is not a mark. Keep its bytes.
                        let head = std::mem::take(head);
                        this.state = State::End;
                        return Poll::Ready((!head.is_empty()).then_some(Ok(head)));
                    }
                },
                State::Rest => {
                    let item = ready!(Pin::new(&mut this.body).poll_next(cx));
                    if item.is_none() {
                        this.state = State::End;
                    }
                    return Poll::Ready(item.map(|r| r.map(|chunk| chunk.as_ref().to_vec())));
                }
                State::End => return Poll::Ready(None),
            }
        }
    }
}
