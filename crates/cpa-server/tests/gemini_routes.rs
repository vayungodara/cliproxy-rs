//! Gemini API keys and native Interactions keys through the real router, runtime,
//! registry and executor, against a local mock upstream. Byte-level parity with Go is
//! checked in cpa-exec (gemini_tests.rs); this proves the wiring: config credentials,
//! alias routing, the `/v1beta` handlers writing the executor's stream bytes verbatim,
//! and the Interactions route reaching the Interactions credential.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use cpa_core::config::Config;
use cpa_exec::Executors;
use cpa_exec::claude::ClaudeExecutor;
use cpa_server::router;

/// Path with query, the upstream API key header, the Api-Revision header and the body.
type Seen = Mutex<Vec<(String, Option<String>, Option<String>, String, Option<String>)>>;

const ANSWER: &str = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP"}],"usageMetadata":{"totalTokenCount":4}}"#;
const CHUNK: &str =
    r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"he"}]}}],"usageMetadata":{"totalTokenCount":2}}"#;
const INTERACTION: &str = r#"{"id":"int_1","status":"completed","outputs":[{"type":"text","text":"ok"}]}"#;

async fn upstream(State(seen): State<Arc<Seen>>, req: Request) -> Response {
    let path = req.uri().path_and_query().map(|p| p.to_string()).unwrap_or_default();
    let (key, revision, session) = {
        let header = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        (header("x-goog-api-key"), header("api-revision"), header("x-session"))
    };
    let body = axum::body::to_bytes(req.into_body(), usize::MAX).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    seen.lock()
        .unwrap()
        .push((path.clone(), key, revision, body.clone(), session));
    if path.contains(":streamGenerateContent") {
        let sse = format!("data: {CHUNK}\n\ndata: {ANSWER}\n\n");
        return ([("content-type", "text/event-stream")], Bytes::from(sse)).into_response();
    }
    if path.contains(":countTokens") {
        return (
            [("content-type", "application/json")],
            r#"{"totalTokens":7,"promptTokensDetails":[{"modality":"TEXT","tokenCount":7}]}"#,
        )
            .into_response();
    }
    if path.ends_with("/interactions") {
        if body.contains(r#""stream":true"#) {
            let sse = "event: interaction.created\ndata: {\"event_type\":\"interaction.created\"}\n\n: ping\n\nevent: done\ndata: [DONE]\n\n";
            return ([("content-type", "text/event-stream")], sse).into_response();
        }
        return ([("content-type", "application/json")], INTERACTION).into_response();
    }
    ([("content-type", "application/json")], ANSWER).into_response()
}

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn proxy() -> (String, Arc<Seen>) {
    let seen = Arc::new(Seen::default());
    let up = serve(axum::Router::new().fallback(upstream).with_state(seen.clone())).await;
    (proxy_to(&up).await, seen)
}

/// A private `auth-dir` line: without one, credential loading reads the real
/// `~/.cli-proxy-api`.
fn auth_dir_line() -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cpa-gemini-routes-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    format!("auth-dir: {}\n", dir.display())
}

/// The router with Gemini and Interactions keys whose base URL is `up`.
async fn proxy_to(up: &str) -> String {
    serve(router(runtime_to(up))).await
}

fn runtime_to(up: &str) -> Arc<cpa_server::Runtime> {
    let config = Config::parse(&format!(
        "{}access:\n  api-keys: [client-key]\napi-keys:\n  gemini:\n    - base-url: {up}/\n      headers:\n        X-Session: \"s-$CPA-SESSION-ID\"\n      models:\n        - name: gemini-2.5-flash\n          alias: flash\n      keys:\n        - api-key: AIza-fake-upstream\n  interactions:\n    - base-url: {up}\n      models:\n        - name: gemini-3-pro-preview\n          alias: native-pro\n      keys:\n        - api-key: AIza-fake-interactions\n",
        auth_dir_line()
    ))
    .unwrap();
    let credentials = cpa_core::config::credentials::from_config(&config);
    let executors = Executors {
        claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
        codex: Default::default(),
        devices: Default::default(),
        openai: Default::default(),
        google: Default::default(),
    };
    Arc::new(cpa_server::testing::runtime(config, credentials, executors))
}

async fn post(url: &str, path: &str, body: &str) -> (u16, String, String) {
    let res = wreq::Client::new()
        .post(format!("{url}{path}"))
        .header("authorization", "Bearer client-key")
        .header("content-type", "application/json")
        .body(body.to_owned())
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let content_type = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    (status, content_type, res.text().await.unwrap())
}

const HI: &str = r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;

#[tokio::test]
async fn generate_content_routes_alias_to_gemini_key() {
    let (url, seen) = proxy().await;
    let (status, content_type, text) = post(&url, "/v1beta/models/flash:generateContent", HI).await;
    assert_eq!(status, 200, "{text}");
    assert!(content_type.starts_with("application/json"), "{content_type}");
    assert_eq!(text, ANSWER, "Gemini responses pass through");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let (path, key, _, body, session) = &seen[0];
    assert_eq!(path, "/v1beta/models/gemini-2.5-flash:generateContent");
    // Without an explicit client session, $CPA-SESSION-ID is the derived canonical
    // session the conductor binds (Go syncMetadataSessionToContext).
    assert!(
        session.as_deref().is_some_and(|s| s.starts_with("s-derived:ctx:v1:")),
        "{session:?}"
    );
    assert_eq!(
        key.as_deref(),
        Some("AIza-fake-upstream"),
        "the client key never reaches the upstream"
    );
    assert!(body.contains(r#""model":"gemini-2.5-flash""#), "{body}");
}

#[tokio::test]
async fn stream_generate_content_writes_executor_bytes() {
    let (url, seen) = proxy().await;
    let (status, content_type, text) = post(&url, "/v1beta/models/flash:streamGenerateContent?alt=sse", HI).await;
    assert_eq!(status, 200, "{text}");
    assert!(content_type.starts_with("text/event-stream"), "{content_type}");
    // Non-terminal usage moves to cpaUsageMetadata; the terminal chunk keeps it.
    let first = CHUNK.replace(
        r#","usageMetadata":{"totalTokenCount":2}"#,
        r#","cpaUsageMetadata":{"totalTokenCount":2}"#,
    );
    assert_eq!(text, format!("data: {first}\n\ndata: {ANSWER}\n\n"));
    assert_eq!(
        seen.lock().unwrap()[0].0,
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
    );

    // With another `alt`, chunks are written bare and the upstream gets `$alt`.
    let (status, _, text) = post(&url, "/v1beta/models/flash:streamGenerateContent?alt=json", HI).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(text, format!("{first}{ANSWER}"));
    assert_eq!(
        seen.lock().unwrap()[1].0,
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent?$alt=json"
    );
}

#[tokio::test]
async fn count_tokens_reaches_gemini_key() {
    let (url, seen) = proxy().await;
    let (status, _, text) = post(&url, "/v1beta/models/flash:countTokens", HI).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""totalTokens":7"#), "{text}");
    assert_eq!(seen.lock().unwrap()[0].0, "/v1beta/models/gemini-2.5-flash:countTokens");
}

#[tokio::test]
async fn interactions_route_uses_interactions_key() {
    let (url, seen) = proxy().await;
    let (status, _, text) = post(&url, "/v1beta/interactions", r#"{"model":"native-pro","input":"hi"}"#).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(text, INTERACTION);
    let (path, key, revision, body, _) = seen.lock().unwrap()[0].clone();
    assert_eq!(path, "/v1beta/interactions");
    assert_eq!(key.as_deref(), Some("AIza-fake-interactions"));
    assert_eq!(revision.as_deref(), Some("2026-05-20"));
    assert_eq!(body, r#"{"model":"gemini-3-pro-preview","input":"hi"}"#);

    let (status, content_type, text) = post(
        &url,
        "/v1beta/interactions",
        r#"{"model":"native-pro","input":"hi","stream":true}"#,
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert!(content_type.starts_with("text/event-stream"), "{content_type}");
    assert_eq!(
        text,
        "event: interaction.created\ndata: {\"event_type\":\"interaction.created\"}\n\ndata: : ping\n\nevent: done\ndata: [DONE]\n\n"
    );
}

/// A Vertex API key through the router: alias routing to the key's models and the
/// `/v1/publishers/google/models` path under its base URL.
#[tokio::test]
async fn vertex_api_key_routes_alias() {
    let seen = Arc::new(Seen::default());
    let up = serve(axum::Router::new().fallback(upstream).with_state(seen.clone())).await;
    let config = Config::parse(&format!(
        "{}access:\n  api-keys: [client-key]\napi-keys:\n  vertex:\n    - base-url: {up}/api\n      models:\n        - name: gemini-2.5-flash\n          alias: vflash\n      keys:\n        - api-key: vk-fake\n",
        auth_dir_line()
    ))
    .unwrap();
    let credentials = cpa_core::config::credentials::from_config(&config);
    let executors = Executors {
        claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
        codex: Default::default(),
        devices: Default::default(),
        openai: Default::default(),
        google: Default::default(),
    };
    let rt = Arc::new(cpa_server::testing::runtime(config, credentials, executors));
    let url = serve(router(rt)).await;
    let (status, _, text) = post(&url, "/v1beta/models/vflash:generateContent", HI).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(text, ANSWER);
    let (path, key, _, body, _) = seen.lock().unwrap()[0].clone();
    assert_eq!(
        path,
        "/api/v1/publishers/google/models/gemini-2.5-flash:generateContent"
    );
    assert_eq!(key.as_deref(), Some("vk-fake"));
    assert!(body.contains(r#""model":"gemini-2.5-flash""#), "{body}");
}

/// Go 2d5351b3 TestInteractionsVertexModelUsesNativeInteractionsEndpoint: an
/// Interactions request for a Vertex key with `interactions: true` reaches Vertex's
/// native Interactions endpoint with the client's input.
#[tokio::test]
async fn vertex_interactions_key_uses_native_endpoint() {
    let seen = Arc::new(Seen::default());
    let up = serve(axum::Router::new().fallback(upstream).with_state(seen.clone())).await;
    let config = Config::parse(&format!(
        "{}access:\n  api-keys: [client-key]\napi-keys:\n  vertex:\n    - base-url: {up}/api\n      models:\n        - name: gemini-3.8-flash\n      keys:\n        - api-key: vk-fake\n          interactions: true\n",
        auth_dir_line()
    ))
    .unwrap();
    let credentials = cpa_core::config::credentials::from_config(&config);
    let executors = Executors {
        claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
        codex: Default::default(),
        devices: Default::default(),
        openai: Default::default(),
        google: Default::default(),
    };
    let rt = Arc::new(cpa_server::testing::runtime(config, credentials, executors));
    let url = serve(router(rt)).await;
    let (status, _, text) = post(
        &url,
        "/v1beta/interactions",
        r#"{"model":"gemini-3.8-flash","input":"hi vertex"}"#,
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(text, INTERACTION);
    let (path, key, _, body, _) = seen.lock().unwrap()[0].clone();
    assert_eq!(path, "/api/v1beta1/interactions");
    assert_eq!(key.as_deref(), Some("vk-fake"));
    assert!(body.contains(r#""input":"hi vertex""#), "{body}");
}

/// Replays one scripted upstream answer (status, headers, body) to every request.
async fn scripted(reply: &serde_json::Value) -> String {
    let status = reply["status"].as_u64().unwrap() as u16;
    let headers: Vec<(String, String)> = reply["headers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| (h[0].as_str().unwrap().to_owned(), h[1].as_str().unwrap().to_owned()))
        .collect();
    let body = reply["body"].as_str().unwrap().to_owned();
    let app = axum::Router::new().fallback(move || {
        let (headers, body) = (headers.clone(), body.clone());
        async move {
            let mut response = Response::new(axum::body::Body::from(body));
            *response.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
            for (name, value) in headers {
                response.headers_mut().append(
                    axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    value.parse().unwrap(),
                );
            }
            response
        }
    });
    serve(app).await
}

/// Go 7f2f17d7: a Gemini MALFORMED_FUNCTION_CALL reaches a Claude stream as one `error`
/// event; the 502 that ends the executor's stream writes no second one.
#[tokio::test]
async fn claude_stream_malformed_function_call_writes_one_error_event() {
    let chunk = r#"{"candidates":[{"content":{"role":"model","parts":[]},"finishReason":"MALFORMED_FUNCTION_CALL","index":0}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":2,"totalTokenCount":5}}"#;
    let up = scripted(&serde_json::json!({
        "status": 200,
        "headers": [["Content-Type", "text/event-stream"]],
        "body": format!("data: {chunk}\n\n"),
    }))
    .await;
    let url = proxy_to(&up).await;
    let body = r#"{"model":"flash","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let (status, _, text) = post(&url, "/v1/messages", body).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(text.matches("event: error").count(), 1, "{text}");
    assert!(text.contains(r#""type":"api_error""#), "{text}");
}

/// A client that goes away mid-stream while the upstream holds its stream open: Go's
/// scanner fails with `context canceled`, which the usage record carries as a 499 without
/// tokens (cpa-exec replays the Go recordings of each case).
#[tokio::test]
async fn client_drop_mid_stream_records_context_canceled() {
    let app = axum::Router::new().fallback(|| async {
        let first =
            futures_util::stream::once(async { Ok::<_, std::io::Error>(Bytes::from(format!("data: {CHUNK}\n\n"))) });
        let body =
            axum::body::Body::from_stream(futures_util::StreamExt::chain(first, futures_util::stream::pending()));
        ([("content-type", "text/event-stream")], body).into_response()
    });
    let rt = runtime_to(&serve(app).await);
    let queue = rt.usage_queue();
    queue.configure(
        true,
        &Config::parse("observability: {usage: {usage-statistics-enabled: true}}\n").unwrap(),
    );
    let url = serve(router(rt.clone())).await;
    let res = wreq::Client::new()
        .post(format!("{url}/v1beta/models/flash:streamGenerateContent?alt=sse"))
        .header("authorization", "Bearer client-key")
        .body(HI)
        .send()
        .await
        .unwrap();
    let mut chunks = res.bytes_stream();
    let first = futures_util::StreamExt::next(&mut chunks).await.unwrap().unwrap();
    assert!(first.starts_with(b"data: "), "{first:?}");
    drop(chunks);
    let mut records = Vec::new();
    for _ in 0..200 {
        records = queue.pop_oldest(10);
        if !records.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(records.len(), 1, "one attempt");
    let got: serde_json::Value = serde_json::from_slice(&records[0]).unwrap();
    assert_eq!(got["failed"], true, "{got}");
    assert_eq!(got["fail"]["status_code"], 499, "{got}");
    assert_eq!(got["fail"]["body"], "context canceled", "{got}");
    assert_eq!(got["tokens"]["total_tokens"], 0, "{got}");
}

/// The `usage_*` scenarios of the Go executor fixtures through the real router: the
/// record the usage queue stores must carry the tokens, response model and translated
/// reasoning effort Go's `UsageReporter` published for the same upstream answer. The
/// executors report upstream payloads (`ExecRequest::usage`); without them the server
/// would parse the translated client response instead.
#[tokio::test]
async fn usage_records_match_go() {
    // Each base recording with its v8.0.35 recordings replacing or adding scenarios.
    let fixtures = [
        (
            include_str!("../../cpa-exec/tests/fixtures/gemini_go.json"),
            include_str!("../../cpa-exec/tests/fixtures/gemini_go_v8.0.35.json"),
        ),
        (
            include_str!("../../cpa-exec/tests/fixtures/vertex_go.json"),
            include_str!("../../cpa-exec/tests/fixtures/vertex_go_v8.0.35.json"),
        ),
    ];
    let mut ran = 0;
    for (base, newer) in fixtures {
        let mut fixture: serde_json::Value = serde_json::from_str(base).unwrap();
        let newer: serde_json::Value = serde_json::from_str(newer).unwrap();
        let cases = fixture["scenarios"].as_array_mut().unwrap();
        for case in newer["scenarios"].as_array().unwrap() {
            match cases.iter_mut().find(|c| c["name"] == case["name"]) {
                Some(slot) => *slot = case.clone(),
                None => cases.push(case.clone()),
            }
        }
        for s in fixture["scenarios"].as_array().unwrap() {
            let name = s["name"].as_str().unwrap();
            if !name.starts_with("usage_") {
                continue;
            }
            // A scenario Go answers before any upstream request has no reply.
            let up = match s.get("upstream").or_else(|| s["replies"].get(0)) {
                Some(reply) => scripted(reply).await,
                None => "http://127.0.0.1:1".to_owned(),
            };
            let config = format!(
                "{}access:\n  api-keys: [client-key]\n{}",
                auth_dir_line(),
                s["config"]
                    .as_str()
                    .unwrap()
                    .replace("UPSTREAM", up.trim_start_matches("http://"))
            );
            let config = Config::parse(&config).unwrap();
            let credentials = cpa_core::config::credentials::from_config(&config);
            let executors = Executors {
                claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
                codex: Default::default(),
                devices: Default::default(),
                openai: Default::default(),
                google: Default::default(),
            };
            let rt = Arc::new(cpa_server::testing::runtime(config, credentials, executors));
            let queue = rt.usage_queue();
            queue.configure(
                true,
                &Config::parse("observability: {usage: {usage-statistics-enabled: true}}\n").unwrap(),
            );
            let url = serve(router(rt.clone())).await;
            let path = match s["source"].as_str().unwrap() {
                "openai" => "/v1/chat/completions",
                "claude" => "/v1/messages",
                "openai-response" => "/v1/responses",
                other => panic!("{name}: no route for {other}"),
            };
            let (status, _, text) = post(&url, path, s["payload"].as_str().unwrap()).await;
            // A stream's error comes after its 200 status line.
            let want_status = match s["error"]["status"].as_u64() {
                Some(status) if s["op"] == "execute" => status as u16,
                _ => 200,
            };
            assert_eq!(status, want_status, "{name}: {text}");
            let mut records = Vec::new();
            for _ in 0..50 {
                records = queue.pop_oldest(10);
                if !records.is_empty() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert_eq!(records.len(), 1, "{name}: one attempt");
            let got: serde_json::Value = serde_json::from_slice(&records[0]).unwrap();
            let want = &s["usage"];
            for field in [
                "input_tokens",
                "output_tokens",
                "reasoning_tokens",
                "cached_tokens",
                "cache_read_tokens",
                "cache_creation_tokens",
                "total_tokens",
            ] {
                assert_eq!(got["tokens"][field], want[field], "{name}: {field}");
            }
            let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
            assert_eq!(
                text(&got["response_model"]),
                text(&want["response_model"]),
                "{name}: response_model"
            );
            assert_eq!(got["failed"], want["failed"], "{name}: failed");
            // Recorded since d9451cb6: the executor identity, which picks the token rule.
            if let Some(executor_type) = want.get("executor_type") {
                assert_eq!(&got["executor_type"], executor_type, "{name}: executor_type");
                assert_eq!(got["model"], want["model"], "{name}: model");
                assert_eq!(got["token_breakdown"]["quality"], want["quality"], "{name}: quality");
            }
            // Go's Interactions paths never set a translated effort: the record keeps the
            // conductor's context value (the client's effort), which the executor-level
            // generator does not bind. The Gemini and Vertex paths replace it.
            if s["provider"].as_str() != Some("gemini-interactions") {
                assert_eq!(
                    text(&got["reasoning_effort"]),
                    text(&want["reasoning_effort"]),
                    "{name}: reasoning_effort"
                );
            }
            ran += 1;
        }
    }
    assert_eq!(ran, 13, "usage scenarios in the Go fixtures");
}

/// With session affinity, a Gemini body nested far deeper than any conversation is
/// served without its message prefix (the server does not overflow its stack), while a
/// plain one gets an LCP session.
#[tokio::test]
async fn deeply_nested_body_skips_prefix_matching() {
    let seen = Arc::new(Seen::default());
    let up = serve(axum::Router::new().fallback(upstream).with_state(seen.clone())).await;
    // A private auth-dir: without one, credential loading reads the real ~/.cli-proxy-api.
    let auth_dir = std::env::temp_dir().join(format!("cpa-gemini-deep-auths-{}", std::process::id()));
    std::fs::create_dir_all(&auth_dir).unwrap();
    let config = Config::parse(&format!(
        "auth-dir: {}\naccess:\n  api-keys: [client-key]\nrouting:\n  session-affinity: true\napi-keys:\n  gemini:\n    - base-url: {up}/\n      headers:\n        X-Session: \"s-$CPA-SESSION-ID\"\n      models:\n        - name: gemini-2.5-flash\n          alias: flash\n      keys:\n        - api-key: AIza-fake-upstream\n",
        auth_dir.display()
    ))
    .unwrap();
    let credentials = cpa_core::config::credentials::load(&config);
    let executors = Executors {
        claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
        codex: Default::default(),
        devices: Default::default(),
        openai: Default::default(),
        google: Default::default(),
    };
    let rt = Arc::new(cpa_server::testing::runtime(config, credentials, executors));
    let url = serve(router(rt)).await;
    // Deep enough to overflow unbounded extraction, shallow enough for the derived ID.
    let levels = 1000;
    let deep = format!(
        r#"{{"contents":[{{"role":"user","parts":{}{{"text":"hi"}}{}}}]}}"#,
        "[".repeat(levels),
        "]".repeat(levels)
    );
    let (status, _, text) = post(&url, "/v1beta/models/flash:generateContent", &deep).await;
    assert_eq!(status, 200, "{text}");
    let (status, _, text) = post(&url, "/v1beta/models/flash:generateContent", HI).await;
    assert_eq!(status, 200, "{text}");
    let sessions: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.4.clone().unwrap_or_default())
        .collect();
    assert_eq!(sessions.len(), 2);
    assert!(!sessions[0].starts_with("s-lcp:"), "{sessions:?}");
    assert!(sessions[1].starts_with("s-lcp:v1:"), "{sessions:?}");
}

/// Go v8.0.35: a service account whose `base_url` Go's URL parser refuses fails with the
/// parse error (naming the v8.1 ba06ec58 `global` default location) after one token exchange (`oa_sa_escaped_base` in vertex_go_v8.0.35.json); the statusless error starts no retry round and
/// cools the model, so the next request is refused without another token exchange.
#[tokio::test]
async fn vertex_openapi_refused_url_cools_the_model_without_retry_rounds() {
    let tokens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = tokens.clone();
    let up = serve(axum::Router::new().fallback(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async { r#"{"access_token":"ya29.fake-access","expires_in":3599,"token_type":"Bearer"}"# }
    }))
    .await;
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../cpa-exec/tests/fixtures/vertex_go.json")).unwrap();
    let auth_dir = auth_dir_line();
    let port = up.rsplit(':').next().unwrap().to_owned();
    let dir = auth_dir.trim().trim_start_matches("auth-dir: ").to_owned();
    let file = serde_json::json!({
        "type": "vertex",
        "project_id": "proj-1",
        "email": "svc@proj-1.iam.gserviceaccount.com",
        "openapi": true,
        // An escaped loopback host (the token mock's): even a regression that sent the
        // request could only reach the mock, where it counts as another call.
        "base_url": format!("http://%31%32%37.0.0.1:{port}/v1"),
        "service_account": {
            "type": "service_account",
            "project_id": "proj-1",
            "client_email": "svc@proj-1.iam.gserviceaccount.com",
            "private_key_id": "kid-1",
            "private_key": fixture["keys"]["pkcs1"],
            "token_uri": format!("{up}/token"),
        },
    });
    std::fs::write(format!("{dir}/vertex-sa.json"), file.to_string()).unwrap();
    let config = Config::parse(&format!(
        "{auth_dir}access:\n  api-keys: [client-key]\nrouting:\n  retry:\n    request-retry: 2\n"
    ))
    .unwrap();
    // The token endpoint is the local mock; the refused base URL never connects.
    let credentials: Vec<_> = cpa_core::config::credentials::load(&config)
        .into_iter()
        .map(cpa_server::testing::local)
        .collect();
    assert_eq!(credentials.len(), 1);
    let executors = Executors {
        claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
        codex: Default::default(),
        devices: Default::default(),
        openai: Default::default(),
        google: Default::default(),
    };
    let url = serve(router(Arc::new(cpa_server::testing::runtime(
        config,
        credentials,
        executors,
    ))))
    .await;
    let body = r#"{"model":"gemini-2.5-flash","messages":[{"role":"user","content":"hi"}]}"#;
    let parse = format!(
        r#"parse \"http://%31%32%37.0.0.1:{port}/v1/projects/proj-1/locations/global/endpoints/openapi/chat/completions\": invalid URL escape \"%31\""#
    );
    let (status, _, text) = post(&url, "/v1/chat/completions", body).await;
    assert_eq!(status, 500, "{text}");
    assert!(text.contains(&parse), "{text}");
    assert_eq!(
        tokens.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one token exchange"
    );
    let (status, _, text) = post(&url, "/v1/chat/completions", body).await;
    assert_eq!(status, 503, "{text}");
    assert!(
        text.contains("auth_unavailable") && text.contains("last upstream error: parse"),
        "{text}"
    );
    assert_eq!(
        tokens.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "no exchange for a cooled model"
    );
}

/// Go v8.1 30a7c3bd: a Vertex key's `request-scoped-errors` classify its upstream errors.
/// A 400 matching the key's `continue` rule moves the request to the next key; without
/// the rule the 400 is a request fault and reaches the client.
#[tokio::test]
async fn vertex_request_scoped_errors_continue_to_the_next_key() {
    async fn by_key(State(seen): State<Arc<Seen>>, req: Request) -> Response {
        let key = req
            .headers()
            .get("x-goog-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        seen.lock()
            .unwrap()
            .push((req.uri().path().to_owned(), key.clone(), None, String::new(), None));
        if key.as_deref() == Some("vk-first") {
            let body =
                r#"{"error":{"code":400,"message":"regional capacity_hint exhausted","status":"FAILED_PRECONDITION"}}"#;
            return (
                axum::http::StatusCode::BAD_REQUEST,
                [("content-type", "application/json")],
                body,
            )
                .into_response();
        }
        ([("content-type", "application/json")], ANSWER).into_response()
    }
    for (rule, want_status, want_keys) in [
        (
            "\n          request-scoped-errors: [{status: 400, match: [' capacity_hint '], action: ' Continue '}]",
            200,
            &["vk-first", "vk-second"][..],
        ),
        ("", 400, &["vk-first"][..]),
    ] {
        let seen = Arc::new(Seen::default());
        let up = serve(axum::Router::new().fallback(by_key).with_state(seen.clone())).await;
        let config = Config::parse(&format!(
            "{}access:\n  api-keys: [client-key]\napi-keys:\n  vertex:\n    - base-url: {up}/api\n      models:\n        - name: gemini-2.5-flash\n      keys:\n        - api-key: vk-first\n          priority: 10{rule}\n        - api-key: vk-second\n",
            auth_dir_line()
        ))
        .unwrap();
        let credentials = cpa_core::config::credentials::from_config(&config);
        let executors = Executors {
            claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
            codex: Default::default(),
            devices: Default::default(),
            openai: Default::default(),
            google: Default::default(),
        };
        let rt = Arc::new(cpa_server::testing::runtime(config, credentials, executors));
        let url = serve(router(rt)).await;
        let (status, _, text) = post(&url, "/v1beta/models/gemini-2.5-flash:generateContent", HI).await;
        assert_eq!(status, want_status, "rule {rule:?}: {text}");
        let keys: Vec<String> = seen.lock().unwrap().iter().filter_map(|s| s.1.clone()).collect();
        assert_eq!(keys, want_keys, "rule {rule:?}");
    }
}

/// A runtime with two Gemini or Vertex API keys at `up`, the first preferred, and the
/// first key's credential ID.
fn two_keys(provider: &str, up: &str) -> (Arc<cpa_server::Runtime>, String) {
    let base = if provider == "vertex" {
        format!("{up}/api")
    } else {
        format!("{up}/")
    };
    let config = Config::parse(&format!(
        "{}access:\n  api-keys: [client-key]\napi-keys:\n  {provider}:\n    - base-url: {base}\n      models:\n        - name: gemini-2.5-flash\n      keys:\n        - api-key: key-first\n          priority: 10\n        - api-key: key-second\n",
        auth_dir_line()
    ))
    .unwrap();
    let credentials = cpa_core::config::credentials::from_config(&config);
    let first = credentials
        .iter()
        .find(|c| c.attributes.get("api_key").map(String::as_str) == Some("key-first"))
        .unwrap()
        .id
        .clone();
    let executors = Executors {
        claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
        codex: Default::default(),
        devices: Default::default(),
        openai: Default::default(),
        google: Default::default(),
    };
    (
        Arc::new(cpa_server::testing::runtime(config, credentials, executors)),
        first,
    )
}

/// The upstream API key of each request, answering `key-first` with `first` (status,
/// body) and every other key with [`ANSWER`].
async fn keyed(first: (u16, String)) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let up = serve(axum::Router::new().fallback(move |req: Request| {
        let (log, first) = (log.clone(), first.clone());
        async move {
            let key = req
                .headers()
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            log.lock().unwrap().push(key.clone());
            let (status, body) = if key == "key-first" {
                first
            } else {
                (200, ANSWER.to_owned())
            };
            (
                axum::http::StatusCode::from_u16(status).unwrap(),
                [("content-type", "application/json")],
                body,
            )
                .into_response()
        }
    }))
    .await;
    (up, seen)
}

/// Go v8.1 cf07c78a: a 200 that ended with MALFORMED_FUNCTION_CALL and no output fails
/// over to the next key, and the transient 502 does not cool the first key, so the next
/// request tries it first again. v8.0.35 answered the empty 200.
#[tokio::test]
async fn zero_output_answer_fails_over_without_cooling_the_key() {
    let empty = r#"{"candidates":[{"content":{"role":"model","parts":[]},"finishReason":"MALFORMED_FUNCTION_CALL","index":0}],"usageMetadata":{"promptTokenCount":4,"totalTokenCount":4}}"#;
    for provider in ["gemini", "vertex"] {
        let (up, seen) = keyed((200, empty.to_owned())).await;
        let (rt, first) = two_keys(provider, &up);
        let url = serve(router(rt.clone())).await;
        for round in 1..=2 {
            let (status, _, text) = post(&url, "/v1beta/models/gemini-2.5-flash:generateContent", HI).await;
            assert_eq!(status, 200, "{provider} round {round}: {text}");
            assert!(text.contains(r#""text":"ok""#), "{provider} round {round}: {text}");
            assert!(
                rt.store().cooldowns(&first).is_empty(),
                "{provider}: the first key cooled"
            );
        }
        assert_eq!(
            *seen.lock().unwrap(),
            ["key-first", "key-second", "key-first", "key-second"],
            "{provider}"
        );
    }
}

/// Go v8.1 ed1c23f9: a Gemini or Vertex 429 cools the key until its RetryInfo delay,
/// where v8.0.35 backed off for one second. A stated delay past
/// `routing.cooldown.max-trusted-cooldown` (one hour by default) is cut to the bound and
/// the stated reset kept (cliproxy-rs, DIFFERENCES-FROM-GO.md).
#[tokio::test]
async fn retry_info_sets_the_cooldown_within_the_trusted_bound() {
    let hour = std::time::Duration::from_secs(3600);
    for provider in ["gemini", "vertex"] {
        for (delay, want_remaining, want_recover) in [
            ("120s", std::time::Duration::from_secs(120), None),
            ("7200s", hour, Some(2 * hour)),
        ] {
            let quota = format!(
                r#"{{"error":{{"code":429,"message":"Resource has been exhausted.","status":"RESOURCE_EXHAUSTED","details":[{{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"{delay}"}}]}}}}"#
            );
            let (up, _) = keyed((429, quota)).await;
            let (rt, first) = two_keys(provider, &up);
            let url = serve(router(rt.clone())).await;
            let (status, _, text) = post(&url, "/v1beta/models/gemini-2.5-flash:generateContent", HI).await;
            assert_eq!(status, 200, "{provider} {delay}: the second key answers: {text}");
            let cooling = rt.store().cooldowns(&first);
            let remaining = cooling
                .iter()
                .map(|c| c.remaining)
                .max()
                .expect("the 429 cools the key");
            assert!(
                remaining <= want_remaining && remaining + std::time::Duration::from_secs(30) > want_remaining,
                "{provider} {delay}: {remaining:?}"
            );
            let recover = cooling.iter().filter_map(|c| c.recover_in).max();
            match want_recover {
                None => assert_eq!(recover, None, "{provider} {delay}"),
                Some(want) => {
                    let recover = recover.expect("stated reset kept");
                    assert!(
                        recover <= want && recover + std::time::Duration::from_secs(30) > want,
                        "{provider} {delay}: {recover:?}"
                    );
                }
            }
        }
    }
}

/// Go v8.1 cf07c78a keeps the zero-output failure at 502 beside its transient code, so a
/// key's `request-scoped-errors` rule for 502 matches it: `stop` ends the request after
/// one attempt and the client gets the 502.
#[tokio::test]
async fn zero_output_answer_matches_a_502_stop_rule() {
    let empty = r#"{"candidates":[{"content":{"role":"model","parts":[]},"finishReason":"MALFORMED_FUNCTION_CALL","index":0}],"usageMetadata":{"promptTokenCount":4,"totalTokenCount":4}}"#;
    let (up, seen) = keyed((200, empty.to_owned())).await;
    let config = Config::parse(&format!(
        "{}access:\n  api-keys: [client-key]\napi-keys:\n  vertex:\n    - base-url: {up}/api\n      models:\n        - name: gemini-2.5-flash\n      keys:\n        - api-key: key-first\n          priority: 10\n          request-scoped-errors: [{{status: 502, match: [MALFORMED_FUNCTION_CALL], action: stop}}]\n        - api-key: key-second\n",
        auth_dir_line()
    ))
    .unwrap();
    let credentials = cpa_core::config::credentials::from_config(&config);
    let executors = Executors {
        claude: ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
        codex: Default::default(),
        devices: Default::default(),
        openai: Default::default(),
        google: Default::default(),
    };
    let url = serve(router(Arc::new(cpa_server::testing::runtime(
        config,
        credentials,
        executors,
    ))))
    .await;
    let (status, _, text) = post(&url, "/v1beta/models/gemini-2.5-flash:generateContent", HI).await;
    assert_eq!(status, 502, "{text}");
    assert!(
        text.contains("zero output with finishReason MALFORMED_FUNCTION_CALL"),
        "{text}"
    );
    assert_eq!(*seen.lock().unwrap(), ["key-first"]);
}
