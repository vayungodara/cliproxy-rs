//! Local-only route checks; no provider endpoints or real credential material.

use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use cpa_core::config::Config;
use cpa_core::credential::Credential;
use cpa_exec::Executors;
use cpa_exec::claude::ClaudeExecutor;
use cpa_server::runtime::AttemptStats;
use cpa_server::scheduler::Policy;
use cpa_server::{Runtime, router};
use serde_json::Value;

#[derive(Clone, Copy)]
enum Mode {
    FirstFails,
    Quota,
    FirstLimited(&'static str),
    NoReset,
    RequestFault,
    Transport,
    BeforeCommit,
    AfterCommit,
    /// The first account's balance is exhausted.
    CreditBalance,
    /// Every account's balance is exhausted.
    NoCredit,
    /// The first account answers an ordinary `invalid_request_error`.
    OtherFault,
}

const CREDIT_BALANCE: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing."}}"#;
const OTHER_400: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages: at least one message is required"}}"#;

struct Mock {
    mode: Mode,
    seen: Mutex<Vec<String>>,
    first_chunk: tokio::sync::Notify,
    break_stream: tokio::sync::Notify,
}

async fn upstream(State(mock): State<Arc<Mock>>, req: Request) -> Response {
    let token = req.headers()["authorization"].to_str().unwrap().to_owned();
    mock.seen.lock().unwrap().push(token.clone());
    let streaming = req.headers().get("accept").is_some_and(|v| v == "text/event-stream");
    match mock.mode {
        Mode::CreditBalance if token == "Bearer fake-a" => (
            StatusCode::BAD_REQUEST,
            [("content-type", "application/json")],
            CREDIT_BALANCE,
        )
            .into_response(),
        Mode::OtherFault if token == "Bearer fake-a" => (
            StatusCode::BAD_REQUEST,
            [("content-type", "application/json")],
            OTHER_400,
        )
            .into_response(),
        Mode::NoCredit => (
            StatusCode::BAD_REQUEST,
            [("content-type", "application/json")],
            CREDIT_BALANCE,
        )
            .into_response(),
        Mode::CreditBalance if streaming => (
            [("content-type", "text/event-stream")],
            "data: recovered\n\ndata: {\"type\":\"message_stop\"}\n\n",
        )
            .into_response(),
        Mode::Quota if token == "Bearer fake-b" => {
            (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "100")], "second quota").into_response()
        }
        Mode::Quota => (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")], "first quota").into_response(),
        Mode::FirstLimited(hint) if token == "Bearer fake-a" => {
            (StatusCode::TOO_MANY_REQUESTS, [("retry-after", hint)], "quota").into_response()
        }
        Mode::NoReset => (StatusCode::TOO_MANY_REQUESTS, "quota").into_response(),
        Mode::FirstFails if token == "Bearer fake-a" => {
            (StatusCode::SERVICE_UNAVAILABLE, "first failed").into_response()
        }
        Mode::RequestFault if token == "Bearer fake-a" => (StatusCode::BAD_REQUEST, "payload problem").into_response(),
        Mode::Transport if token == "Bearer fake-a" => {
            let broken = futures_util::stream::iter([Err::<Bytes, _>(std::io::Error::other("mock connection reset"))]);
            ([("content-type", "application/json")], Body::from_stream(broken)).into_response()
        }
        Mode::BeforeCommit if token == "Bearer fake-a" => {
            use futures_util::StreamExt;
            // Headers but no body bytes before the reset. Go's line scanner flushes even
            // a partial line as a chunk, and its Claude handler commits any non-empty
            // chunk, so only a fault before the first byte is a pre-commit fault.
            let first = mock.clone();
            let broken = futures_util::stream::once(async move {
                first.first_chunk.notify_one();
                Ok::<_, std::io::Error>(Bytes::new())
            })
            .chain(futures_util::stream::once(async move {
                mock.break_stream.notified().await;
                Err(std::io::Error::other("mock bootstrap reset"))
            }));
            ([("content-type", "text/event-stream")], Body::from_stream(broken)).into_response()
        }
        Mode::AfterCommit if token == "Bearer fake-a" => {
            use futures_util::StreamExt;
            let broken = futures_util::stream::once(async {
                Ok::<_, std::io::Error>(Bytes::from_static(b"data: committed\n\n"))
            })
            .chain(futures_util::stream::once(async move {
                mock.break_stream.notified().await;
                Err(std::io::Error::other("mock postcommit reset"))
            }));
            ([("content-type", "text/event-stream")], Body::from_stream(broken)).into_response()
        }
        // A complete stream: since 4f2e5270 one without `message_stop` is a failed attempt.
        Mode::BeforeCommit | Mode::AfterCommit => (
            [("content-type", "text/event-stream")],
            "data: recovered\n\ndata: {\"type\":\"message_stop\"}\n\n",
        )
            .into_response(),
        _ => ([("content-type", "application/json")], "{\"ok\":true}").into_response(),
    }
}

async fn serve(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    (
        url,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

struct Fixture {
    url: String,
    rt: Arc<Runtime>,
    mock: Arc<Mock>,
    servers: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
    }
}

impl Fixture {
    async fn new(mode: Mode, overrides: &[Value], policy: Policy) -> Self {
        let mock = Arc::new(Mock {
            mode,
            seen: Mutex::default(),
            first_chunk: tokio::sync::Notify::new(),
            break_stream: tokio::sync::Notify::new(),
        });
        let (upstream_url, upstream) = serve(axum::Router::new().fallback(upstream).with_state(mock.clone())).await;
        let credentials = overrides
            .iter()
            .enumerate()
            .map(|(i, extra)| {
                let id = char::from(b'a' + i as u8);
                let mut metadata = extra.as_object().unwrap().clone();
                metadata.entry("type").or_insert_with(|| "claude".into());
                metadata.insert("access_token".into(), format!("fake-{id}").into());
                // Kimi sends count_tokens upstream through the Claude executor.
                if metadata["type"] == "kimi" {
                    metadata.insert("base_url".into(), upstream_url.clone().into());
                }
                // The Claude executor below is built on the mock.
                cpa_server::testing::local(
                    Credential::from_file(Path::new("/mock"), &Path::new("/mock").join(id.to_string()), metadata)
                        .unwrap(),
                )
            })
            .collect();
        let rt = Arc::new(cpa_server::testing::runtime(
            Config::parse("").unwrap(),
            credentials,
            Executors {
                claude: ClaudeExecutor::new(upstream_url).unwrap(),
                codex: Default::default(),
                devices: Default::default(),
                openai: Default::default(),
                google: Default::default(),
            },
        ));
        rt.publish_policy(policy);
        let (url, proxy) = serve(router(rt.clone())).await;
        Self {
            url,
            rt,
            mock,
            servers: vec![upstream, proxy],
        }
    }

    async fn request(&self, stream: bool) -> wreq::Response {
        let client = wreq::Client::new();
        let request = client
            .post(format!("{}/v1/messages", self.url))
            .body(format!("{{\"model\":\"claude-sonnet-5\",\"stream\":{stream}}}"))
            .send();
        if matches!(self.mock.mode, Mode::BeforeCommit) {
            let release = async {
                self.mock.first_chunk.notified().await;
                self.mock.break_stream.notify_one();
            };
            let (response, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(request, release)
            })
            .await
            .expect("bootstrap request stalled");
            response.unwrap()
        } else {
            request.await.unwrap()
        }
    }

    fn seen(&self) -> Vec<String> {
        self.mock.seen.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn same_round_failover_preserves_lease_counts_and_last_error() {
    let fixture = Fixture::new(
        Mode::FirstFails,
        &[serde_json::json!({}), serde_json::json!({})],
        Policy::default(),
    )
    .await;
    let response = fixture.request(false).await;
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(response.text().await.unwrap(), "{\"ok\":true}");
    assert_eq!(fixture.seen(), ["Bearer fake-a", "Bearer fake-b"]);
    assert_eq!(
        fixture.rt.store().stats(),
        AttemptStats {
            success: 1,
            failure: 1,
            cancelled: 0
        }
    );

    let fixture = Fixture::new(
        Mode::Quota,
        &[serde_json::json!({}), serde_json::json!({})],
        Policy::default(),
    )
    .await;
    let response = fixture.request(false).await;
    assert_eq!(response.status().as_u16(), 429);
    let retry: u64 = response.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(
        (101..=130).contains(&retry),
        "expected the second account's hint, got {retry}"
    );
    assert!(
        response.text().await.unwrap().contains("second quota"),
        "preserve last upstream error"
    );
    assert_eq!(fixture.seen(), ["Bearer fake-a", "Bearer fake-b"]);
    let response = fixture.request(false).await;
    assert_eq!(response.status().as_u16(), 429);
    // The Claude executor adds Go's 1-30s reset fuzz to the 1s upstream hint
    // (claude_ratelimit.go), so the cooldown is max(10s floor, 2..=31s), ceiled.
    let retry_after: u64 = response.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(
        (10..=31).contains(&retry_after),
        "scheduler cooldown, got {retry_after}"
    );
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("All credentials for model claude-sonnet-5 are cooling down")
    );
    assert_eq!(fixture.seen().len(), 2, "cooling credentials never reach upstream");
}

#[tokio::test]
async fn scoped_quota_stop_preserves_the_errors_hint() {
    for stream in [false, true] {
        for action in ["stop", "stop-and-cooldown"] {
            let first = serde_json::json!({"request_scoped_errors": [
                {"status": 429, "action": action, "match": ["quota"]}
            ]});
            let fixture = Fixture::new(
                Mode::FirstLimited("1"),
                &[first, serde_json::json!({})],
                Policy::default(),
            )
            .await;
            let response = fixture.request(stream).await;
            assert_eq!(response.status().as_u16(), 429);
            assert_eq!(fixture.seen(), ["Bearer fake-a"]);
            let retry: u64 = response.headers()["retry-after"].to_str().unwrap().parse().unwrap();
            assert!((2..=31).contains(&retry), "{action}: {retry}");
            assert!(response.text().await.unwrap().contains("quota"));
        }
    }
}

#[tokio::test]
async fn scheduler_backoff_and_probe_windows_are_not_reset_hints() {
    for stream in [false, true] {
        let fixture = Fixture::new(Mode::NoReset, &[serde_json::json!({})], Policy::default()).await;
        let response = fixture.request(stream).await;
        assert_eq!(response.status().as_u16(), 429);
        assert!(response.headers().get("retry-after").is_none());

        // The default scheduler probes after an hour, before the actual reset.
        let fixture = Fixture::new(Mode::FirstLimited("7200"), &[serde_json::json!({})], Policy::default()).await;
        let response = fixture.request(stream).await;
        assert_eq!(response.status().as_u16(), 429);
        let retry: u64 = response.headers()["retry-after"].to_str().unwrap().parse().unwrap();
        assert!((7201..=7230).contains(&retry), "{retry}");
    }
}

#[tokio::test]
async fn successful_failover_does_not_inherit_the_first_accounts_cooldown() {
    let fixture = Fixture::new(
        Mode::FirstLimited("1"),
        &[serde_json::json!({}), serde_json::json!({})],
        Policy::default(),
    )
    .await;
    let response = fixture.request(false).await;
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(fixture.seen(), ["Bearer fake-a", "Bearer fake-b"]);
    assert!(response.headers().get("retry-after").is_none());
}

#[tokio::test]
async fn cap_is_per_round_and_skipped_credentials_age_by_round() {
    let policy = Policy {
        max_retry_credentials: 1,
        ..Default::default()
    };
    let fixture = Fixture::new(
        Mode::FirstFails,
        &[
            serde_json::json!({"request_retry":0,"disable_cooling":true}),
            serde_json::json!({"request_retry":0}),
            serde_json::json!({"request_retry":1}),
        ],
        policy,
    )
    .await;
    let response = fixture.request(false).await;
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        fixture.seen(),
        ["Bearer fake-a", "Bearer fake-c"],
        "b cannot join round 1 despite never being tried"
    );

    let fixture = Fixture::new(
        Mode::FirstFails,
        &[serde_json::json!({}), serde_json::json!({})],
        Policy {
            max_retry_credentials: 1,
            request_retry: 1,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        fixture.request(false).await.status().as_u16(),
        200,
        "zero max wait allows immediate round with untried b"
    );
    assert_eq!(fixture.seen(), ["Bearer fake-a", "Bearer fake-b"]);

    let fixture = Fixture::new(
        Mode::FirstFails,
        &[serde_json::json!({})],
        Policy {
            request_retry: 3,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(fixture.request(false).await.status().as_u16(), 503);
    assert_eq!(
        fixture.seen().len(),
        1,
        "zero max wait prohibits positive cooldown wait"
    );
}

#[tokio::test]
async fn stop_continue_and_force_cooldown_are_independent() {
    let rule = |action| serde_json::json!({"request_scoped_errors":[{"status":400,"match":["payload"],"action":action}],"disable_cooling":true});
    for (action, expected_status, expected_attempts) in [
        ("stop", 400, 1),
        ("continue", 200, 2),
        ("stop-and-cooldown", 400, 1),
        ("continue-and-cooldown", 200, 2),
    ] {
        let fixture = Fixture::new(
            Mode::RequestFault,
            &[rule(action), serde_json::json!({})],
            Policy::default(),
        )
        .await;
        assert_eq!(
            fixture.request(false).await.status().as_u16(),
            expected_status,
            "{action}"
        );
        assert_eq!(fixture.seen().len(), expected_attempts, "{action}");
        let selection = cpa_server::runtime::Selection {
            provider: "claude".into(),
            model: "claude-sonnet-5".into(),
            exclude: vec!["b".into()],
            ..Default::default()
        };
        assert_eq!(
            fixture.rt.store().select(selection).is_none(),
            action.ends_with("and-cooldown"),
            "{action}"
        );
    }
}

#[tokio::test]
async fn transport_and_precommit_faults_fail_over_without_poisoning() {
    for mode in [Mode::Transport, Mode::BeforeCommit] {
        let fixture = Fixture::new(mode, &[serde_json::json!({}), serde_json::json!({})], Policy::default()).await;
        for _ in 0..2 {
            let response = fixture.request(matches!(mode, Mode::BeforeCommit)).await;
            assert_eq!(response.status().as_u16(), 200);
            let text = response.text().await.unwrap();
            assert!(!text.contains("partial"));
        }
        assert_eq!(
            fixture.seen(),
            ["Bearer fake-a", "Bearer fake-b", "Bearer fake-a", "Bearer fake-b"]
        );
        assert_eq!(
            fixture.rt.store().stats(),
            AttemptStats {
                success: 2,
                failure: 2,
                cancelled: 0
            }
        );
    }
}

#[tokio::test]
async fn postcommit_stream_fault_is_terminal_and_never_replayed() {
    let fixture = Fixture::new(
        Mode::AfterCommit,
        &[serde_json::json!({}), serde_json::json!({})],
        Policy {
            request_retry: 3,
            ..Default::default()
        },
    )
    .await;
    let response = fixture.request(true).await;
    assert_eq!(response.status().as_u16(), 200);
    // Headers prove the first event committed; only then cut the upstream stream.
    fixture.mock.break_stream.notify_one();
    let text = response.text().await.unwrap();
    assert!(text.starts_with("data: committed\n\n"));
    assert!(text.contains("event: error\n"));
    assert!(!text.contains("recovered"));
    assert_eq!(fixture.seen(), ["Bearer fake-a"]);
    assert_eq!(
        fixture.rt.store().stats(),
        AttemptStats {
            success: 0,
            failure: 1,
            cancelled: 0
        }
    );
}

/// Go conductor_stream.go and conductor_execution.go: a bootstrap failure that a
/// request-scoped rule stops comes back as an error, not as a stream, so the handler's
/// `bootstrap-retries` never re-run it; an unstopped one is re-run.
#[tokio::test]
async fn stopped_bootstrap_failure_skips_bootstrap_retries() {
    let calls = Arc::new(Mutex::new(0));
    let failed = r#"data: {"type":"response.failed","response":{"error":{"type":"server_error","status":503,"message":"boom"}}}"#;
    let app = axum::Router::new()
        .fallback(move |State(calls): State<Arc<Mutex<usize>>>| async move {
            *calls.lock().unwrap() += 1;
            ([("content-type", "text/event-stream")], format!("{failed}\n\n")).into_response()
        })
        .with_state(calls.clone());
    let (upstream_url, upstream) = serve(app).await;
    let stop = serde_json::json!([{"status":503,"match":["boom"],"action":"stop"}]);
    for (rules, expected_calls) in [(Some(stop), 1), (None, 2)] {
        *calls.lock().unwrap() = 0;
        let mut metadata = serde_json::json!({"type":"codex","disable_cooling":true});
        if let Some(rules) = &rules {
            metadata["request_scoped_errors"] = rules.clone();
        }
        let mut credential = Credential::from_file(
            Path::new("/mock"),
            &Path::new("/mock").join("codex.json"),
            metadata.as_object().unwrap().clone(),
        )
        .unwrap();
        for (k, v) in [
            ("api_key", "sk-fake"),
            ("base_url", upstream_url.as_str()),
            ("auth_kind", "apikey"),
        ] {
            credential.attributes.insert(k.into(), v.into());
        }
        let config = "routing:\n  retry:\n    request-retry: 0\nrequests:\n  streaming:\n    bootstrap-retries: 1\n";
        let rt = Arc::new(cpa_server::testing::runtime(
            Config::parse(config).unwrap(),
            vec![cpa_server::testing::local(credential)],
            Executors {
                claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
                codex: Default::default(),
                devices: Default::default(),
                openai: Default::default(),
                google: Default::default(),
            },
        ));
        let (url, proxy) = serve(router(rt)).await;
        let response = wreq::Client::new()
            .post(format!("{url}/v1/responses"))
            .body(r#"{"model":"gpt-6-luna","stream":true,"input":"hi"}"#)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let text = response.text().await.unwrap();
        assert_eq!(status, 503, "{text}");
        assert_eq!(*calls.lock().unwrap(), expected_calls, "rules {rules:?}");
        proxy.abort();
    }
    upstream.abort();
}

/// Seconds left on each of `id`'s cooldowns, rounded to the nearest second.
fn cooldown_seconds(fixture: &Fixture, id: &str) -> Vec<u64> {
    let cooldowns = fixture.rt.store().cooldowns(id);
    cooldowns
        .iter()
        .map(|c| c.remaining.as_secs_f64().round() as u64)
        .collect()
}

#[tokio::test]
async fn credit_balance_400_cools_the_credential_and_fails_over() {
    let two = [serde_json::json!({}), serde_json::json!({})];
    for stream in [false, true] {
        let fixture = Fixture::new(Mode::CreditBalance, &two, Policy::default()).await;
        let response = fixture.request(stream).await;
        assert_eq!(response.status().as_u16(), 200, "stream {stream}");
        assert!(!response.text().await.unwrap().contains("credit balance"));
        assert_eq!(fixture.seen(), ["Bearer fake-a", "Bearer fake-b"], "stream {stream}");
        // Go's payment_required wait.
        assert_eq!(cooldown_seconds(&fixture, "a"), [1800], "stream {stream}");
        // The cooled account is not asked again.
        assert_eq!(fixture.request(stream).await.status().as_u16(), 200);
        assert_eq!(fixture.seen()[2..], ["Bearer fake-b"], "stream {stream}");
    }
}

#[tokio::test]
async fn credit_balance_with_no_credential_left_returns_the_upstream_error() {
    for stream in [false, true] {
        let two = [serde_json::json!({}), serde_json::json!({})];
        let fixture = Fixture::new(Mode::NoCredit, &two, Policy::default()).await;
        let response = fixture.request(stream).await;
        assert_eq!(response.status().as_u16(), 400, "stream {stream}");
        assert!(
            response
                .text()
                .await
                .unwrap()
                .contains("Your credit balance is too low")
        );
        assert_eq!(fixture.seen(), ["Bearer fake-a", "Bearer fake-b"], "stream {stream}");
        // Both are cooling, as after a 402: nothing is sent upstream.
        let response = fixture.request(stream).await;
        assert_eq!(response.status().as_u16(), 503, "stream {stream}");
        assert!(response.text().await.unwrap().contains("auth_unavailable"));
        assert_eq!(fixture.seen().len(), 2, "stream {stream}");
    }
}

#[tokio::test]
async fn credit_balance_fails_over_with_cooling_disabled() {
    let off = serde_json::json!({"disable_cooling":true});
    let policy = Policy {
        session_affinity: true,
        ..Policy::default()
    };
    let fixture = Fixture::new(Mode::CreditBalance, &[off, serde_json::json!({})], policy).await;
    let request = || {
        wreq::Client::new()
            .post(format!("{}/v1/messages", fixture.url))
            .header("x-session-id", "one-conversation")
            .body(r#"{"model":"claude-sonnet-5"}"#)
            .send()
    };
    assert_eq!(request().await.unwrap().status().as_u16(), 200);
    assert_eq!(fixture.seen(), ["Bearer fake-a", "Bearer fake-b"]);
    assert!(cooldown_seconds(&fixture, "a").is_empty());
    // The session is rebound, so the exhausted account is not asked again.
    assert_eq!(request().await.unwrap().status().as_u16(), 200);
    assert_eq!(fixture.seen()[2..], ["Bearer fake-b"]);
}

/// An explicit `request-scoped-errors` rule decides before the built-in rule.
#[tokio::test]
async fn credit_balance_follows_request_scoped_error_rules() {
    for (action, expected_status, expected_attempts, cooled) in [
        ("stop", 400, 1, false),
        ("continue", 200, 2, false),
        ("stop-and-cooldown", 400, 1, true),
        ("continue-and-cooldown", 200, 2, true),
    ] {
        let rule = serde_json::json!({"disable_cooling":true,
            "request_scoped_errors":[{"status":400,"match":["credit balance"],"action":action}]});
        let fixture = Fixture::new(Mode::CreditBalance, &[rule, serde_json::json!({})], Policy::default()).await;
        let status = fixture.request(false).await.status().as_u16();
        assert_eq!(status, expected_status, "{action}");
        assert_eq!(fixture.seen().len(), expected_attempts, "{action}");
        let expected: &[u64] = if cooled { &[1800] } else { &[] };
        assert_eq!(cooldown_seconds(&fixture, "a"), expected, "{action}");
    }
}

#[tokio::test]
async fn another_invalid_request_error_still_does_not_fail_over() {
    let two = [serde_json::json!({}), serde_json::json!({})];
    let fixture = Fixture::new(Mode::OtherFault, &two, Policy::default()).await;
    let response = fixture.request(false).await;
    assert_eq!(response.status().as_u16(), 400);
    assert!(response.text().await.unwrap().contains("at least one message"));
    assert_eq!(fixture.seen(), ["Bearer fake-a"]);
    assert!(cooldown_seconds(&fixture, "a").is_empty());
}

#[tokio::test]
async fn credit_balance_count_tokens_fails_over() {
    let kimi = serde_json::json!({"type":"kimi"});
    let fixture = Fixture::new(Mode::CreditBalance, &[kimi.clone(), kimi], Policy::default()).await;
    let response = wreq::Client::new()
        .post(format!("{}/v1/messages/count_tokens", fixture.url))
        .body(r#"{"model":"kimi-k2.5","messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    assert_eq!(status, 200, "{text}");
    assert_eq!(fixture.seen(), ["Bearer fake-a", "Bearer fake-b"]);
    assert_eq!(cooldown_seconds(&fixture, "a"), [1800]);
}
