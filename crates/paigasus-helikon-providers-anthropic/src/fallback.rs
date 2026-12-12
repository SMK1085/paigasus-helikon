//! The single send fallback for a forced tool choice that the API rejects.
//!
//! Some Anthropic models reject a forced `tool_choice` (`any` or `tool`) with
//! an HTTP 400 error. When the first request carried a forced choice and the
//! API rejects it, the provider sends one native request. The native request
//! is a different request: it uses `output_config.format` and has no forced
//! `tool_choice`. The handle records the rejection, and all later requests on
//! the handle use the native path at once.
//!
//! This fallback does not break ADR-10 (*No silent auto-retry inside the
//! loop*), for four reasons. The fallback sends a different request, not the
//! same request again. It occurs at most once for each request. It is logged.
//! It never follows a transient error (a rate limit, a 5xx error or a
//! transport error): those errors go to the caller unchanged.

use std::future::Future;

use paigasus_helikon_core::ModelError;
use serde_json::Value;

use crate::error::SendFailure;
use crate::policy::ForcedChoicePolicy;
use crate::translate::PreparedRequest;

/// The output of a send, with the `synthesizing_output` value of the request that was sent.
#[derive(Debug)]
pub(crate) struct Sent<T> {
    /// The output of the send.
    pub(crate) output: T,
    /// `synthesizing_output` of the request that was sent.
    pub(crate) synthesizing_output: bool,
}

/// Send `first`. If the API rejects its forced tool choice, send the native body one time.
///
/// The fallback occurs only when `first` carried a forced tool choice, the
/// failure is a rejection of that choice, and `native` is `Some`. Only then
/// does the function call `native` to build the native body, so the forced
/// path never runs the native schema transform. If the call gives `Err(e)`,
/// the function returns `e` after it records the rejection, and sends no
/// second request. An error from the second send goes to the caller with no
/// further fallback.
pub(crate) async fn send_with_fallback<T, N, S, Fut>(
    policy: &ForcedChoicePolicy,
    model_id: &str,
    first: PreparedRequest,
    native: Option<N>,
    mut send: S,
) -> Result<Sent<T>, ModelError>
where
    N: FnOnce() -> Result<PreparedRequest, ModelError>,
    S: FnMut(Value) -> Fut,
    Fut: Future<Output = Result<T, SendFailure>>,
{
    policy.note_all(&first.notices, &first.schema_pointers, model_id);
    let synthesizing_output = first.synthesizing_output;
    let first_was_forced = first.has_forced_tool_choice();

    let failure = match send(first.body).await {
        Ok(output) => {
            return Ok(Sent {
                output,
                synthesizing_output,
            })
        }
        Err(f) => f,
    };

    let native = match native {
        Some(native) if first_was_forced && failure.forced_choice_rejected => native,
        _ => return Err(failure.error),
    };

    if policy.record_rejection() {
        tracing::warn!(
            target: "paigasus::anthropic::model",
            model_id = %model_id,
            "the model rejected a forced tool choice; native structured output is now in use for this handle"
        );
    }

    let second = native()?;
    policy.note_all(&second.notices, &second.schema_pointers, model_id);
    let synthesizing_output = second.synthesizing_output;
    match send(second.body).await {
        Ok(output) => Ok(Sent {
            output,
            synthesizing_output,
        }),
        Err(f) => Err(f.error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    use paigasus_helikon_core::ModelError;
    use serde_json::{json, Value};

    use crate::error::SendFailure;
    use crate::policy::{ForcedChoicePolicy, NativeNotice, OutputPath, SchemaPointers};
    use crate::translate::PreparedRequest;

    const MODEL: &str = "claude-sonnet-4-6";

    fn forced(notices: Vec<NativeNotice>) -> PreparedRequest {
        PreparedRequest {
            body: json!({"tool_choice": {"type": "any"}, "marker": "first"}),
            synthesizing_output: true,
            notices,
            schema_pointers: SchemaPointers::default(),
        }
    }

    fn native(notices: Vec<NativeNotice>) -> PreparedRequest {
        PreparedRequest {
            body: json!({"output_config": {"format": {"type": "json_schema"}}, "marker": "native"}),
            synthesizing_output: false,
            notices,
            schema_pointers: SchemaPointers::default(),
        }
    }

    fn rejected() -> SendFailure {
        SendFailure {
            forced_choice_rejected: true,
            error: ModelError::Rejected {
                status: 400,
                error_type: "invalid_request_error".into(),
                message: "forced".into(),
            },
        }
    }

    fn other() -> SendFailure {
        SendFailure {
            forced_choice_rejected: false,
            error: ModelError::Unavailable,
        }
    }

    /// Run `send_with_fallback` with scripted results. Returns the result and the bodies sent.
    async fn run<N>(
        policy: &ForcedChoicePolicy,
        first: PreparedRequest,
        native: Option<N>,
        script: Vec<Result<&'static str, SendFailure>>,
    ) -> (Result<Sent<&'static str>, ModelError>, Vec<Value>)
    where
        N: FnOnce() -> Result<PreparedRequest, ModelError>,
    {
        let mut script: VecDeque<_> = script.into();
        let mut seen: Vec<Value> = Vec::new();
        let result = send_with_fallback(policy, MODEL, first, native, |body: Value| {
            seen.push(body);
            let next = script.pop_front().expect("script has a result");
            async move { next }
        })
        .await;
        (result, seen)
    }

    #[tokio::test]
    async fn first_success_returns_first_synthesizing() {
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let (r, seen) = run(
            &policy,
            forced(vec![]),
            Some(|| Ok(native(vec![]))),
            vec![Ok("a")],
        )
        .await;
        let sent = r.unwrap();
        assert_eq!(sent.output, "a");
        assert!(sent.synthesizing_output);
        assert_eq!(seen.len(), 1);
        assert_eq!(policy.path(), OutputPath::ForcedTool);
    }

    #[tokio::test]
    async fn rejection_sends_native_once_and_sets_flag() {
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let (r, seen) = run(
            &policy,
            forced(vec![]),
            Some(|| Ok(native(vec![]))),
            vec![Err(rejected()), Ok("b")],
        )
        .await;
        assert_eq!(r.unwrap().output, "b");
        assert_eq!(seen.len(), 2);
        assert!(seen[1]["output_config"]["format"].is_object());
        assert_eq!(policy.path(), OutputPath::Native);
    }

    #[tokio::test]
    async fn fallback_returns_synthesizing_of_the_sent_request() {
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let (r, _) = run(
            &policy,
            forced(vec![]),
            Some(|| Ok(native(vec![]))),
            vec![Err(rejected()), Ok("b")],
        )
        .await;
        assert!(!r.unwrap().synthesizing_output);
    }

    #[tokio::test]
    async fn other_failure_does_not_fall_back() {
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let (r, seen) = run(
            &policy,
            forced(vec![]),
            Some(|| Ok(native(vec![]))),
            vec![Err(other())],
        )
        .await;
        assert!(matches!(r, Err(ModelError::Unavailable)));
        assert_eq!(seen.len(), 1);
        assert_eq!(policy.path(), OutputPath::ForcedTool);
    }

    #[tokio::test]
    async fn no_native_body_does_not_fall_back() {
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let (r, seen) = run(
            &policy,
            forced(vec![]),
            None::<fn() -> Result<PreparedRequest, ModelError>>,
            vec![Err(rejected())],
        )
        .await;
        assert!(matches!(r, Err(ModelError::Rejected { .. })));
        assert_eq!(seen.len(), 1);
    }

    #[tokio::test]
    async fn rejection_of_a_body_that_was_not_forced_does_not_fall_back() {
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let mut first = forced(vec![]);
        first.body = json!({"marker": "first"});
        let (r, seen) = run(
            &policy,
            first,
            Some(|| Ok(native(vec![]))),
            vec![Err(rejected()), Ok("b")],
        )
        .await;
        assert!(matches!(r, Err(ModelError::Rejected { .. })));
        assert_eq!(seen.len(), 1);
        assert_eq!(policy.path(), OutputPath::ForcedTool);
    }

    #[tokio::test]
    async fn native_build_error_is_returned_only_on_fallback() {
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let build_err = || Some(|| Err(ModelError::Transport("build".into())));
        let (r, seen) = run(&policy, forced(vec![]), build_err(), vec![Ok("a")]).await;
        assert!(r.is_ok());
        assert_eq!(seen.len(), 1);

        let (r, seen) = run(&policy, forced(vec![]), build_err(), vec![Err(rejected())]).await;
        assert!(matches!(r, Err(ModelError::Transport(ref m)) if m == "build"));
        assert_eq!(seen.len(), 1);
    }

    #[tokio::test]
    async fn second_rejection_is_returned() {
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let (r, seen) = run(
            &policy,
            forced(vec![]),
            Some(|| Ok(native(vec![]))),
            vec![Err(rejected()), Err(rejected())],
        )
        .await;
        assert!(matches!(r, Err(ModelError::Rejected { .. })));
        assert_eq!(seen.len(), 2);
    }

    #[tokio::test]
    async fn notices_logged_only_for_sent_body() {
        // First succeeds: only the first body's notices are noted.
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let (r, _) = run(
            &policy,
            forced(vec![NativeNotice::RequiredOmitted]),
            Some(|| Ok(native(vec![NativeNotice::ToolOmitted]))),
            vec![Ok("a")],
        )
        .await;
        assert!(r.is_ok());
        assert!(!policy.first_notice(NativeNotice::RequiredOmitted));
        assert!(policy.first_notice(NativeNotice::ToolOmitted));

        // Fallback: both bodies' notices are noted.
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let (r, _) = run(
            &policy,
            forced(vec![NativeNotice::RequiredOmitted]),
            Some(|| Ok(native(vec![NativeNotice::ToolOmitted]))),
            vec![Err(rejected()), Ok("b")],
        )
        .await;
        assert!(r.is_ok());
        assert!(!policy.first_notice(NativeNotice::RequiredOmitted));
        assert!(!policy.first_notice(NativeNotice::ToolOmitted));
    }

    #[tokio::test]
    async fn native_body_is_not_built_without_a_fallback() {
        let built = std::cell::Cell::new(false);
        let policy = ForcedChoicePolicy::without_static_rule(false);
        let r = send_with_fallback(
            &policy,
            "m",
            forced(vec![]),
            Some(|| {
                built.set(true);
                Ok(native(vec![]))
            }),
            |_b| async { Ok::<_, SendFailure>(()) },
        )
        .await;
        assert!(r.is_ok());
        assert!(!built.get());
    }
}
