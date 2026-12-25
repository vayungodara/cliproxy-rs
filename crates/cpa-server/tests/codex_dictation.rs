//! Codex one-shot dictation (`POST /backend-api/transcribe`, `/transcribe`) through the
//! real router, against a loopback upstream. Fake tokens only. The request shape is the
//! one openai/codex `Client::transcribe_audio` builds, plus Desktop's `language` part.
//! `request_logging` tests that neither the recording nor the transcript is logged.

use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use cpa_core::config::Config;
use cpa_core::credential::Credential;
use cpa_exec::Executors;
use cpa_exec::codex::CodexExecutor;
use cpa_exec::codex_oauth::CodexOAuth;
use cpa_server::router;

const CONTENT_TYPE: &str = "multipart/form-data; boundary=b0undary";
const UPLOAD_LIMIT: usize = 32 << 20;

#[derive(Clone)]
struct Mock {
    seen: Arc<Mutex<Vec<(String, HeaderMap, Bytes)>>>,
    answer: fn() -> Response,
}

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn credential(id: &str, meta: serde_json::Value, attrs: &[(&str, &str)]) -> Credential {
    let mut c = Credential::from_file(
        Path::new("/fake"),
        &Path::new("/fake").join(id),
        meta.as_object().unwrap().clone(),
    )
    .unwrap();
    c.attributes = attrs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
    c
}

/// An API key, which round-robin would pick first and dictation may not use.
fn api_key() -> Credential {
    credential(
        "a-key.json",
        serde_json::json!({"type":"codex"}),
        &[("api_key", "sk-FAKE"), ("auth_kind", "apikey")],
    )
}

fn oauth() -> Credential {
    credential(
        "b-oauth.json",
        serde_json::json!({"type":"codex","access_token":"at-FAKE","account_id":"acct-FAKE"}),
        &[("auth_kind", "oauth")],
    )
}

/// The proxy's URL and what the upstream, answering `answer`, received.
async fn start(credentials: Vec<Credential>, answer: fn() -> Response) -> (String, Mock) {
    let mock = Mock {
        seen: Arc::default(),
        answer,
    };
    let upstream = axum::Router::new()
        .fallback(
            |State(mock): State<Mock>, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                mock.seen.lock().unwrap().push((uri.path().to_owned(), headers, body));
                (mock.answer)()
            },
        )
        .layer(DefaultBodyLimit::disable())
        .with_state(mock.clone());
    let upstream_url = serve(upstream).await;
    let executor = CodexExecutor::with_client(wreq::Client::new(), CodexOAuth::new(wreq::Client::new()))
        .with_transcribe_url(format!("{upstream_url}/backend-api/transcribe"));
    let auth_dir = std::env::temp_dir().join(format!("cpa-dictation-{}", uuid::Uuid::new_v4()));
    let rt = Arc::new(cpa_server::testing::runtime(
        Config::parse(&format!("api-keys: [client-key]\nauth-dir: '{}'\n", auth_dir.display())).unwrap(),
        credentials,
        Executors {
            claude: cpa_exec::claude::ClaudeExecutor::new("http://127.0.0.1:1").unwrap(),
            codex: executor,
            devices: Default::default(),
            openai: Default::default(),
            google: Default::default(),
        },
    ));
    (serve(router(rt)).await, mock)
}

/// `transcribe_audio`'s body: audio that is not UTF-8 and contains CRLFs.
fn recording() -> Vec<u8> {
    [
        b"--b0undary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.webm\"\r\n".as_slice(),
        b"Content-Type: audio/webm;codecs=opus\r\n\r\n",
        b"\0\xff\x80\r\n\r\n--not-the-boundary",
        b"\r\n--b0undary\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nde\r\n--b0undary--\r\n",
    ]
    .concat()
}

fn post(proxy: &str, path: &str, body: Vec<u8>) -> wreq::RequestBuilder {
    wreq::Client::new()
        .post(format!("{proxy}{path}"))
        .header("authorization", "Bearer client-key")
        .header("content-type", CONTENT_TYPE)
        .body(body)
}

fn transcript() -> Response {
    (
        [
            ("content-type", "application/json"),
            ("x-request-id", "req-FAKE"),
            ("set-cookie", "upstream=secret"),
        ],
        r#"{"text":"Hallo Welt."}"#,
    )
        .into_response()
}

#[tokio::test]
async fn forwards_the_recording_unchanged_on_the_oauth_account() {
    let (proxy, mock) = start(vec![api_key(), oauth()], transcript).await;
    for path in ["/backend-api/transcribe", "/transcribe"] {
        let response = post(&proxy, path, recording())
            .header("user-agent", "Codex Desktop/26.1")
            .header("originator", "Codex Desktop")
            .header("chatgpt-account-id", "acct-of-the-client")
            .header("cookie", "session=client-secret")
            .header("x-api-key", "client-key")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200, "{path}");
        assert_eq!(response.headers()["content-type"], "application/json");
        assert_eq!(response.headers()["x-request-id"], "req-FAKE");
        assert!(!response.headers().contains_key("set-cookie"));
        assert_eq!(response.text().await.unwrap(), r#"{"text":"Hallo Welt."}"#);

        let (upstream_path, headers, body) = mock.seen.lock().unwrap().pop().unwrap();
        assert_eq!(upstream_path, "/backend-api/transcribe");
        assert_eq!(body, recording(), "{path}: multipart bytes unchanged");
        assert_eq!(headers["content-type"], CONTENT_TYPE);
        assert_eq!(headers["authorization"], "Bearer at-FAKE");
        assert_eq!(headers["chatgpt-account-id"], "acct-FAKE");
        assert_eq!(headers["user-agent"], "Codex Desktop/26.1");
        assert_eq!(headers["originator"], "Codex Desktop");
        for (name, value) in &headers {
            let value = String::from_utf8_lossy(value.as_bytes());
            assert!(!value.contains("client"), "client header leaked: {name}: {value}");
        }
        assert!(mock.seen.lock().unwrap().is_empty(), "one upstream request");
    }
}

#[tokio::test]
async fn refuses_before_reaching_the_upstream() {
    let (proxy, mock) = start(vec![api_key(), oauth()], transcript).await;
    let url = format!("{proxy}/backend-api/transcribe");
    let client = wreq::Client::new();
    let status = |response: wreq::Response| response.status().as_u16();

    // No key, and a ChatGPT login instead of a client key.
    let missing = client
        .post(&url)
        .header("content-type", CONTENT_TYPE)
        .body(recording())
        .send()
        .await
        .unwrap();
    assert_eq!(status(missing), 401);
    let chatgpt = client
        .post(&url)
        .header("authorization", "Bearer chatgpt-login")
        .header("content-type", CONTENT_TYPE)
        .body(recording())
        .send()
        .await
        .unwrap();
    assert_eq!(status(chatgpt), 401);
    let get = client
        .get(&url)
        .header("authorization", "Bearer client-key")
        .send()
        .await
        .unwrap();
    assert_eq!(status(get), 404);

    let json = client
        .post(&url)
        .header("authorization", "Bearer client-key")
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(status(json), 415);
    let large = post(&proxy, "/transcribe", vec![b'a'; UPLOAD_LIMIT + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(status(large), 413);
    assert!(mock.seen.lock().unwrap().is_empty());

    // The limit itself passes.
    let largest = post(&proxy, "/transcribe", vec![b'a'; UPLOAD_LIMIT])
        .send()
        .await
        .unwrap();
    assert_eq!(status(largest), 200);
    assert_eq!(mock.seen.lock().unwrap()[0].2.len(), UPLOAD_LIMIT);
}

#[tokio::test]
async fn needs_an_oauth_account() {
    let (proxy, mock) = start(vec![api_key()], transcript).await;
    let response = post(&proxy, "/backend-api/transcribe", recording())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 503);
    assert_eq!(
        response.text().await.unwrap(),
        r#"{"error":"auth_not_found: no auth available"}"#
    );
    assert!(mock.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn upstream_refusals_keep_their_status_and_body() {
    let (proxy, _) = start(vec![oauth()], || {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "30"), ("content-type", "application/json")],
            r#"{"detail":"limit"}"#,
        )
            .into_response()
    })
    .await;
    let response = post(&proxy, "/transcribe", recording()).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 429);
    assert_eq!(response.headers()["retry-after"], "30");
    assert_eq!(response.text().await.unwrap(), r#"{"detail":"limit"}"#);
}

/// A 307 would resend the recording to whatever host the upstream names.
#[tokio::test]
async fn redirects_are_not_followed() {
    let (proxy, mock) = start(vec![oauth()], || {
        (StatusCode::TEMPORARY_REDIRECT, [("location", "/elsewhere")]).into_response()
    })
    .await;
    let response = post(&proxy, "/transcribe", recording()).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 307);
    assert!(!response.headers().contains_key("location"));
    assert_eq!(mock.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_oversized_answer_is_refused() {
    let (proxy, _) = start(vec![oauth()], || vec![b'a'; (16 << 20) + 1].into_response()).await;
    let response = post(&proxy, "/transcribe", recording()).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 502);
    assert_eq!(
        response.text().await.unwrap(),
        r#"{"error":"Codex dictation response body too large"}"#
    );
}
