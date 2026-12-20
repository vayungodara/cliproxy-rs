//! Codex transient rate limits and retry hints (CLIProxyAPI v8.0.45 9a35fa12, v8.0.76
//! 7dd360d9 and deacbf21), against a local mock upstream with a private `auth-dir`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use cpa_core::config::Config;
use cpa_exec::Executors;
use cpa_server::Runtime;

const TURN_LIMIT: &str = r#"{"error":{"type":"rate_limit_error","code":"turn_rate_limit_exceeded","message":"Too many turns, retry shortly"}}"#;
const COMPLETED: &str = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ok\",\"object\":\"response\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"total_tokens\":2}}}\n\n";

/// One scripted answer: status, extra headers, body.
#[derive(Clone)]
struct Reply(u16, Vec<(&'static str, String)>, String);

impl Reply {
    fn limited(status: u16, retry_after: Option<&str>, body: &str) -> Self {
        let headers = retry_after
            .map(|v| vec![("retry-after", v.to_owned())])
            .unwrap_or_default();
        Self(status, headers, body.to_owned())
    }

    /// A 200 stream whose first event is a failure carrying its own headers.
    fn in_stream(event: &str) -> Self {
        Self(
            200,
            vec![("content-type", "text/event-stream".into())],
            format!("data: {event}\n\n"),
        )
    }
}

/// Answers per API key, in order; the last one repeats. Unscripted keys succeed.
#[derive(Default)]
struct Mock {
    script: Mutex<HashMap<String, Vec<Reply>>>,
    seen: Mutex<Vec<String>>,
}

async fn upstream(State(mock): State<Arc<Mock>>, req: Request) -> Response {
    let key = req.headers()["authorization"]
        .to_str()
        .unwrap()
        .trim_start_matches("Bearer ")
        .to_owned();
    mock.seen.lock().unwrap().push(key.clone());
    let reply = {
        let mut script = mock.script.lock().unwrap();
        match script.get_mut(&key) {
            Some(replies) if replies.len() > 1 => Some(replies.remove(0)),
            Some(replies) => replies.first().cloned(),
            None => None,
        }
    };
    let Some(Reply(status, headers, body)) = reply else {
        return ([("content-type", "text/event-stream")], COMPLETED).into_response();
    };
    let mut response = (StatusCode::from_u16(status).unwrap(), body).into_response();
    for (name, value) in headers {
        response.headers_mut().insert(name, value.parse().unwrap());
    }
    response
}

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn auth_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("codex-rate-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Fixture {
    url: String,
    rt: Arc<Runtime>,
    mock: Arc<Mock>,
    ids: Vec<String>,
}

impl Fixture {
    /// Two `codex-api-key` entries, `sk-a` then `sk-b`; `extra` is appended to the config
    /// and `rules` holds `sk-a`'s request-scoped-errors entries, if any.
    async fn new(name: &str, script: &[(&str, Vec<Reply>)], extra: &str, rules: &str) -> Self {
        let mock = Arc::new(Mock::default());
        for (key, replies) in script {
            mock.script.lock().unwrap().insert((*key).to_owned(), replies.clone());
        }
        let upstream_url = serve(axum::Router::new().fallback(upstream).with_state(mock.clone())).await;
        let mut yaml = format!(
            "api-keys: [client-key]\nauth-dir: {}\n{extra}codex-api-key:\n",
            auth_dir(name).display()
        );
        // `sk-a` has the higher priority, so it is always tried first.
        for (key, priority) in [("sk-a", 1), ("sk-b", 0)] {
            yaml.push_str(&format!(
                "  - api-key: {key}\n    priority: {priority}\n    base-url: {upstream_url}\n    models:\n      - name: gpt-fixture\n"
            ));
            if key == "sk-a" {
                yaml.push_str("      - name: gpt-solo\n");
                if !rules.is_empty() {
                    yaml.push_str(&format!("    request-scoped-errors:\n{rules}"));
                }
            }
        }
        let cfg = Config::parse(&yaml).unwrap();
        let credentials = cpa_core::config::credentials::from_config(&cfg);
        let ids = credentials.iter().map(|c| c.id.clone()).collect();
        let rt = Arc::new(cpa_server::testing::runtime(
            cfg,
            credentials,
            Executors {
                claude: cpa_exec::claude::ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
                codex: cpa_exec::codex::CodexExecutor::new().unwrap(),
                devices: Default::default(),
                openai: Default::default(),
                google: Default::default(),
            },
        ));
        let url = serve(cpa_server::router(rt.clone())).await;
        Self { url, rt, mock, ids }
    }

    async fn request(&self, stream: bool) -> (u16, Option<u64>, String) {
        self.request_model("gpt-fixture", stream).await
    }

    async fn request_model(&self, model: &str, stream: bool) -> (u16, Option<u64>, String) {
        let response = wreq::Client::new()
            .post(format!("{}/v1/responses", self.url))
            .header("authorization", "Bearer client-key")
            .header("content-type", "application/json")
            .body(format!(r#"{{"model":"{model}","input":"hi","stream":{stream}}}"#))
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .map(|v| v.to_str().unwrap().parse().unwrap());
        (status, retry_after, response.text().await.unwrap())
    }

    fn seen(&self) -> Vec<String> {
        self.mock.seen.lock().unwrap().clone()
    }

    /// The first key's cooldowns: (status, quota, remaining).
    fn cooling(&self) -> Vec<(u16, bool, Duration)> {
        self.rt
            .store()
            .cooldowns(&self.ids[0])
            .into_iter()
            .map(|c| (c.status, c.quota, c.remaining))
            .collect()
    }
}

const NO_RETRY: &str = "request-retry: 0\n";

#[tokio::test]
async fn turn_visibility_tracks_the_last_serving_key() {
    let script = [("sk-a", vec![Reply::limited(429, Some("2"), TURN_LIMIT)])];
    let f = Fixture::new("visibility", &script, NO_RETRY, "").await;
    let listed = || async {
        let reply = wreq::Client::new()
            .get(format!("{}/v1/models", f.url))
            .header("authorization", "Bearer client-key")
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 200);
        let body = reply.text().await.unwrap();
        ["gpt-solo", "gpt-fixture"].map(|model| body.contains(model))
    };
    assert_eq!(listed().await, [true, true]);
    assert_eq!(f.request_model("gpt-solo", false).await.0, 429);
    assert_eq!(f.request(false).await.0, 200);
    assert_eq!(f.seen(), ["sk-a", "sk-a", "sk-b"]);
    assert_eq!(listed().await, [false, true]);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(listed().await, [true, true]);

    // Two in-flight answers: the latest turn doesn't replace an active
    // Cloudflare challenge with a listable quota suspension.
    use cpa_core::exec::{ExecError, FailureScope};
    use cpa_server::runtime::{Outcome, Selection};
    let pick = || f.rt.store().select(Selection::new("codex", "gpt-solo")).unwrap();
    let (challenge, turn) = (pick(), pick());
    challenge.complete(Outcome::Failure(ExecError::local(
        403,
        FailureScope::Model,
        "cloudflare challenge",
    )));
    assert_eq!(listed().await, [false, true]);
    turn.complete(Outcome::Failure(ExecError::local(429, FailureScope::Model, TURN_LIMIT)));
    assert_eq!(listed().await, [false, true]);
}

#[tokio::test]
async fn sse_top_level_reset_beats_retry_after() {
    let event =
        r#"{"type":"error","error_type":"usage_limit_reached","resets_in_seconds":3600,"headers":{"retry-after":"1"}}"#;
    let script = [("sk-a", vec![Reply::in_stream(event)])];
    for stream in [false, true] {
        let extra = format!("{NO_RETRY}codex:\n  stream-bootstrap-buffering: true\n");
        let f = Fixture::new(&format!("reset-{stream}"), &script, &extra, "").await;
        let (status, hint, body) = f.request_model("gpt-solo", stream).await;
        assert_eq!((status, hint), (429, Some(3600)), "{stream}: {body}");
        // The Responses stream sanitizer sorts keys. Neither path adds resets.
        let expected = if stream {
            r#"{"error":{"message":"usage_limit_reached","type":"usage_limit_reached"}}"#
        } else {
            r#"{"error":{"type":"usage_limit_reached","message":"usage_limit_reached"}}"#
        };
        assert_eq!(body, expected);
        let (_, quota, wait) = f.cooling()[0];
        assert!(quota && wait.as_secs() >= 3598 && wait <= Duration::from_secs(3600));
    }
}

/// A `turn_rate_limit_exceeded` 429 cools only its model until the upstream's
/// Retry-After, without quota state, and the request fails over.
#[tokio::test]
async fn turn_rate_limit_cools_the_model_until_retry_after() {
    for stream in [false, true] {
        let script = [("sk-a", vec![Reply::limited(429, Some("7"), TURN_LIMIT)])];
        let fixture = Fixture::new(&format!("turn-{stream}"), &script, NO_RETRY, "").await;
        let (status, _, _) = fixture.request(stream).await;
        assert_eq!(status, 200, "stream={stream}");
        assert_eq!(fixture.seen(), ["sk-a", "sk-b"]);
        let cooling = fixture.cooling();
        assert_eq!(cooling.len(), 1, "stream={stream}: {cooling:?}");
        let (status, quota, remaining) = cooling[0];
        assert_eq!((status, quota), (429, false), "transient, not quota");
        assert!(
            remaining > Duration::from_secs(5) && remaining <= Duration::from_secs(7),
            "stream={stream}: {remaining:?}"
        );
    }
}

/// When every key answers with a turn limit, the client sees the last one's hint.
#[tokio::test]
async fn final_turn_rate_limit_returns_its_retry_after() {
    for stream in [false, true] {
        let limited = vec![Reply::limited(429, Some("7"), TURN_LIMIT)];
        let script = [("sk-a", limited.clone()), ("sk-b", limited)];
        let fixture = Fixture::new(&format!("final-{stream}"), &script, NO_RETRY, "").await;
        let (status, retry_after, body) = fixture.request(stream).await;
        assert_eq!(status, 429, "stream={stream}");
        assert_eq!(retry_after, Some(7), "stream={stream}");
        assert!(body.contains("turn_rate_limit_exceeded"), "{body}");
    }
}

/// A turn limit inside a 200 stream fails over before the client sees anything, with the
/// hint from the event's nested headers (deacbf21, 7dd360d9).
#[tokio::test]
async fn in_stream_turn_limit_fails_over_with_its_nested_hint() {
    let event = r#"{"type":"response.failed","response":{"error":{"type":"rate_limit_error","code":"turn_rate_limit_exceeded","message":"Too many turns","headers":{"retry-after":"5"}}}}"#;
    for stream in [false, true] {
        let script = [("sk-a", vec![Reply::in_stream(event)])];
        let extra = format!("{NO_RETRY}codex:\n  stream-bootstrap-buffering: true\n");
        let fixture = Fixture::new(&format!("in-stream-{stream}"), &script, &extra, "").await;
        let (status, _, body) = fixture.request(stream).await;
        assert_eq!(status, 200, "stream={stream}: {body}");
        assert!(!body.contains("turn_rate_limit_exceeded"), "{body}");
        assert_eq!(fixture.seen(), ["sk-a", "sk-b"]);
        let cooling = fixture.cooling();
        assert_eq!(cooling.len(), 1, "stream={stream}: {cooling:?}");
        let (status, quota, remaining) = cooling[0];
        assert_eq!((status, quota), (429, false), "stream={stream}");
        assert!(remaining <= Duration::from_secs(5) && remaining > Duration::from_secs(3));
    }
}

/// An explicit `Retry-After: 0` means retry at once: no cooldown at all.
#[tokio::test]
async fn zero_retry_after_leaves_no_cooldown() {
    let script = [("sk-a", vec![Reply::limited(429, Some("0"), TURN_LIMIT)])];
    let fixture = Fixture::new("zero", &script, NO_RETRY, "").await;
    assert_eq!(fixture.request(false).await.0, 200);
    assert_eq!(fixture.cooling(), []);
}

/// Other Codex 429s keep the quota path but now honour Retry-After; a stated wait past
/// max-trusted-cooldown cools for the bound while the client sees the stated wait.
#[tokio::test]
async fn codex_retry_after_sets_the_cooldown_within_the_trusted_bound() {
    let generic = r#"{"error":{"type":"rate_limit_error","code":"rate_limit_exceeded","message":"slow down"}}"#;
    let script = [("sk-a", vec![Reply::limited(429, Some("30"), generic)])];
    let fixture = Fixture::new("generic", &script, NO_RETRY, "").await;
    assert_eq!(fixture.request(false).await.0, 200);
    let cooling = fixture.cooling();
    assert_eq!(cooling.len(), 1, "{cooling:?}");
    let (status, quota, remaining) = cooling[0];
    assert_eq!((status, quota), (429, true));
    assert!(remaining > Duration::from_secs(28) && remaining <= Duration::from_secs(30));

    let limited = vec![Reply::limited(429, Some("7200"), TURN_LIMIT)];
    let script = [("sk-a", limited.clone()), ("sk-b", limited)];
    let fixture = Fixture::new("capped", &script, NO_RETRY, "").await;
    let (status, retry_after, _) = fixture.request(false).await;
    assert_eq!((status, retry_after), (429, Some(7200)));
    let (_, quota, remaining) = fixture.cooling()[0];
    assert!(!quota);
    assert!(
        remaining > Duration::from_secs(3590) && remaining <= Duration::from_secs(3600),
        "{remaining:?}"
    );
}

/// A request-scoped-errors rule still matches the turn limit's 429 and stops the
/// request, which keeps the error's own hint.
#[tokio::test]
async fn request_scoped_rule_matches_the_turn_limit() {
    let rules = "      - status: 429\n        match: [turn_rate_limit_exceeded]\n        action: stop\n";
    for stream in [false, true] {
        let script = [("sk-a", vec![Reply::limited(429, Some("7"), TURN_LIMIT)])];
        let fixture = Fixture::new(&format!("rule-{stream}"), &script, NO_RETRY, rules).await;
        let (status, retry_after, _) = fixture.request(stream).await;
        assert_eq!((status, retry_after), (429, Some(7)), "stream={stream}");
        assert_eq!(fixture.seen(), ["sk-a"], "the rule stops before failover");
    }
}

/// Go reads a stream `error` event's `body.error` and its status (v8.1.31 20df0c25,
/// 80e8350c), so a 429 rule still matches it and stops the request.
#[tokio::test]
async fn request_scoped_rule_matches_a_nested_stream_error() {
    let event = r#"{"type":"error","status":429,"body":{"error":{"type":"server_error","message":"slow down now"}}}"#;
    let rules = "      - status: 429\n        match: [slow down now]\n        action: stop\n";
    for stream in [false, true] {
        let script = [("sk-a", vec![Reply::in_stream(event)])];
        let extra = format!("{NO_RETRY}codex:\n  stream-bootstrap-buffering: true\n");
        let fixture = Fixture::new(&format!("nested-rule-{stream}"), &script, &extra, rules).await;
        let (status, _, body) = fixture.request(stream).await;
        assert_eq!(status, 429, "stream={stream}: {body}");
        assert_eq!(
            fixture.seen(),
            ["sk-a"],
            "stream={stream}: the rule stops before failover"
        );
    }
}

/// A retry round after a turn limit waits for the hint, not the 10 s quota floor.
#[tokio::test]
async fn retry_round_waits_for_the_turn_limit_hint_only() {
    let script = [
        (
            "sk-a",
            vec![
                Reply::limited(429, Some("1"), TURN_LIMIT),
                Reply(
                    200,
                    vec![("content-type", "text/event-stream".into())],
                    COMPLETED.into(),
                ),
            ],
        ),
        (
            "sk-b",
            vec![
                Reply::limited(429, Some("1"), TURN_LIMIT),
                Reply(
                    200,
                    vec![("content-type", "text/event-stream".into())],
                    COMPLETED.into(),
                ),
            ],
        ),
    ];
    let fixture = Fixture::new("round", &script, "request-retry: 1\nmax-retry-interval: 30\n", "").await;
    let started = Instant::now();
    let (status, _, body) = fixture.request(false).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(fixture.seen().len(), 3);
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
}
