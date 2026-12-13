//! A bounded read of the body of an HTTP error response.
//!
//! A server can send the headers of an error and then stall the body, or send
//! a very large body. This module reads the body with a time limit and a size
//! limit, so that the call cannot hang and the memory use stays small.
//!
//! The same reader exists in four crates. A change of a limit must go to all
//! four copies:
//!
//! - `src/backend/transport.rs` in `paigasus-helikon-providers-openai`
//! - `src/error_body.rs` in `paigasus-helikon-providers-anthropic`
//! - `src/error_body.rs` in `paigasus-helikon-providers-gemini`
//! - `src/error_body.rs` in `paigasus-helikon-providers-litellm`

use std::time::Duration;

/// The time limit for the read of an error body.
///
/// An error body can name an account limit or a context-length error, so the
/// adapter reads it. A server can send the headers and then stall the body.
/// This limit stops the read, so that a stalled body adds at most this time
/// to each attempt.
const ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(2);

/// The size limit for the read of an error body.
///
/// A LiteLLM error object is much smaller than this. The limit stops the
/// read of a large body (for example a proxy page), so that the cost of the
/// read stays low.
const ERROR_BODY_MAX_BYTES: usize = 16 * 1024;

/// Read the body of `response` with [`ERROR_BODY_TIMEOUT`] and
/// [`ERROR_BODY_MAX_BYTES`].
///
/// One time limit applies to the whole read. The result is `Err` with the
/// reason (`timeout`, `too_large` or `read_error`) when the time limit
/// expires, when a read fails, or when the body passes the size limit. Each
/// of these cases logs one DEBUG line with the status, the reason and the
/// byte count, and the `x-litellm-call-id` value `call_id`. No body text
/// reaches the log.
pub(crate) async fn read_limited_body(
    mut response: reqwest::Response,
    call_id: &str,
) -> Result<Vec<u8>, &'static str> {
    let status = response.status();
    let mut body = Vec::new();
    let read = tokio::time::timeout(ERROR_BODY_TIMEOUT, async {
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > ERROR_BODY_MAX_BYTES {
                        return Err(("too_large", body.len() + chunk.len()));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => return Ok(()),
                Err(_) => return Err(("read_error", body.len())),
            }
        }
    })
    .await;
    let (reason, bytes) = match read {
        Ok(Ok(())) => return Ok(body),
        Ok(Err(stop)) => stop,
        Err(_) => ("timeout", body.len()),
    };
    tracing::debug!(
        target: "paigasus::litellm::http",
        status = status.as_u16(),
        call_id = %call_id,
        reason,
        bytes,
        "error body not read"
    );
    Err(reason)
}

/// The error text for a body that the adapter did not read.
///
/// `reason` is the `Err` value of [`read_limited_body`].
pub(crate) fn not_read_text(status: u16, reason: &str) -> String {
    format!("error body not read (http {status}, {reason})")
}
