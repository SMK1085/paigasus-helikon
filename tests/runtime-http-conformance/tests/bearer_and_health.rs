//! The same tests for `BearerAuth` and `GET /healthz` on both HTTP runtimes
//! (SMA-1046).
//!
//! Each test boots the axum and the actix server with the same agents and makes
//! the same requests and the same assertions against each of them.

use std::{
    io::Write,
    sync::{Arc, Mutex, OnceLock},
};

use paigasus_helikon_runtime_http_conformance::scripted_agents;
use reqwest::{Method, StatusCode};

const VALUE: &str = "s3cr3t-bearer-value";
const REFUSED_BODY: &str =
    r#"{"error":"unauthorized: missing or invalid bearer credential (401 Unauthorized)"}"#;
const HEALTH_BODY: &str = r#"{"status":"ok"}"#;

/// How a test server is built.
#[derive(Clone, Copy)]
struct Setup {
    bearer: bool,
    /// `None` keeps the default of the builder.
    health_route: Option<bool>,
    allow_unbound_sessions: bool,
}

const WITH_BEARER: Setup = Setup {
    bearer: true,
    health_route: None,
    allow_unbound_sessions: false,
};
const WITHOUT_BEARER: Setup = Setup {
    bearer: false,
    ..WITH_BEARER
};

/// Build the `AgentServer` of one runtime crate. The two crates have the same
/// names, so one macro body builds both.
macro_rules! build_server {
    ($runtime:ident, $setup:expr) => {{
        let mut builder = $runtime::AgentServer::<()>::builder().with_default_context();
        if let Some(enabled) = $setup.health_route {
            builder = builder.health_route(enabled);
        }
        if $setup.bearer {
            let auth = $runtime::BearerAuth::new(VALUE).expect("valid bearer value");
            builder = builder.auth(Arc::new(auth));
        }
        if $setup.allow_unbound_sessions {
            builder = builder.allow_unbound_sessions();
        }
        for agent in scripted_agents() {
            builder = builder.agent(agent);
        }
        builder.build().expect("server builds")
    }};
}

/// Boot both runtimes. Gives the name and the base URL of each.
async fn boot(setup: Setup) -> [(&'static str, String); 2] {
    let axum = build_server!(paigasus_helikon_runtime_axum, setup);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let axum_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum.serve_with_listener(listener).await.expect("axum") });

    let actix = build_server!(paigasus_helikon_runtime_actix, setup);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let actix_addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        actix_web::rt::System::new()
            .block_on(async move { actix.serve_with_listener(listener).await.expect("actix") });
    });
    // The listener is bound, so a request waits in the backlog until the accept
    // loop runs. No sleep is necessary.
    [
        ("axum", format!("http://{axum_addr}")),
        ("actix", format!("http://{actix_addr}")),
    ]
}

/// Send a request and give the status and the body.
async fn send(
    method: Method,
    url: String,
    headers: &[(&'static str, &str)],
) -> (StatusCode, String) {
    let is_post = method == Method::POST;
    let mut request = reqwest::Client::new().request(method, url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if is_post {
        request = request
            .header("content-type", "application/json")
            .body(r#"{"input":"hi"}"#);
    }
    let response = request.send().await.expect("request");
    (response.status(), response.text().await.expect("body"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_or_wrong_value_gives_401_on_each_route() {
    let routes = [
        (Method::GET, "/agents"),
        (Method::GET, "/openapi.json"),
        (Method::POST, "/agents/echo/runs"),
        (Method::POST, "/agents/echo/runs?stream=sse"),
        (
            Method::GET,
            "/agents/echo/runs/00000000-0000-0000-0000-000000000000/events",
        ),
        (Method::GET, "/no-such-route"),
    ];
    let refused: [&[(&str, &str)]; 6] = [
        &[],
        &[("authorization", "Bearer wrong-value")],
        &[("authorization", "Bearer ")],
        &[("authorization", "Basic s3cr3t-bearer-value")],
        &[("authorization", "s3cr3t-bearer-value")],
        &[
            ("authorization", "Bearer s3cr3t-bearer-value"),
            ("authorization", "Bearer wrong-value"),
        ],
    ];
    for (name, base) in boot(WITH_BEARER).await {
        for (method, path) in &routes {
            for headers in refused {
                let (status, body) = send(method.clone(), format!("{base}{path}"), headers).await;
                assert_eq!(status, 401, "{name} {method} {path} {headers:?}");
                assert_eq!(body, REFUSED_BODY, "{name} {method} {path} {headers:?}");
            }
        }
    }
}

/// RFC 9110 requires a challenge on each 401.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_401_names_the_bearer_scheme() {
    for (name, base) in boot(WITH_BEARER).await {
        let response = reqwest::get(format!("{base}/agents")).await.unwrap();
        assert_eq!(response.status(), 401, "{name}");
        assert_eq!(response.headers()["www-authenticate"], "Bearer", "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_correct_value_is_accepted() {
    let auth = [("authorization", "Bearer s3cr3t-bearer-value")];
    for (name, base) in boot(WITH_BEARER).await {
        let (status, _) = send(Method::GET, format!("{base}/agents"), &auth).await;
        assert_eq!(status, 200, "{name}");
        let (status, body) = send(Method::POST, format!("{base}/agents/echo/runs"), &auth).await;
        assert_eq!(status, 200, "{name}");
        assert!(body.contains("echo"), "{name}: {body}");
    }
}

/// The layer inserts no principal, so a named session needs the explicit choice
/// `allow_unbound_sessions`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_layer_establishes_no_principal() {
    let headers = [
        ("authorization", "Bearer s3cr3t-bearer-value"),
        ("x-session-id", "s1"),
    ];
    for (setup, expected) in [
        (WITH_BEARER, 403),
        (
            Setup {
                allow_unbound_sessions: true,
                ..WITH_BEARER
            },
            200,
        ),
    ] {
        for (name, base) in boot(setup).await {
            let url = format!("{base}/agents/echo/runs");
            let (status, _) = send(Method::POST, url, &headers).await;
            assert_eq!(status, expected, "{name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn healthz_needs_no_credential_and_names_nothing() {
    for setup in [WITH_BEARER, WITHOUT_BEARER] {
        for (name, base) in boot(setup).await {
            let url = format!("{base}/healthz");
            for headers in [&[][..], &[("authorization", "Bearer wrong-value")]] {
                let response = send(Method::GET, url.clone(), headers).await;
                assert_eq!(response, (StatusCode::OK, HEALTH_BODY.to_owned()), "{name}");
            }

            let response = reqwest::get(&url).await.unwrap();
            assert_eq!(
                response.headers()["content-type"],
                "application/json",
                "{name}"
            );

            let head = send(Method::HEAD, url.clone(), &[]).await;
            assert_eq!(head, (StatusCode::OK, String::new()), "{name}");
            let (status, _) = send(Method::POST, url, &[]).await;
            assert_eq!(status, 405, "{name}: the route has no POST");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_health_route_can_be_turned_off() {
    let setup = Setup {
        health_route: Some(false),
        ..WITH_BEARER
    };
    let auth = [("authorization", "Bearer s3cr3t-bearer-value")];
    for (name, base) in boot(setup).await {
        let (status, _) = send(Method::GET, format!("{base}/healthz"), &[]).await;
        assert_eq!(status, 401, "{name}: no open route is left");
        let (status, _) = send(Method::GET, format!("{base}/healthz"), &auth).await;
        assert_eq!(status, 404, "{name}");
        let (_, spec) = send(Method::GET, format!("{base}/openapi.json"), &auth).await;
        assert!(!spec.contains("/healthz"), "{name}");
    }
    for (name, base) in boot(WITH_BEARER).await {
        let (_, spec) = send(Method::GET, format!("{base}/openapi.json"), &auth).await;
        assert!(spec.contains("/healthz"), "{name}");
    }
}

/// Boot both runtimes inside a host app: `router()` is merged into an axum app
/// and `configure()` is mounted on an actix app. With `host_route`, the host app
/// has its own `GET /healthz`.
async fn boot_embedded(setup: Setup, host_route: bool) -> [(&'static str, String); 2] {
    let axum = build_server!(paigasus_helikon_runtime_axum, setup);
    let mut app = axum::Router::new().merge(axum.router());
    if host_route {
        app = app.route("/healthz", axum::routing::get(|| async { "host" }));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let axum_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.expect("axum") });

    let cfg = build_server!(paigasus_helikon_runtime_actix, setup).configure();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let actix_addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let app = move || {
            let mut app = actix_web::App::new();
            if host_route {
                app = app.route("/healthz", actix_web::web::get().to(|| async { "host" }));
            }
            app.configure(cfg.clone())
        };
        let server = actix_web::HttpServer::new(app).workers(1);
        actix_web::rt::System::new()
            .block_on(async move { server.listen(listener).unwrap().run().await })
            .expect("actix");
    });
    [
        ("axum", format!("http://{axum_addr}")),
        ("actix", format!("http://{actix_addr}")),
    ]
}

/// A host app keeps its own `GET /healthz`, and an update of Helikon adds no
/// route to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_embedded_server_has_no_health_route_by_default() {
    let auth = [("authorization", "Bearer s3cr3t-bearer-value")];
    for (name, base) in boot_embedded(WITH_BEARER, true).await {
        let response = send(Method::GET, format!("{base}/healthz"), &[]).await;
        assert_eq!(response, (StatusCode::OK, "host".to_owned()), "{name}");
        let (status, _) = send(Method::GET, format!("{base}/agents"), &[]).await;
        assert_eq!(status, 401, "{name}");
    }
    for (name, base) in boot_embedded(WITH_BEARER, false).await {
        let (status, _) = send(Method::GET, format!("{base}/healthz"), &[]).await;
        assert_eq!(status, 401, "{name}");
        let (_, spec) = send(Method::GET, format!("{base}/openapi.json"), &auth).await;
        assert!(!spec.contains("/healthz"), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_embedded_server_can_turn_the_health_route_on() {
    let setup = Setup {
        health_route: Some(true),
        ..WITH_BEARER
    };
    let auth = [("authorization", "Bearer s3cr3t-bearer-value")];
    for (name, base) in boot_embedded(setup, false).await {
        let response = send(Method::GET, format!("{base}/healthz"), &[]).await;
        assert_eq!(response, (StatusCode::OK, HEALTH_BODY.to_owned()), "{name}");
        let (_, spec) = send(Method::GET, format!("{base}/openapi.json"), &auth).await;
        assert!(spec.contains("/healthz"), "{name}");
    }
}

/// Only the literal path is open. actix decodes a path before it matches a
/// route, and axum does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_encoded_health_path_is_not_the_health_route() {
    for (name, base) in boot(WITH_BEARER).await {
        for path in ["/%68ealthz", "/health%7a", "/healthz/", "//healthz"] {
            let (status, _) = send(Method::GET, format!("{base}{path}"), &[]).await;
            assert_eq!(status, 401, "{name} {path}");
        }
        let (status, _) = send(Method::GET, format!("{base}/healthz?x=1"), &[]).await;
        assert_eq!(status, 200, "{name}: a query does not change the path");
    }
}

/// Collects the log output of this test process.
#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Install one process-wide subscriber. A thread-local one would miss the
/// workers of the actix server.
fn capture_logs() -> Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let capture = Capture(Arc::default());
            let writer = capture.clone();
            tracing_subscriber::fmt()
                .with_max_level(tracing_subscriber::filter::LevelFilter::TRACE)
                .with_ansi(false)
                .without_time()
                .with_writer(move || writer.clone())
                .init();
            capture
        })
        .clone()
}

/// A refused request, a failed run and a good run at level TRACE: no log line
/// and no body holds the accepted value or a value that a caller sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_log_line_and_no_body_holds_the_value() {
    let capture = capture_logs();
    for (name, base) in boot(WITH_BEARER).await {
        for (value, agent, expected) in [
            ("Bearer s3cr3t-bearer-value", "echo", 200),
            ("Bearer s3cr3t-bearer-value", "boom", 500),
            ("Bearer s3cr3t-bearer-value", "no-such-agent", 404),
            ("Bearer wr0ng-value", "echo", 401),
        ] {
            let url = format!("{base}/agents/{agent}/runs");
            let (status, body) = send(Method::POST, url, &[("authorization", value)]).await;
            assert_eq!(status, expected, "{name} {agent}");
            assert!(
                !body.contains("s3cr3t") && !body.contains("wr0ng"),
                "{body}"
            );
        }
    }
    let log = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
    for target in ["paigasus::runtime_axum", "paigasus::runtime_actix"] {
        assert!(log.contains(target), "the capture must see {target}");
    }
    for line in log.lines() {
        assert!(
            !line.contains("s3cr3t") && !line.contains("wr0ng"),
            "{line}"
        );
    }
}

/// A very short value gives one warning when the layer is made. The warning
/// holds neither the value nor its length.
#[test]
fn a_very_short_value_gives_one_warning() {
    let capture = capture_logs();
    let warnings = |target: &str| -> Vec<String> {
        String::from_utf8_lossy(&capture.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains("WARN") && line.contains(target))
            .map(str::to_owned)
            .collect()
    };
    macro_rules! check {
        ($runtime:ident, $target:literal) => {
            $runtime::BearerAuth::new("0123456789abcdef").unwrap();
            assert!(warnings($target).is_empty(), "16 characters: no warning");

            $runtime::BearerAuth::new("sh0rt-value-15c").unwrap();
            let lines = warnings($target);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].contains("very short"), "{lines:?}");
            assert!(!lines[0].contains("sh0rt-value"), "{lines:?}");
            assert!(!lines[0].contains("15"), "{lines:?}");
        };
    }
    check!(
        paigasus_helikon_runtime_axum,
        "paigasus::runtime_axum::auth"
    );
    check!(
        paigasus_helikon_runtime_actix,
        "paigasus::runtime_actix::auth"
    );
}

/// The two copies of the framework-free part must not drift.
#[test]
fn the_two_copies_of_bearer_rs_are_equal() {
    let axum = include_str!("../../../crates/paigasus-helikon-runtime-axum/src/bearer.rs");
    let actix = include_str!("../../../crates/paigasus-helikon-runtime-actix/src/bearer.rs");
    assert_eq!(axum, actix, "change both copies of bearer.rs");
}
