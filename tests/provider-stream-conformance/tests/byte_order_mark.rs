//! A byte order mark in a response body never panics a provider
//! (RUSTSEC-2026-0733).
//!
//! `eventsource-stream` 0.2.3 panics when the first text that it reads starts
//! with a byte order mark. Each provider that uses it holds a private copy of
//! `src/sse_body.rs`, which guards the parser. This file has three parts:
//!
//! 1. the behaviour of the guard, tested on one copy,
//! 2. each provider through its real `Model::invoke`,
//! 3. source rules: the copies are the same, and no code goes around the guard.
//!
//! Each wire body in this file is HAND-AUTHORED, not captured.

use std::path::{Path, PathBuf};

use futures_util::{stream, StreamExt};
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use paigasus_helikon_provider_stream_conformance::{Ending, PacedServer, Script};

/// The guard itself. The rule `the_copies_are_the_same` makes this copy stand
/// for all copies.
#[path = "../../../crates/paigasus-helikon-providers-openai/src/sse_body.rs"]
mod sse_body;

const BOM: &[u8] = b"\xEF\xBB\xBF";

// ---------------------------------------------------------------------------
// 1. The guard
// ---------------------------------------------------------------------------

/// One item of the parser: the event name and the data, or the error text.
type Seen = Result<(String, String), String>;

/// Read `chunks` through the guard and the parser. An `Err` chunk is a
/// transport error.
async fn read(chunks: Vec<Result<&[u8], &str>>) -> Vec<Seen> {
    sse_body::sse_events(stream::iter(chunks))
        .map(|item| match item {
            Ok(event) => Ok((event.event, event.data)),
            Err(e) => Err(e.to_string()),
        })
        .collect()
        .await
}

fn message(data: &str) -> Seen {
    Ok(("message".to_owned(), data.to_owned()))
}

#[tokio::test]
async fn a_mark_in_one_chunk_with_data_is_removed() {
    assert_eq!(
        read(vec![Ok(b"\xEF\xBB\xBFdata: a\n\ndata: b\n\n")]).await,
        [message("a"), message("b")]
    );
}

#[tokio::test]
async fn a_mark_that_is_split_at_each_position_is_removed() {
    let body = b"\xEF\xBB\xBFdata: a\n\n";
    for first in 0..=4 {
        for second in first..=4 {
            let chunks = vec![
                Ok(&body[..first]),
                Ok(&body[first..second]),
                Ok(&body[second..]),
            ];
            assert_eq!(read(chunks).await, [message("a")], "{first}, {second}");
        }
    }
}

#[tokio::test]
async fn empty_first_chunks_do_not_hide_a_mark() {
    assert_eq!(
        read(vec![Ok(b""), Ok(b""), Ok(BOM), Ok(b""), Ok(b"data: a\n\n")]).await,
        [message("a")]
    );
}

#[tokio::test]
async fn a_body_that_is_only_a_mark_or_empty_has_no_event() {
    assert_eq!(read(vec![Ok(BOM)]).await, []);
    assert_eq!(read(vec![Ok(b"\xEF"), Ok(b"\xBB"), Ok(b"\xBF")]).await, []);
    assert_eq!(read(vec![Ok(b"")]).await, []);
    assert_eq!(read(vec![]).await, []);
}

/// U+FEC0 and U+FEFE start with one or two bytes of the mark. As the first
/// character of a field name, they make the first line an unknown field.
#[tokio::test]
async fn a_partial_mark_that_is_not_a_mark_keeps_its_bytes() {
    for name in ["\u{fec0}", "\u{fefe}"] {
        let body = format!("{name}data: a\ndata: b\n\n");
        let body = body.as_bytes();
        for split in 0..=3 {
            let chunks = vec![Ok(&body[..split]), Ok(&body[split..])];
            assert_eq!(read(chunks).await, [message("b")], "{name:?}, {split}");
        }
    }
}

/// Bytes of a partial mark that the guard drops at the end would hide the
/// UTF-8 error.
#[tokio::test]
async fn a_partial_mark_at_the_end_of_the_body_stays_a_utf8_error() {
    for body in [&b"\xEF"[..], &b"\xEF\xBB"[..]] {
        let seen = read(vec![Ok(body)]).await;
        assert!(
            matches!(&seen[..], [Err(e)] if e.starts_with("UTF8 error")),
            "{seen:?}"
        );
    }
}

/// The event stream format removes one mark. A second one is a part of the
/// first field name, so the parser ignores that line. The removal of one mark
/// alone would still panic here.
#[tokio::test]
async fn a_second_mark_does_not_panic_and_is_not_removed() {
    let body = b"\xEF\xBB\xBF\xEF\xBB\xBFdata: a\ndata: b\n\n";
    for split in 0..=7 {
        let chunks = vec![Ok(&body[..split]), Ok(&body[split..])];
        assert_eq!(read(chunks).await, [message("b")], "{split}");
    }
}

#[tokio::test]
async fn a_mark_in_the_middle_stays() {
    assert_eq!(
        read(vec![
            Ok("data: x\u{feff}y\n\n".as_bytes()),
            Ok("data: \u{feff}z\n\n".as_bytes()),
            Ok(b"data: "),
            Ok(BOM),
            Ok(b"\n\n"),
        ])
        .await,
        [
            message("x\u{feff}y"),
            message("\u{feff}z"),
            message("\u{feff}")
        ]
    );
}

#[tokio::test]
async fn a_body_with_no_mark_is_not_changed() {
    let body = b": c\r\nevent: e\r\nid: 1\r\ndata: a\r\ndata: b\r\n\r\ndata: \xF0\x9F\x91\x8D\n\n";
    for split in 0..=body.len() {
        let chunks = vec![Ok(&body[..split]), Ok(&body[split..])];
        assert_eq!(
            read(chunks).await,
            [
                Ok(("e".to_owned(), "a\nb".to_owned())),
                message("\u{1f44d}")
            ],
            "{split}"
        );
    }
}

#[tokio::test]
async fn a_transport_error_before_the_first_bytes_is_kept() {
    let cut = || Err("Transport error: cut".to_owned());
    assert_eq!(read(vec![Err("cut")]).await, [cut()]);
    assert_eq!(read(vec![Ok(b""), Err("cut")]).await, [cut()]);
    assert_eq!(read(vec![Ok(BOM), Err("cut")]).await, [cut()]);
    // A part of a mark does not replace or hide the error.
    assert_eq!(read(vec![Ok(b"\xEF\xBB"), Err("cut")]).await[0], cut());
}

// ---------------------------------------------------------------------------
// 2. The providers
// ---------------------------------------------------------------------------

const CHAT: &str = concat!(
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",",
    "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"}}]}\n\n",
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",",
    "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
);

const GEMINI: &str = concat!(
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]},\"finishReason\":\"STOP\"}],",
    "\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":1}}\n\n",
);

const ANTHROPIC: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"usage\":{\"input_tokens\":1,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"a\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

const RESPONSES: &str = concat!(
    "event: response.output_text.delta\n",
    "data: {\"type\":\"response.output_text.delta\",\"sequence_number\":1,\"item_id\":\"i\",\"output_index\":0,\"content_index\":0,\"delta\":\"a\",\"logprobs\":[]}\n\n",
    "event: response.completed\n",
    "data: {\"type\":\"response.completed\",\"sequence_number\":2,\"response\":{\"id\":\"r\",\"object\":\"response\",\"created_at\":1,\"model\":\"m\",\"status\":\"completed\",\"output\":[]}}\n\n",
);

async fn events<M: Model>(
    build: &impl Fn(String) -> M,
    chunks: Vec<Vec<u8>>,
) -> Vec<Result<ModelEvent, ModelError>> {
    let server = PacedServer::start(Script {
        content_type: "text/event-stream",
        chunks,
        gate_after: None,
        ending: Ending::Clean,
    })
    .await;
    let mut request = ModelRequest::new();
    request.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "hi".to_owned(),
        }],
    }];
    build(server.base_url())
        .invoke(request, CancellationToken::new())
        .await
        .expect("the request is accepted")
        .collect()
        .await
}

/// `body` with a mark gives the same events as `body` with no mark.
async fn assert_mark_is_harmless<M: Model>(body: &str, build: impl Fn(String) -> M) {
    let plain = events(&build, vec![body.into()]).await;
    assert!(
        plain
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::TokenDelta { text }) if text == "a"))
            && matches!(
                plain.last(),
                Some(Ok(ModelEvent::Finish {
                    reason: FinishReason::Stop
                }))
            ),
        "the body with no mark is a complete turn: {plain:?}"
    );

    let one_chunk = vec![[BOM, body.as_bytes()].concat()];
    let split = vec![vec![0xEF], vec![0xBB], vec![0xBF], body.into()];
    // The second mark makes the line `<mark>x` an unknown field.
    let two_marks = vec![[BOM, BOM, b"x\n", body.as_bytes()].concat()];
    for chunks in [one_chunk, split, two_marks] {
        let marked = events(&build, chunks).await;
        assert_eq!(format!("{marked:?}"), format!("{plain:?}"));
    }
}

#[tokio::test]
async fn anthropic_reads_a_body_with_a_mark() {
    use paigasus_helikon_providers_anthropic::AnthropicModel;
    assert_mark_is_harmless(ANTHROPIC, |url| {
        AnthropicModel::messages("claude-sonnet-4-6")
            .api_key("k")
            .base_url(url)
            .build()
            .unwrap()
    })
    .await;
}

#[tokio::test]
async fn gemini_reads_a_body_with_a_mark() {
    use paigasus_helikon_providers_gemini::GeminiModel;
    assert_mark_is_harmless(GEMINI, |url| {
        GeminiModel::developer("gemini-3.8-flash")
            .api_key("k")
            .base_url(url)
            .build()
            .unwrap()
    })
    .await;
}

#[tokio::test]
async fn litellm_reads_a_body_with_a_mark() {
    use paigasus_helikon_providers_litellm::LiteLlmModel;
    assert_mark_is_harmless(CHAT, |url| {
        LiteLlmModel::chat("prod-fast")
            .base_url(url)
            .build()
            .unwrap()
    })
    .await;
}

#[tokio::test]
async fn openai_chat_reads_a_body_with_a_mark() {
    use paigasus_helikon_providers_openai::OpenAiModel;
    assert_mark_is_harmless(CHAT, |url| {
        OpenAiModel::chat("gpt-4o")
            .api_key("k")
            .base_url(url)
            .build()
            .unwrap()
    })
    .await;
}

#[tokio::test]
async fn openai_responses_reads_a_body_with_a_mark() {
    use paigasus_helikon_providers_openai::OpenAiModel;
    assert_mark_is_harmless(RESPONSES, |url| {
        OpenAiModel::responses("gpt-4o")
            .api_key("k")
            .base_url(url)
            .build()
            .unwrap()
    })
    .await;
}

// ---------------------------------------------------------------------------
// 3. The source rules
// ---------------------------------------------------------------------------

/// The crates that hold a copy of the guard.
const COPIES: [&str; 4] = ["anthropic", "gemini", "litellm", "openai"];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates")
}

fn copy_path(provider: &str) -> PathBuf {
    crates_dir().join(format!(
        "paigasus-helikon-providers-{provider}/src/sse_body.rs"
    ))
}

fn read_source(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Collect the `.rs` files under `dir`.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_copies_are_the_same() {
    let first = read_source(&copy_path(COPIES[0]));
    for provider in COPIES {
        assert!(
            read_source(&copy_path(provider)) == first,
            "src/sse_body.rs of providers-{provider} differs from providers-{}; copy the change to all crates",
            COPIES[0]
        );
    }
}

/// The ignore entries for RUSTSEC-2026-0733 in `deny.toml` and
/// `.cargo/audit.toml` are correct only while this rule holds.
///
/// Only the client of async-openai reaches the unguarded parser in that crate.
/// The modules in the list below have no client.
#[test]
fn no_code_goes_around_the_guard() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).expect("read crates") {
        let src = entry.expect("dir entry").path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    assert!(files.len() > 100, "found only {} files", files.len());

    let copies = COPIES.map(copy_path);
    let mut failures = Vec::new();
    for file in &files {
        let text = read_source(file);
        if !copies.contains(file) {
            for call in [".eventsource()", "EventStream::new"] {
                if text.contains(call) {
                    failures.push(format!("{}: `{call}`; use `sse_events`", file.display()));
                }
            }
        }
        for (at, name) in text.match_indices("async_openai") {
            // The name can be a part of a longer name, such as a test name.
            if text[..at].ends_with(|c: char| c == '_' || c.is_alphanumeric()) {
                continue;
            }
            let rest = &text[at + name.len()..];
            if !["::config::", "::traits::", "::types::"]
                .iter()
                .any(|module| rest.starts_with(module))
            {
                failures.push(format!(
                    "{}: `async_openai` with a path that is not config, traits or types",
                    file.display()
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
