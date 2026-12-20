//! Upstream WebSocket executor tests. Error-frame expectations come from Go
//! (`tests/fixtures/codex_ws_errors.json`, `tests/reference/codex/zz_rsfix_ws_errors_test.go`);
//! the lifecycle tests run the executor against a loopback axum WebSocket upstream with
//! fake credentials. Whole-handler behaviour is covered against Go fixtures in
//! cpa-server's `tests/ws_e2e.rs`.

use super::*;
use std::collections::VecDeque;
use std::path::Path;

use axum::extract::State;
use axum::extract::ws::{Message as AxMessage, WebSocket as AxSocket, WebSocketUpgrade};
use axum::response::{IntoResponse, Response};
use cpa_core::config::Config;
use cpa_core::credential::Credential;
use cpa_core::exec::{Caller, Operation};
use cpa_core::format::Format;
use serde_json::Value;

#[test]
fn error_frames_match_go() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../tests/fixtures/codex_ws_errors.json")).expect("fixture");
    assert_eq!(cases.len(), 15);
    for case in &cases {
        let payload = case["payload"].as_str().unwrap();
        let cooling = case["model_level_cooling"].as_bool().unwrap_or(false);
        let got = ws_error(payload, cooling);
        if !case["matched"].as_bool().unwrap() {
            assert!(got.is_none(), "{payload}");
            continue;
        }
        let got = got.unwrap_or_else(|| panic!("{payload}: not classified"));
        assert_eq!(u64::from(got.status), case["status"].as_u64().unwrap(), "{payload}");
        assert_eq!(
            String::from_utf8_lossy(&got.body),
            case["message"].as_str().unwrap(),
            "{payload}"
        );
        // The goldens are v8.0.35's. Since v8.0.45 9a35fa12 and v8.0.76 deacbf21
        // (docs/DIFFERENCES-FROM-GO.md), a frame's Retry-After header is the hint when
        // the body states no reset.
        let header_hint = || {
            let seconds: i64 = response::event_headers(payload)
                .get("retry-after")?
                .to_str()
                .ok()?
                .parse()
                .ok()?;
            matches!(got.status, 408 | 429 | 500 | 502..=504 | 520..=526).then_some(seconds * 1000)
        };
        assert_eq!(
            got.retry_after.map(|d| d.as_millis() as i64),
            case["retry_after_ms"].as_i64().or_else(header_hint),
            "{payload}"
        );
        let credential_scoped = case["credential_scoped"].as_bool().unwrap_or(false);
        assert_eq!(
            got.scope == FailureScope::Credential && response::is_usage_limit(&String::from_utf8_lossy(&got.body)),
            credential_scoped,
            "{payload}: credential-wide usage limit"
        );
        let mut headers: Vec<(String, String)> = got
            .headers
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap().to_owned()))
            .collect();
        headers.sort();
        let mut want: Vec<(String, String)> = case["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.as_str().unwrap().to_owned()))
            .collect();
        want.sort();
        assert_eq!(headers, want, "{payload}");
    }
}

/// What the scripted upstream does with each received frame.
#[derive(Clone)]
enum Act {
    Send(Vec<&'static str>),
    /// Send, then close the socket with this code.
    SendClose(Vec<&'static str>, u16),
    /// Send, then drop the connection without a close frame.
    SendDrop(Vec<&'static str>),
    /// Send one owned text frame (large payloads).
    SendOwned(String),
    /// Ping `count` times, `every` apart, without any application message.
    Pings(Duration, usize),
}

#[derive(Default)]
struct Upstream {
    script: Mutex<VecDeque<Act>>,
    frames: Mutex<Vec<String>>,
    dials: Mutex<Vec<HeaderMap>>,
    /// Handshake rejection (status, body) for the next dial.
    reject: Mutex<Option<(u16, &'static str)>>,
    /// Sockets that ended (closed by either side).
    ended: Mutex<usize>,
    /// Send a binary message right after the handshake, before any request.
    binary_first: Mutex<bool>,
    /// Close the socket right after the handshake, before any request.
    close_first: Mutex<bool>,
}

async fn handler(State(up): State<Arc<Upstream>>, ws: WebSocketUpgrade, headers: axum::http::HeaderMap) -> Response {
    let mut converted = HeaderMap::new();
    for (k, v) in &headers {
        converted.insert(
            http::HeaderName::from_bytes(k.as_str().as_bytes()).unwrap(),
            http::HeaderValue::from_bytes(v.as_bytes()).unwrap(),
        );
    }
    up.dials.lock().unwrap().push(converted);
    if let Some((status, body)) = up.reject.lock().unwrap().take() {
        return (
            axum::http::StatusCode::from_u16(status).unwrap(),
            [
                ("content-type", "application/json"),
                ("x-codex-primary-used-percent", "97"),
            ],
            body,
        )
            .into_response();
    }
    ws.on_upgrade(move |socket| serve_socket(up, socket))
}

async fn serve_socket(up: Arc<Upstream>, mut socket: AxSocket) {
    if *up.binary_first.lock().unwrap() {
        let _ = socket.send(AxMessage::Binary(vec![1u8, 2, 3].into())).await;
    }
    if *up.close_first.lock().unwrap() {
        let _ = socket.send(AxMessage::Close(None)).await;
        *up.ended.lock().unwrap() += 1;
        return;
    }
    while let Some(Ok(message)) = socket.recv().await {
        let AxMessage::Text(text) = message else {
            continue;
        };
        up.frames.lock().unwrap().push(text.as_str().to_owned());
        let act = up.script.lock().unwrap().pop_front();
        let (events, close) = match act {
            Some(Act::Send(events)) => (events, None),
            Some(Act::SendDrop(events)) => {
                for event in events {
                    let _ = socket.send(AxMessage::Text(event.into())).await;
                }
                break;
            }
            Some(Act::SendClose(events, code)) => (events, Some(code)),
            Some(Act::SendOwned(text)) => {
                let _ = socket.send(AxMessage::Text(text.into())).await;
                continue;
            }
            Some(Act::Pings(every, count)) => {
                for _ in 0..count {
                    tokio::time::sleep(every).await;
                    if socket.send(AxMessage::Ping(Bytes::new())).await.is_err() {
                        break;
                    }
                }
                continue;
            }
            None => continue,
        };
        for event in events {
            let _ = socket.send(AxMessage::Text(event.into())).await;
        }
        if let Some(code) = close {
            let _ = socket
                .send(AxMessage::Close(Some(axum::extract::ws::CloseFrame {
                    code,
                    reason: "bye".into(),
                })))
                .await;
            break;
        }
    }
    *up.ended.lock().unwrap() += 1;
}

async fn upstream(script: Vec<Act>) -> (Arc<Upstream>, String) {
    let up = Arc::new(Upstream::default());
    up.script.lock().unwrap().extend(script);
    let app = axum::Router::new().fallback(handler).with_state(up.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (up, url)
}

fn credential(base_url: &str) -> Credential {
    let mut credential = Credential::from_file(
        Path::new("/fake"),
        Path::new("/fake/codex-ws.json"),
        serde_json::json!({"type": "codex"}).as_object().unwrap().clone(),
    )
    .unwrap();
    for (k, v) in [("api_key", "sk-FAKE"), ("base_url", base_url), ("websockets", "true")] {
        credential.attributes.insert(k.into(), v.into());
    }
    credential
}

fn request(body: &str) -> ExecRequest {
    let body = Bytes::from(body.to_owned());
    ExecRequest {
        operation: Operation::Generate,
        source_format: Format::OpenAIResponse,
        response_format: Format::OpenAIResponse,
        stream_payloads: false,
        requested_model: "gpt-fixture".into(),
        model: "gpt-fixture".into(),
        original_body: body.clone(),
        body,
        stream: true,
        alt: None,
        session: None,
        execution_session: Some("conn-1".into()),
        derived_session: None,
        resolved_model: None,
        compat_replay: None,
        usage: Default::default(),
        request_path: String::new(),
        headers: HeaderMap::new(),
        caller: Caller {
            principal: "client-key-FAKE".into(),
            source: "authorization",
            provider: String::new(),
        },
    }
}

fn session(continuation: bool) -> ExecSession {
    ExecSession {
        id: "conn-1".into(),
        continuation,
        lease: None,
    }
}

async fn collect(response: ExecResponse) -> Vec<Result<String, ExecError>> {
    let ResponseBody::Stream(stream) = response.body else {
        panic!("websocket turns stream");
    };
    stream
        .map(|item| item.map(|b| String::from_utf8_lossy(&b).into_owned()))
        .collect()
        .await
}

const CREATED: &str = r#"{"type":"response.created","response":{"id":"r1","output":[]}}"#;
const COMPLETED: &str = r#"{"type":"response.completed","response":{"id":"r1","output":[],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}"#;
const BODY: &str = r#"{"model":"gpt-fixture","input":[{"type":"message","role":"user","content":"hi"}]}"#;

/// Go `TestWebsocketActivationAfterUpstreamDisconnect` (d31b61cb): a turn that activates
/// after the socket's reader stopped, on a close or a binary message, gets the reader's
/// error at once instead of waiting forever. The xAI executor shares this reader.
#[tokio::test]
async fn a_turn_activating_after_the_reader_stopped_gets_its_error() {
    for (name, binary, close) in [("close", false, true), ("binary", true, false)] {
        let (up, url) = upstream(vec![]).await;
        *up.binary_first.lock().unwrap() = binary;
        *up.close_first.lock().unwrap() = close;
        let executor = CodexExecutor::new().unwrap();
        let session = executor.ws.session("conn-1");
        let target = Target::new(
            &credential(&url),
            ws_url(&format!("{url}/responses")).unwrap(),
            &Config::default(),
        );
        let (conn, _) = executor
            .ensure(&session, &target, &HeaderMap::new(), "gpt-fixture", false, None)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        tokio::time::timeout(Duration::from_secs(5), async {
            while conn.link.lock().unwrap().lost.is_none() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: the disconnect was not processed"));
        let mut reads = conn.activate();
        let read = tokio::time::timeout(Duration::from_secs(1), reads.recv())
            .await
            .unwrap_or_else(|_| panic!("{name}: activation waited"));
        assert!(matches!(read, Some(Read::Failed(_))), "{name}");
    }
}

#[tokio::test]
async fn continuation_without_a_socket_requires_replay() {
    let (up, url) = upstream(vec![]).await;
    let executor = CodexExecutor::new().unwrap();
    let error = executor
        .execute_in_session(&credential(&url), request(BODY), &Config::default(), &session(true))
        .await
        .err()
        .expect("no socket to continue on");
    assert!(error.is_replay_required(), "{error}");
    assert!(up.dials.lock().unwrap().is_empty(), "a continuation never dials");
}

/// Two turns share one dial; the continuation turn reuses it, and closing the session
/// closes the upstream socket and drops the pooled session.
#[tokio::test]
async fn turns_reuse_the_socket_and_close_session_releases_it() {
    let (up, url) = upstream(vec![
        Act::Send(vec![CREATED, COMPLETED]),
        Act::Send(vec![CREATED, COMPLETED]),
    ])
    .await;
    let executor = CodexExecutor::new().unwrap();
    let cfg = Config::default();
    let cred = credential(&url);
    for continuation in [false, true] {
        let response = executor
            .execute_in_session(&cred, request(BODY), &cfg, &session(continuation))
            .await
            .unwrap();
        let events = collect(response).await;
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(events.iter().all(Result::is_ok));
    }
    assert_eq!(up.dials.lock().unwrap().len(), 1);
    assert_eq!(up.frames.lock().unwrap().len(), 2);
    assert_eq!(executor.ws.len(), 1);
    executor.close_session("conn-1");
    assert_eq!(executor.ws.len(), 0);
    for _ in 0..50 {
        if *up.ended.lock().unwrap() == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("upstream socket still open after close_session");
}

/// A Home pick as the pooled socket sees it: records retain/end and keeps the closer.
#[derive(Default)]
struct FakePick {
    retained: Mutex<usize>,
    ended: Mutex<usize>,
    close: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl cpa_core::exec::Retainable for FakePick {
    fn retain(&self, close: Box<dyn FnOnce() + Send>) -> bool {
        *self.retained.lock().unwrap() += 1;
        *self.close.lock().unwrap() = Some(close);
        true
    }

    fn end(&self) {
        *self.ended.lock().unwrap() += 1;
    }
}

fn session_with(continuation: bool, pick: &Arc<FakePick>) -> ExecSession {
    ExecSession {
        lease: Some(cpa_core::exec::SessionLease(pick.clone())),
        ..session(continuation)
    }
}

async fn ended(up: &Upstream, count: usize) {
    for _ in 0..50 {
        if *up.ended.lock().unwrap() == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("upstream socket still open");
}

/// Go `bindExecutionLifecycle`: the pooled socket keeps the turn's Home pick past the
/// response; a later turn's pick replaces it (`target_replaced`), and draining that
/// pick closes the socket, which then ends the pick (`connection_closed`).
#[tokio::test]
async fn pooled_socket_keeps_the_home_pick_until_it_closes() {
    let (up, url) = upstream(vec![
        Act::Send(vec![CREATED, COMPLETED]),
        Act::Send(vec![CREATED, COMPLETED]),
    ])
    .await;
    let executor = CodexExecutor::new().unwrap();
    let (cfg, cred) = (Config::default(), credential(&url));
    let first = Arc::new(FakePick::default());
    let response = executor
        .execute_in_session(&cred, request(BODY), &cfg, &session_with(false, &first))
        .await
        .unwrap();
    assert_eq!(collect(response).await.len(), 2);
    assert_eq!(*first.retained.lock().unwrap(), 1);
    assert_eq!(
        *first.ended.lock().unwrap(),
        0,
        "the response ended, the socket did not"
    );

    let second = Arc::new(FakePick::default());
    let response = executor
        .execute_in_session(&cred, request(BODY), &cfg, &session_with(true, &second))
        .await
        .unwrap();
    assert_eq!(collect(response).await.len(), 2);
    assert_eq!(*first.ended.lock().unwrap(), 1, "replaced on the same socket");
    assert_eq!(*second.ended.lock().unwrap(), 0);
    assert_eq!(up.dials.lock().unwrap().len(), 1);

    let close = second.close.lock().unwrap().take().expect("closer bound");
    close();
    ended(&up, 1).await;
    assert_eq!(*second.ended.lock().unwrap(), 1);
    assert_eq!(executor.ws.len(), 1, "the downstream session stays");
    let error = executor
        .execute_in_session(&cred, request(BODY), &cfg, &session(true))
        .await
        .err()
        .expect("the drained socket is gone");
    assert!(error.is_replay_required(), "{error}");
}

/// Closing the downstream session ends the pick its socket kept.
#[tokio::test]
async fn closing_the_session_ends_the_kept_pick() {
    let (up, url) = upstream(vec![Act::Send(vec![CREATED, COMPLETED])]).await;
    let executor = CodexExecutor::new().unwrap();
    let pick = Arc::new(FakePick::default());
    let response = executor
        .execute_in_session(
            &credential(&url),
            request(BODY),
            &Config::default(),
            &session_with(false, &pick),
        )
        .await
        .unwrap();
    collect(response).await;
    executor.close_session("conn-1");
    assert_eq!(*pick.ended.lock().unwrap(), 1);
    ended(&up, 1).await;
}

/// Go 1e37b52b: after a reload that changes only `requests.proxy-url`, the session's
/// open socket keeps serving its credential (continuation and new turn alike), while a
/// new session dials through the new proxy and a credential's own proxy still re-targets.
#[tokio::test]
async fn a_global_proxy_reload_keeps_the_open_socket() {
    let (up, url) = upstream(vec![Act::Send(vec![CREATED, COMPLETED]); 3]).await;
    let executor = CodexExecutor::new().unwrap();
    let cred = credential(&url);
    // Nothing listens on port 1: a dial through this proxy fails.
    let reloaded = Config::parse("requests:\n  proxy-url: http://127.0.0.1:1\n").unwrap();
    for (cfg, continuation) in [(&Config::default(), false), (&reloaded, true), (&reloaded, false)] {
        let response = executor
            .execute_in_session(&cred, request(BODY), cfg, &session(continuation))
            .await
            .unwrap_or_else(|e| panic!("continuation={continuation}: {e:?}"));
        let events = collect(response).await;
        assert!(events.len() == 2 && events.iter().all(Result::is_ok), "{events:?}");
    }
    assert_eq!(up.dials.lock().unwrap().len(), 1, "every turn kept the first socket");

    let mut other = request(BODY);
    other.execution_session = Some("conn-2".into());
    let fresh = ExecSession {
        id: "conn-2".into(),
        ..session(false)
    };
    let error = executor
        .execute_in_session(&cred, other, &reloaded, &fresh)
        .await
        .err()
        .expect("a new socket dials through the reloaded proxy");
    assert_eq!(error.scope, FailureScope::Transport, "{error}");

    let mut own = cred.clone();
    own.attributes.insert("proxy_url".into(), "http://127.0.0.1:1".into());
    let error = executor
        .execute_in_session(&own, request(BODY), &reloaded, &session(true))
        .await
        .err()
        .expect("the credential's own proxy no longer matches the socket");
    assert!(error.is_replay_required(), "{error}");
    assert_eq!(up.dials.lock().unwrap().len(), 1);
}

/// Go `websocketSessionTargetMatches` compares the trimmed proxy settings, not parsed
/// proxies: `direct` and `none`, or two unparseable settings, are different targets. A
/// continuation that changes `(global, own)` after the first turn keeps the socket or
/// needs a replay as Go decides.
#[tokio::test]
async fn proxy_settings_match_as_go_compares_them() {
    type Row = (
        &'static str,
        Option<&'static str>,
        &'static str,
        Option<&'static str>,
        bool,
    );
    let rows: [Row; 6] = [
        ("", None, "http://127.0.0.1:1", None, true),
        ("direct", Some("none"), "http://127.0.0.1:1", None, false),
        ("", Some("direct"), "", Some("none"), false),
        ("", Some("bogus://a"), "", Some("bogus://b"), false),
        ("", Some("direct"), "", Some(" direct "), true),
        ("none", None, "NONE", None, true),
    ];
    for (dial_global, dial_own, global, own, reuse) in rows {
        let row = format!("{dial_global:?} {dial_own:?} -> {global:?} {own:?}");
        let (up, url) = upstream(vec![Act::Send(vec![CREATED, COMPLETED]); 2]).await;
        let executor = CodexExecutor::new().unwrap();
        let turn = |global: &str, own: Option<&str>, continuation: bool| {
            let cfg = Config::parse(&format!("requests:\n  proxy-url: {global:?}\n")).unwrap();
            let mut cred = credential(&url);
            if let Some(own) = own {
                cred.attributes.insert("proxy_url".into(), own.into());
            }
            let executor = &executor;
            async move {
                let response = executor
                    .execute_in_session(&cred, request(BODY), &cfg, &session(continuation))
                    .await?;
                let events = collect(response).await;
                assert!(events.len() == 2 && events.iter().all(Result::is_ok), "{events:?}");
                Ok::<(), ExecError>(())
            }
        };
        turn(dial_global, dial_own, false)
            .await
            .unwrap_or_else(|e| panic!("{row}: first turn {e:?}"));
        match turn(global, own, true).await {
            Ok(()) => assert!(reuse, "{row}: kept the socket"),
            Err(e) => assert!(!reuse && e.is_replay_required(), "{row}: {e:?}"),
        }
        assert_eq!(up.dials.lock().unwrap().len(), 1, "{row}");
    }
}

/// A rejected handshake reports the upstream status with Go's classification and the
/// quota headers are observed.
#[tokio::test]
async fn handshake_rejection_is_classified() {
    let (up, url) = upstream(vec![]).await;
    *up.reject.lock().unwrap() = Some((401, r#"{"error":{"message":"bad key","type":"invalid_request_error"}}"#));
    let executor = CodexExecutor::new().unwrap();
    let error = executor
        .execute_in_session(&credential(&url), request(BODY), &Config::default(), &session(false))
        .await
        .err()
        .expect("401 handshake");
    assert_eq!(error.status, 401);
    assert_eq!(error.scope, FailureScope::Credential, "{error}");
    assert!(String::from_utf8_lossy(&error.body).contains("bad key"));
    assert_eq!(
        error
            .headers
            .get("x-codex-primary-used-percent")
            .map(|v| v.to_str().unwrap()),
        Some("97")
    );
}

/// With bootstrap buffering, an overload rejection before any output fails the attempt
/// over without telling the downstream session its socket was lost.
#[tokio::test]
async fn bootstrap_overload_fails_over_without_disconnect_notice() {
    const FAILED: &str = r#"{"type":"response.failed","response":{"id":"r1","error":{"code":"server_is_overloaded","message":"overloaded"}}}"#;
    let (_up, url) = upstream(vec![Act::Send(vec![CREATED, FAILED])]).await;
    let executor = CodexExecutor::new().unwrap();
    // Legacy top-level spelling: global, so it applies to this API key too.
    let cfg = Config::parse("codex:\n  stream-bootstrap-buffering: true\n").unwrap();
    let error = executor
        .execute_in_session(&credential(&url), request(BODY), &cfg, &session(false))
        .await
        .err()
        .expect("overload fails the attempt");
    assert_ne!(error.scope, FailureScope::Request, "another credential may serve it");
    let closed = executor.session_closed("conn-1");
    assert!(
        tokio::time::timeout(Duration::from_millis(200), closed).await.is_err(),
        "overload must not close the downstream session"
    );
}

#[tokio::test]
async fn bootstrap_overload_keeps_the_turn_limit_after_a_context_error_rewrite() {
    const FAILED: &str = r#"{"type":"response.failed","response":{"error":{"code":"turn_rate_limit_exceeded","message":"Too many tokens this minute"}}}"#;
    let (_up, url) = upstream(vec![Act::Send(vec![FAILED])]).await;
    let cfg = Config::parse("codex:\n  stream-bootstrap-buffering: true\n").unwrap();
    let error = CodexExecutor::new()
        .unwrap()
        .execute_in_session(&credential(&url), request(BODY), &cfg, &session(false))
        .await
        .err()
        .expect("turn limit before output");
    assert_eq!(
        (error.status, error.scope, error.retry_after),
        (429, FailureScope::Model, None)
    );
    assert!(response::is_transient_rate_limit(&error));
    assert_eq!(
        error.body,
        r#"{"error":{"message":"Too many tokens this minute","type":"invalid_request_error","code":"context_too_large"}}"#
    );
}

/// An upstream close with 1009 reaches the turn as Go's fixed request-scoped 413
/// (`mapCodexWebsocketReadError`), while the session's loss keeps the upstream reason
/// (gorilla's close error, which the downstream handler turns into close 1009).
#[tokio::test]
async fn close_1009_is_a_request_scoped_413_and_notifies() {
    let (_up, url) = upstream(vec![Act::SendClose(vec![CREATED], 1009)]).await;
    let executor = CodexExecutor::new().unwrap();
    let closed = executor.session_closed("conn-1");
    let response = executor
        .execute_in_session(&credential(&url), request(BODY), &Config::default(), &session(false))
        .await
        .unwrap();
    let events = collect(response).await;
    let error = events.last().unwrap().as_ref().expect_err("turn ends with the close");
    assert_eq!((error.status, error.scope), (413, FailureScope::Request));
    assert_eq!(
        String::from_utf8_lossy(&error.body),
        r#"{"error":{"message":"upstream websocket message too big","type":"invalid_request_error","code":"message_too_big"}}"#
    );
    let notified = tokio::time::timeout(Duration::from_secs(2), closed)
        .await
        .expect("session notified");
    assert_eq!(notified.status, 413);
    assert_eq!(
        gjson::get(&String::from_utf8_lossy(&notified.body), "error.message").str(),
        "bye"
    );
    assert_eq!(executor.session_loss("conn-1").map(|e| e.body), Some(notified.body));
}

/// gorilla/websocket reads a peer that vanishes without a close frame as close 1006,
/// and Go keeps that text, which Home dispatch classifies as a lifecycle failure.
#[tokio::test]
async fn a_socket_dropped_without_a_close_frame_reads_as_close_1006() {
    let (_up, url) = upstream(vec![Act::SendDrop(vec![CREATED])]).await;
    let executor = CodexExecutor::new().unwrap();
    let response = executor
        .execute_in_session(&credential(&url), request(BODY), &Config::default(), &session(false))
        .await
        .unwrap();
    let events = tokio::time::timeout(Duration::from_secs(5), collect(response))
        .await
        .expect("the turn ends with the dropped socket");
    let error = events.last().unwrap().as_ref().expect_err("the turn fails");
    assert_eq!(error.scope, FailureScope::Transport, "{error}");
    assert!(
        String::from_utf8_lossy(&error.body).contains("websocket: close 1006 (abnormal closure): unexpected EOF"),
        "{error}"
    );
}

/// Go keeps one read deadline per application message: pings answered while waiting do
/// not extend it, so a stalled upstream that only pings still times out.
#[tokio::test]
async fn pings_do_not_extend_the_idle_deadline() {
    let (_up, url) = upstream(vec![Act::Pings(Duration::from_millis(100), 30)]).await;
    let mut executor = CodexExecutor::new().unwrap();
    executor.ws = Arc::new(Pool::with_idle(Duration::from_millis(400)));
    let response = executor
        .execute_in_session(&credential(&url), request(BODY), &Config::default(), &session(false))
        .await
        .unwrap();
    let events = tokio::time::timeout(Duration::from_secs(2), collect(response))
        .await
        .expect("idle deadline fires despite pings");
    let error = events
        .last()
        .unwrap()
        .as_ref()
        .expect_err("the turn ends with the timeout");
    assert_eq!(error.scope, FailureScope::Transport);
    assert!(String::from_utf8_lossy(&error.body).contains("idle timeout"), "{error}");
}

/// A socket whose upstream stopped reading (half-open) fails the write after the write
/// bound instead of holding the turn until the read deadline; the one retry on a fresh
/// socket is bounded the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_the_upstream_never_reads_times_out() {
    let dials = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = dials.clone();
    let app = axum::Router::new().fallback(move |ws: WebSocketUpgrade| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move {
            ws.on_upgrade(|socket| async move {
                // Hold the socket open without reading from it.
                tokio::time::sleep(Duration::from_secs(120)).await;
                drop(socket);
            })
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let mut executor = CodexExecutor::new().unwrap();
    executor.ws = Arc::new(Pool::with_write(WriteLimit {
        floor: Duration::from_millis(300),
        rate: usize::MAX,
    }));
    // Far larger than loopback socket buffers, so the write cannot finish.
    let body = format!(
        r#"{{"model":"gpt-fixture","input":[{{"type":"message","role":"user","content":"{}"}}]}}"#,
        "x".repeat(32 << 20)
    );
    // Preparing a 32 MiB body takes seconds in a debug build; without the bound the
    // turn would wait for the upstream to drop the socket (120 s).
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        executor.execute_in_session(&credential(&url), request(&body), &Config::default(), &session(false)),
    )
    .await
    .expect("the write bound ends the turn");
    let Err(error) = result else {
        panic!("a write that never completes fails the turn");
    };
    assert_eq!(error.scope, FailureScope::Transport);
    assert!(
        String::from_utf8_lossy(&error.body).contains("write timed out"),
        "{error}"
    );
    assert_eq!(
        dials.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "one retry on a fresh socket"
    );
    assert_eq!(
        WRITE_LIMIT.deadline(1 << 20),
        Duration::from_secs(10),
        "small frames get the floor"
    );
    assert_eq!(
        WRITE_LIMIT.deadline(5 << 20),
        Duration::from_secs(40),
        "5 MiB at 128 KiB/s"
    );
    // Partial seconds round up: just under 11 x 128 KiB needs almost 11 s.
    assert_eq!(WRITE_LIMIT.deadline(11 * (128 << 10) - 1), Duration::from_secs(11));
}

/// A timed-out write maps like a failed one: after the upstream closed with 1009 it is
/// the request-scoped 413 (no retry on a fresh socket), else a transport error.
#[test]
fn write_errors_keep_the_message_too_big_413() {
    let too_big = message_too_big();
    for message in [
        "codex websockets executor: write timed out",
        "codex websockets executor: write failed",
    ] {
        let error = write_error(Some(&too_big), message);
        assert_eq!((error.status, error.scope), (413, FailureScope::Request), "{message}");
        let other = transport("codex websockets executor: read idle timeout");
        for lost in [None, Some(&other)] {
            let error = write_error(lost, message);
            assert_eq!(error.scope, FailureScope::Transport, "{message}");
            assert!(String::from_utf8_lossy(&error.body).contains(message), "{message}");
        }
    }
}

/// A reader that fails before the first turn activates (binary message right after the
/// handshake) must fail that turn instead of leaving it waiting on a dead socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reader_failure_before_the_turn_activates_fails_the_turn() {
    for _ in 0..20 {
        let (up, url) = upstream(vec![]).await;
        *up.binary_first.lock().unwrap() = true;
        let executor = CodexExecutor::new().unwrap();
        let (cred, cfg, sess) = (credential(&url), Config::default(), session(false));
        let turn = executor.execute_in_session(&cred, request(BODY), &cfg, &sess);
        let outcome = tokio::time::timeout(Duration::from_secs(2), async {
            match turn.await {
                Ok(response) => collect(response).await.into_iter().find_map(Result::err),
                Err(error) => Some(error),
            }
        })
        .await
        .expect("the turn must not hang on a dead socket");
        let error = outcome.expect("the turn fails");
        assert_eq!(error.scope, FailureScope::Transport, "{error}");
    }
}

/// With model-level cooling, a usage-limit handshake rejection cools only the model
/// (`newCodexStatusErrWithCooling`); without it, the whole credential. The setting is
/// shared (`upstream.codex`, Go 52d5507d), so every spelling applies to API keys.
#[tokio::test]
async fn handshake_usage_limit_honours_model_level_cooling() {
    const LIMIT: &str = r#"{"error":{"type":"usage_limit_reached","message":"limit","resets_in_seconds":3600}}"#;
    for (yaml, scope) in [
        ("{}\n", FailureScope::Credential),
        ("codex:\n  model-level-cooling: true\n", FailureScope::Model),
        (
            "oauth:\n  providers:\n    codex:\n      model-level-cooling: true\n",
            FailureScope::Model,
        ),
        (
            "upstream:\n  codex:\n    model-level-cooling: true\n",
            FailureScope::Model,
        ),
    ] {
        let (up, url) = upstream(vec![]).await;
        *up.reject.lock().unwrap() = Some((429, LIMIT));
        let cfg = Config::parse(yaml).unwrap();
        let error = CodexExecutor::new()
            .unwrap()
            .execute_in_session(&credential(&url), request(BODY), &cfg, &session(false))
            .await
            .err()
            .expect("429 handshake");
        assert_eq!((error.status, error.scope), (429, scope), "{yaml}");
        assert_eq!(error.retry_after, Some(Duration::from_secs(3600)));
    }
}

/// Upstream frames above tungstenite's 16 MiB default reach the client (Go sets no read
/// limit; the executor allows 64 MiB).
#[tokio::test]
async fn large_upstream_frames_are_delivered() {
    let delta = format!(
        r#"{{"type":"response.output_text.delta","delta":"{}"}}"#,
        "a".repeat(17 * 1024 * 1024)
    );
    let len = delta.len();
    let (up, url) = upstream(vec![Act::SendOwned(delta)]).await;
    up.script.lock().unwrap().push_back(Act::Send(vec![]));
    let executor = CodexExecutor::new().unwrap();
    let response = executor
        .execute_in_session(&credential(&url), request(BODY), &Config::default(), &session(false))
        .await
        .unwrap();
    let ResponseBody::Stream(mut stream) = response.body else {
        panic!("websocket turns stream");
    };
    let first = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("frame arrives")
        .expect("stream item")
        .expect("not an error");
    assert_eq!(first.len(), len);
}

/// One final server text frame compressed like gorilla's writer (sync flush, the
/// `00 00 ff ff` tail removed).
fn compressed_frame(text: &str) -> Vec<u8> {
    let mut deflate = flate2::Compress::new(flate2::Compression::fast(), false);
    let mut payload = Vec::with_capacity(text.len() + 64);
    deflate
        .compress_vec(text.as_bytes(), &mut payload, flate2::FlushCompress::Sync)
        .unwrap();
    assert!(payload.ends_with(&[0, 0, 0xff, 0xff]));
    payload.truncate(payload.len() - 4);
    let mut frame = vec![0xc1];
    match payload.len() {
        n if n < 126 => frame.push(n as u8),
        n => {
            frame.push(126);
            frame.extend_from_slice(&(n as u16).to_be_bytes());
        }
    }
    frame.extend_from_slice(&payload);
    frame
}

/// permessage-deflate end to end: the dial offers gorilla's extension, an upstream that
/// agrees compresses its events, and the turn yields exactly what the same events give
/// uncompressed.
#[tokio::test]
async fn compressed_upstream_events_read_like_plain_ones() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = tcp.read(&mut buf).await.unwrap();
            request.extend_from_slice(&buf[..n]);
        }
        let request = String::from_utf8(request).unwrap();
        let header = |name: &str| {
            request.lines().find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
            })
        };
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(
            header("sec-websocket-key").unwrap().as_bytes(),
        );
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Extensions: {}\r\n\r\n",
            deflate::OFFER
        );
        tcp.write_all(response.as_bytes()).await.unwrap();
        // The turn's response.create, then the compressed events.
        let _ = tcp.read(&mut buf).await.unwrap();
        for event in [CREATED, COMPLETED] {
            tcp.write_all(&compressed_frame(event)).await.unwrap();
        }
        let _ = tcp.read(&mut buf).await;
        header("sec-websocket-extensions")
    });
    let executor = CodexExecutor::new().unwrap();
    let response = executor
        .execute_in_session(&credential(&url), request(BODY), &Config::default(), &session(false))
        .await
        .unwrap();
    let compressed: Vec<String> = collect(response).await.into_iter().map(Result::unwrap).collect();
    executor.close_session("conn-1");
    assert_eq!(server.await.unwrap().as_deref(), Some(deflate::OFFER));

    let (_up, plain_url) = upstream(vec![Act::Send(vec![CREATED, COMPLETED])]).await;
    let executor = CodexExecutor::new().unwrap();
    let response = executor
        .execute_in_session(
            &credential(&plain_url),
            request(BODY),
            &Config::default(),
            &session(false),
        )
        .await
        .unwrap();
    let plain: Vec<String> = collect(response).await.into_iter().map(Result::unwrap).collect();
    assert_eq!(compressed.len(), 2, "{compressed:?}");
    assert_eq!(compressed, plain);
}

/// A close 1009 that arrives while the turn's channel is full cannot be queued; the turn
/// still ends with Go's 413 from the session's recorded loss, not a generic channel error.
#[tokio::test]
async fn close_1009_on_a_full_turn_channel_keeps_the_413() {
    const DELTA: &str = r#"{"type":"response.output_text.delta","output_index":0,"delta":"x"}"#;
    let mut events = vec![CREATED];
    events.extend(std::iter::repeat_n(DELTA, TURN_BUFFER - 1));
    let (_up, url) = upstream(vec![Act::SendClose(events, 1009)]).await;
    let executor = CodexExecutor::new().unwrap();
    let closed = executor.session_closed("conn-1");
    let response = executor
        .execute_in_session(&credential(&url), request(BODY), &Config::default(), &session(false))
        .await
        .unwrap();
    // Nothing reads the turn until the reader has filled the channel and seen the close.
    tokio::time::timeout(Duration::from_secs(5), closed)
        .await
        .expect("session notified");
    let events = collect(response).await;
    assert_eq!(events.len(), TURN_BUFFER + 1, "every queued event, then the error");
    let error = events.last().unwrap().as_ref().expect_err("turn ends with the close");
    assert_eq!(error.status, 413);
    assert_eq!(
        gjson::get(&String::from_utf8_lossy(&error.body), "error.message").str(),
        "upstream websocket message too big"
    );
}

/// Go's duplex writes upstream from its own goroutine: a steer stuck in the network (the
/// upstream stopped reading) must not hold back the upstream's next event.
#[tokio::test]
async fn duplex_delivers_upstream_events_while_a_write_is_blocked() {
    const DELTA: &str = r#"{"type":"response.output_text.delta","output_index":0,"delta":"x"}"#;
    let app = axum::Router::new().fallback(|ws: WebSocketUpgrade| async move {
        ws.on_upgrade(|mut socket| async move {
            // The bootstrap create, then no more reads for the socket's life.
            let _ = socket.recv().await;
            let _ = socket.send(AxMessage::Text(CREATED.into())).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = socket.send(AxMessage::Text(DELTA.into())).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        })
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let executor = CodexExecutor::new().unwrap();
    let (frames, input) = tokio::sync::mpsc::channel(4);
    let input = Arc::new(tokio::sync::Mutex::new(input));
    executor.attach_steering("conn-1", SteeringInput::new(input, |_| true));
    let cfg = Config::parse("codex:\n  response-steering: true\n").unwrap();
    let response = executor
        .execute_in_session(&credential(&url), request(BODY), &cfg, &session(false))
        .await
        .unwrap();
    let ResponseBody::Stream(mut stream) = response.body else {
        panic!("websocket turns stream");
    };
    let created = stream.next().await.unwrap().unwrap();
    assert_eq!(
        gjson::get(&String::from_utf8_lossy(&created), "type").str(),
        "response.created"
    );
    // Far larger than loopback socket buffers: the write cannot finish while upstream
    // does not read.
    let steer = format!(
        r#"{{"type":"response.steer","previous_response_id":"r1","input":"{}"}}"#,
        "x".repeat(32 << 20)
    );
    frames.send(Bytes::from(steer)).await.unwrap();
    let next = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("the delta arrives while the steer is still being written");
    assert_eq!(String::from_utf8_lossy(&next.unwrap().unwrap()), DELTA);
}

/// A request whose capture goes to `tap`.
fn tapped(body: &str, tap: &Arc<crate::codex_testkit::Wiretap>) -> ExecRequest {
    let mut req = request(body);
    req.usage = cpa_core::exec::UsageSink::default().with_capture(cpa_core::exec::CaptureSink::new(tap.clone()));
    req
}

/// Upstream capture of a WebSocket turn (`codex_websockets_stream.go`): the request
/// frame with the dial's URL and headers before dialing, the handshake after a new dial
/// only, then every upstream message as received.
#[tokio::test]
async fn capture_records_websocket_turns_as_go_does() {
    use crate::codex_testkit::{Tap, Wiretap};
    let (_up, url) = upstream(vec![
        Act::Send(vec![CREATED, COMPLETED]),
        Act::Send(vec![CREATED, COMPLETED]),
    ])
    .await;
    let executor = CodexExecutor::new().unwrap();
    let cred = credential(&url);
    let ws_url = format!("{}/responses", url.replacen("http://", "ws://", 1));
    for continuation in [false, true] {
        let tap = Arc::new(Wiretap::default());
        let response = executor
            .execute_in_session(&cred, tapped(BODY, &tap), &Config::default(), &session(continuation))
            .await
            .unwrap();
        collect(response).await;
        let taps = tap.taps();
        let Tap::WsRequest {
            url,
            headers,
            body,
            account,
        } = &taps[0]
        else {
            panic!("{taps:?}");
        };
        assert_eq!(url, &ws_url);
        assert_eq!(gjson::get(body, "type").str(), "response.create", "the frame as sent");
        assert!(
            headers.contains(&("Authorization".into(), "Bearer sk-FAKE".into())),
            "{headers:?}"
        );
        assert_eq!(
            account,
            &["codex", &cred.id, &cred.label, "api_key", "sk-FAKE"].map(str::to_owned)
        );
        let mut want = vec![];
        if !continuation {
            want.push(Tap::WsHandshake(101));
        }
        want.extend([Tap::WsResponse(CREATED.into()), Tap::WsResponse(COMPLETED.into())]);
        assert_eq!(taps[1..], want[..], "continuation={continuation}");
    }
}

/// A refused upgrade is recorded as an HTTP attempt (`RecordAPIWebsocketUpgradeRejection`):
/// a GET to the HTTP form of the URL with Connection and Upgrade, the status and the body.
#[tokio::test]
async fn capture_records_a_refused_upgrade_as_an_http_attempt() {
    use crate::codex_testkit::{Tap, Wiretap};
    const BODY_401: &str = r#"{"error":{"message":"bad key","type":"invalid_request_error"}}"#;
    let (up, url) = upstream(vec![]).await;
    *up.reject.lock().unwrap() = Some((401, BODY_401));
    let tap = Arc::new(Wiretap::default());
    let _ = CodexExecutor::new()
        .unwrap()
        .execute_in_session(
            &credential(&url),
            tapped(BODY, &tap),
            &Config::default(),
            &session(false),
        )
        .await
        .err()
        .expect("401 handshake");
    let taps = tap.taps();
    assert!(matches!(&taps[0], Tap::WsRequest { .. }), "{taps:?}");
    let Tap::Request {
        url: upgrade,
        method,
        headers,
        body,
        ..
    } = &taps[1]
    else {
        panic!("{taps:?}");
    };
    assert_eq!(
        (upgrade.as_str(), method.as_str(), body.as_str()),
        (format!("{url}/responses").as_str(), "GET", "")
    );
    for pair in [("Connection", "Upgrade"), ("Upgrade", "websocket")] {
        assert!(headers.contains(&(pair.0.into(), pair.1.into())), "{headers:?}");
    }
    assert!(matches!(&taps[2], Tap::Metadata(401, _)), "{taps:?}");
    assert_eq!(
        taps[3..],
        [Tap::Chunk(BODY_401.into())],
        "no dial error after a rejection"
    );
}

/// A dial that never reaches an HTTP response is `api.websocket.error` stage `dial`.
#[tokio::test]
async fn capture_records_a_dial_failure() {
    use crate::codex_testkit::{Tap, Wiretap};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let tap = Arc::new(Wiretap::default());
    let error = CodexExecutor::new()
        .unwrap()
        .execute_in_session(
            &credential(&url),
            tapped(BODY, &tap),
            &Config::default(),
            &session(false),
        )
        .await
        .err()
        .expect("nothing listens");
    let taps = tap.taps();
    assert!(matches!(&taps[0], Tap::WsRequest { .. }), "{taps:?}");
    assert_eq!(
        taps[1..],
        [Tap::WsError(
            "dial".into(),
            String::from_utf8_lossy(&error.body).into_owned()
        )]
    );
}

/// An upstream `error` event is recorded as received, then as stage `upstream_error`
/// with the turn's error.
#[tokio::test]
async fn capture_records_an_upstream_error_event() {
    use crate::codex_testkit::{Tap, Wiretap};
    const ERROR: &str =
        r#"{"type":"error","status":400,"error":{"type":"invalid_request_error","message":"bad input"}}"#;
    let (_up, url) = upstream(vec![Act::Send(vec![ERROR])]).await;
    let tap = Arc::new(Wiretap::default());
    let response = CodexExecutor::new()
        .unwrap()
        .execute_in_session(
            &credential(&url),
            tapped(BODY, &tap),
            &Config::default(),
            &session(false),
        )
        .await
        .unwrap();
    let error = collect(response)
        .await
        .pop()
        .expect("the turn ends")
        .expect_err("with the upstream error");
    let taps = tap.taps();
    assert_eq!(
        taps[2..],
        [
            Tap::WsResponse(ERROR.into()),
            Tap::WsError(
                "upstream_error".into(),
                String::from_utf8_lossy(&error.body).into_owned()
            ),
        ]
    );
}

/// Go's executor holds the session lock through its synchronous observer: a turn
/// abandoned while an observation runs keeps the session until the observer returns, so
/// the next turn can neither write upstream nor be observed before that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_abandoned_turn_keeps_its_session_until_its_observation_returns() {
    /// Holds every message until `release`.
    struct Holding {
        calls: std::sync::atomic::AtomicUsize,
        release: tokio::sync::Semaphore,
    }
    impl cpa_core::exec::WebSocketObserver for Holding {
        fn response<'a>(
            &'a self,
            _: &'a str,
            _: &'a Credential,
            _: &'a str,
            _: &'a [u8],
        ) -> futures_util::future::BoxFuture<'a, ()> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                let _ = self.release.acquire().await.unwrap();
            })
        }
    }
    let (up, url) = upstream(vec![
        Act::Send(vec![CREATED, COMPLETED]),
        Act::Send(vec![CREATED, COMPLETED]),
    ])
    .await;
    let executor = Arc::new(CodexExecutor::new().unwrap());
    let observer = Arc::new(Holding {
        calls: Default::default(),
        release: tokio::sync::Semaphore::new(0),
    });
    let turn = |executor: Arc<CodexExecutor>| {
        let (url, observer) = (url.clone(), observer.clone());
        tokio::spawn(async move {
            let mut req = request(BODY);
            req.usage = cpa_core::exec::UsageSink::default().with_websocket(Some(observer));
            if let Ok(response) = executor
                .execute_in_session(&credential(&url), req, &Config::default(), &session(false))
                .await
            {
                collect(response).await;
            }
        })
    };
    let a = turn(executor.clone());
    let calls = || observer.calls.load(std::sync::atomic::Ordering::SeqCst);
    for _ in 0..250 {
        if calls() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(calls(), 1, "turn A's first message was not observed");
    a.abort();
    let _ = a.await;
    let lock = executor.ws.session("conn-1").turn.clone();
    assert!(
        lock.try_lock().is_err(),
        "dropping A released the session during its observation"
    );
    let b = turn(executor.clone());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        up.frames.lock().unwrap().len(),
        1,
        "turn B wrote while A's observation ran"
    );
    assert_eq!(calls(), 1, "turn B was observed while A's observation ran");
    observer.release.add_permits(100);
    tokio::time::timeout(Duration::from_secs(10), b).await.unwrap().unwrap();
    assert!(lock.try_lock().is_ok(), "the session stayed locked after both turns");
    assert_eq!(
        up.frames.lock().unwrap().len(),
        2,
        "turn B did not run after the release"
    );
}

/// A pooled socket on session "conn-1" to the mock at `url`, its reader running.
async fn pooled(executor: &CodexExecutor, url: &str) -> Arc<super::Upstream> {
    let session = executor.ws.session("conn-1");
    let target = Target::new(
        &credential(url),
        ws_url(&format!("{url}/responses")).unwrap(),
        &Config::default(),
    );
    executor
        .ensure(&session, &target, &HeaderMap::new(), "gpt-fixture", false, None)
        .await
        .unwrap()
        .0
}

async fn read_text(reads: &mut mpsc::Receiver<Read>) -> String {
    match tokio::time::timeout(Duration::from_secs(5), reads.recv()).await {
        Ok(Some(Read::Text(text))) => text,
        Ok(Some(Read::Failed(error))) => panic!("read failed: {error}"),
        other => panic!("no upstream event: {}", other.is_ok()),
    }
}

/// What the mock upstream received, once `count` frames arrived.
async fn received(up: &Upstream, count: usize) -> Vec<String> {
    for _ in 0..250 {
        if up.frames.lock().unwrap().len() >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    up.frames.lock().unwrap().clone()
}

const INTERRUPT_R1: &str = r#"{"type":"response.interrupt","response_id":"r1","mode":"discard_partial_items"}"#;

/// Go `TestInterruptExecutionSessionRequiresActiveRead`: a socket kept between turns is
/// not the current upstream (the HTTP fallback may cancel locally); once a turn reads,
/// the interrupt reaches the socket byte for byte.
#[tokio::test]
async fn interrupt_needs_a_turn_reading_on_the_socket() {
    let (up, url) = upstream(vec![]).await;
    let executor = CodexExecutor::new().unwrap();
    assert_eq!(
        executor
            .interrupt_session("conn-1", INTERRUPT_R1.as_bytes(), |_| true)
            .await,
        Err(InterruptError::NoActive),
        "no session"
    );
    let conn = pooled(&executor, &url).await;
    assert_eq!(
        executor
            .interrupt_session("conn-1", INTERRUPT_R1.as_bytes(), |_| true)
            .await,
        Err(InterruptError::NoActive),
        "idle socket"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(up.frames.lock().unwrap().is_empty(), "the idle socket was written");

    let _reads = conn.activate();
    let mut checked = Vec::new();
    let check = |id: &str| {
        checked.push(id.to_owned());
        false
    };
    assert_eq!(
        executor
            .interrupt_session("conn-1", INTERRUPT_R1.as_bytes(), check)
            .await,
        Err(InterruptError::Rejected(
            "websocket credential is no longer enabled".into()
        )),
        "disabled credential"
    );
    assert_eq!(checked, ["codex-ws.json"], "the check gets the socket's credential");
    executor
        .interrupt_session("conn-1", INTERRUPT_R1.as_bytes(), |_| true)
        .await
        .unwrap();
    assert_eq!(received(&up, 1).await, [INTERRUPT_R1]);
}

/// Go `TestInterruptExecutionSessionCompletesDuringAuthCheck`: the response finishes
/// while the account check runs. The interrupt is then done, not forwarded: the socket's
/// state is read after the check.
#[tokio::test]
async fn interrupt_for_a_response_finished_during_the_auth_check_is_done() {
    let (up, url) = upstream(vec![Act::Send(vec![CREATED, COMPLETED])]).await;
    let executor = CodexExecutor::new().unwrap();
    let conn = pooled(&executor, &url).await;
    let mut reads = conn.activate();
    conn.send(r#"{"type":"response.create"}"#.into()).await.unwrap();
    read_text(&mut reads).await;
    read_text(&mut reads).await;
    // The turn is still reading when the check starts and done when it returns.
    let finish = || {
        conn.deactivate();
        true
    };
    executor
        .interrupt_session("conn-1", br#"{"type":"response.interrupt","response_id":"r1"}"#, |_| {
            finish()
        })
        .await
        .unwrap();
    conn.send("barrier".into()).await.unwrap();
    assert_eq!(received(&up, 2).await, [r#"{"type":"response.create"}"#, "barrier"]);
}

/// Go `TestInterruptExecutionSessionAfterTerminal`: a late interrupt for a finished
/// response is done, also while the next response runs, and never reaches upstream; an
/// unknown ID on an idle socket falls through to the HTTP fallback; after the socket is
/// lost there is no active upstream.
#[tokio::test]
async fn late_interrupts_for_finished_responses_are_done() {
    for terminal in [
        "response.completed",
        "response.done",
        "response.incomplete",
        "response.failed",
    ] {
        let finished: &'static str =
            Box::leak(format!(r#"{{"type":"{terminal}","response":{{"id":"r1","output":[]}}}}"#).into_boxed_str());
        let (up, url) = upstream(vec![
            Act::Send(vec![CREATED, finished]),
            Act::Send(vec![r#"{"type":"response.incomplete","response":{"id":"r2"}}"#]),
            Act::SendClose(vec![], 1000),
        ])
        .await;
        let executor = CodexExecutor::new().unwrap();
        let conn = pooled(&executor, &url).await;
        let interrupt = |id: &str| format!(r#"{{"type":"response.interrupt","response_id":"{id}"}}"#);
        let send = |id: &'static str| {
            let executor = &executor;
            async move {
                executor
                    .interrupt_session("conn-1", interrupt(id).as_bytes(), |_| true)
                    .await
            }
        };
        let mut reads = conn.activate();
        conn.send(r#"{"type":"response.create"}"#.into()).await.unwrap();
        read_text(&mut reads).await;
        read_text(&mut reads).await;
        conn.deactivate();
        for _ in 0..2 {
            assert_eq!(send("r1").await, Ok(()), "{terminal}: finished r1");
        }
        assert_eq!(
            send("unknown").await,
            Err(InterruptError::NoActive),
            "{terminal}: unknown"
        );

        let mut reads = conn.activate();
        assert_eq!(send("r1").await, Ok(()), "{terminal}: r1 while r2 runs");
        assert_eq!(send("r2").await, Ok(()), "{terminal}: active r2");
        read_text(&mut reads).await;
        conn.deactivate();
        for id in ["r1", "r2"] {
            assert_eq!(send(id).await, Ok(()), "{terminal}: finished {id}");
        }
        assert_eq!(
            received(&up, 2).await,
            [r#"{"type":"response.create"}"#.to_owned(), interrupt("r2")],
            "{terminal}: only the active response's interrupt reached upstream"
        );
        conn.send("bye".into()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), executor.ws.closed("conn-1"))
            .await
            .unwrap_or_else(|_| panic!("{terminal}: the disconnect was not reported"));
        assert_eq!(
            send("r2").await,
            Err(InterruptError::NoActive),
            "{terminal}: lost socket"
        );
    }
}

#[path = "codex_duplex_tests.rs"]
mod duplex;

/// `buildCodexResponsesWebsocketURL` answers, recorded from Go v8.0.35 with the inputs of `url.Parse` and
/// `URL.String()` (tests/reference/go_url).
#[test]
fn ws_url_follows_go() {
    let cases: Value = serde_json::from_str(include_str!("../tests/fixtures/go_url_string.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let input = case["in"].as_str().unwrap();
        let want = &case["codex_ws"];
        match ws_url(input) {
            Ok(got) => assert_eq!(Some(got.as_str()), want["out"].as_str(), "{input}"),
            Err(e) => {
                assert_eq!(
                    String::from_utf8_lossy(&e.body),
                    want["err"].as_str().unwrap(),
                    "{input}"
                );
                // A plain Go error before dialing: no status, no retry round, and the
                // model cools for the credential.
                assert_eq!((e.status, e.scope), (0, cpa_core::exec::FailureScope::Model), "{input}");
            }
        }
    }
}

/// Go v8.0.45 `TestIssue7017CapacityClassificationBoundaries`: which 429 bodies are
/// transient rate limits.
#[test]
fn transient_capacity_boundaries_match_go() {
    for (body, want) in [
        (
            r#"{"error":{"type":"rate_limit_error","code":"turn_rate_limit_exceeded","message":"Codex is at capacity, please try again later"}}"#,
            true,
        ),
        (r#"{"error":{"code":"turn_rate_limit_exceeded"}}"#, true),
        (r#"{"code":"turn_rate_limit_exceeded"}"#, true),
        (r#"{"body":{"error":{"code":"turn_rate_limit_exceeded"}}}"#, true),
        (r#"{"error":{"code":" Turn_Rate_Limit_Exceeded "}}"#, true),
        (
            r#"{"error":{"type":"server_error","message":"docs mention turn_rate_limit_exceeded"}}"#,
            false,
        ),
        (
            r#"{"error":{"type":"rate_limit_error","code":"rate_limit_exceeded","message":"Too many requests"}}"#,
            false,
        ),
        (
            r#"{"error":{"type":"rate_limit_error","message":"Codex is at capacity, please try again later"}}"#,
            true,
        ),
        (
            r#"{"error":{"type":"rate_limit_error","code":"rate_limit_exceeded","message":"Codex is at capacity"}}"#,
            false,
        ),
        (
            r#"{"model":"gpt-6.1-sol","error":{"type":"rate_limit_error","code":"rate_limit_exceeded","message":"Codex is at capacity"}}"#,
            false,
        ),
        (r#"{"error":{"code":"model_at_capacity","message":"busy"}}"#, true),
        (
            r#"{"error":{"type":"server_error","message":"Codex is at capacity"}}"#,
            false,
        ),
        (
            r#"{"error":{"type":"rate_limit_error","param":"Codex is at capacity"}}"#,
            false,
        ),
        (
            r#"{"error":{"message":"Selected model is at capacity. Please try a different model."}}"#,
            true,
        ),
        (
            r#"{"error":{"type":"usage_limit_reached","code":"turn_rate_limit_exceeded"}}"#,
            false,
        ),
    ] {
        let error = response::status_error(429, body.as_bytes(), HeaderMap::new(), false);
        assert_eq!(crate::is_transient_rate_limit(&error), want, "{body}");
    }
    // A capacity body promotes a non-429 status; an explicit other code keeps it.
    let promoted = response::status_error(
        503,
        br#"{"error":{"code":"turn_rate_limit_exceeded"}}"#,
        HeaderMap::new(),
        false,
    );
    assert_eq!(promoted.status, 429);
    let kept = response::status_error(
        503,
        br#"{"error":{"code":"rate_limit_exceeded","message":"model is at capacity"}}"#,
        HeaderMap::new(),
        false,
    );
    assert_eq!(kept.status, 503);
}

/// Go v8.0.45 `TestIssue7017TurnRateLimitWebsocket` and v8.0.76
/// `TestIssue7600CodexWebsocketOverloadExplicit503HonorsRetryAfter`,
/// `TestIssue7600HintPrecedencePreservedWithNestedHeaders`, plus 7dd360d9's inferred status.
#[test]
fn websocket_error_hints_follow_go() {
    let secs = Duration::from_secs;
    for (payload, status, hint) in [
        (
            r#"{"type":"error","status":429,"headers":{"Retry-After":"120"},"error":{"type":"rate_limit_error","code":"turn_rate_limit_exceeded","message":"Codex is at capacity"}}"#,
            429,
            Some(secs(120)),
        ),
        (
            r#"{"type":"error","status":429,"body":{"error":{"type":"rate_limit_error","code":"turn_rate_limit_exceeded","message":"Codex is at capacity"}}}"#,
            429,
            None,
        ),
        (
            r#"{"type":"error","status":503,"error":{"message":"overloaded","type":"service_unavailable_error","code":"server_is_overloaded","headers":{"retry-after":"326","retry-after-ms":"326000"}},"sequence_number":3}"#,
            503,
            Some(secs(326)),
        ),
        (
            r#"{"type":"error","status":503,"headers":{"retry-after":"303"},"error":{"message":"overloaded","type":"service_unavailable_error","code":"server_is_overloaded"}}"#,
            503,
            Some(secs(303)),
        ),
        // Outer headers shadow nested ones.
        (
            r#"{"type":"error","status":503,"headers":{"retry-after":"5"},"error":{"code":"server_is_overloaded","headers":{"Retry-After":"50"}}}"#,
            503,
            Some(secs(5)),
        ),
        // The quota reset, then the connection limit, win over a header.
        (
            r#"{"type":"error","status":429,"error":{"type":"usage_limit_reached","message":"limit","resets_in_seconds":3600,"headers":{"retry-after":"15"}}}"#,
            429,
            Some(secs(3600)),
        ),
        (
            r#"{"type":"error","status":429,"error":{"code":"websocket_connection_limit_reached","message":"too many","headers":{"retry-after":"30"}}}"#,
            429,
            Some(Duration::ZERO),
        ),
        // No status but headers: the status is inferred from the error.
        (
            r#"{"type":"error","headers":{"retry-after":"9"},"error":{"type":"rate_limit_error","code":"turn_rate_limit_exceeded","message":"busy"}}"#,
            429,
            Some(secs(9)),
        ),
        (
            r#"{"type":"error","error":{"code":"server_is_overloaded","message":"busy","headers":{"retry-after":"9"}}}"#,
            503,
            Some(secs(9)),
        ),
        (
            r#"{"type":"error","body":{"error":{"code":"turn_rate_limit_exceeded","headers":{"retry-after":"7"}}}}"#,
            429,
            Some(secs(7)),
        ),
        (
            r#"{"type":"error","code":"turn_rate_limit_exceeded","message":"busy","headers":{"retry-after":"4"}}"#,
            429,
            Some(secs(4)),
        ),
    ] {
        let error = ws_error(payload, false).unwrap_or_else(|| panic!("{payload}: not classified"));
        assert_eq!((error.status, error.retry_after), (status, hint), "{payload}");
    }
    let transient = ws_error(
        r#"{"type":"error","status":429,"error":{"code":"turn_rate_limit_exceeded","message":"busy"}}"#,
        false,
    )
    .unwrap();
    assert!(crate::is_transient_rate_limit(&transient));
    for frame in [
        r#"{"type":"error","code":"turn_rate_limit_exceeded","message":"busy","headers":{"retry-after":"4"}}"#,
        r#"{"type":"error","body":{"error":{"code":"turn_rate_limit_exceeded"}},"headers":{"retry-after":"4"}}"#,
        r#"{"type":"error","response":{"error":{"code":"turn_rate_limit_exceeded"}},"headers":{"retry-after":"4"}}"#,
        // An explicit status keeps v8.0.35's body, which drops the top-level code.
        r#"{"type":"error","status":429,"code":"turn_rate_limit_exceeded","message":"busy"}"#,
        r#"{"type":"error","status":429,"response":{"error":{"code":"turn_rate_limit_exceeded"}}}"#,
    ] {
        let error = ws_error(frame, false).unwrap();
        assert!(crate::is_transient_rate_limit(&error), "{frame}");
    }
    let quota = ws_error(
        r#"{"type":"error","status":429,"code":"turn_rate_limit_exceeded","response":{"error":{"type":"usage_limit_reached","resets_in_seconds":37}},"headers":{"retry-after":"4"}}"#,
        false,
    )
    .unwrap();
    assert!(!crate::is_transient_rate_limit(&quota));
    assert_eq!(quota.retry_after, Some(secs(37)));
    // Without headers, a frame with no status is still not a status error.
    assert!(ws_error(r#"{"type":"error","error":{"code":"server_is_overloaded"}}"#, false).is_none());
}

#[test]
fn usage_resets_beat_the_header_without_changing_the_client_body() {
    let frame = r#"{"type":"error","status":429,"error_type":"usage_limit_reached","resets_in_seconds":3600,"headers":{"retry-after":"1"}}"#;
    let ws = ws_error(frame, false).unwrap();
    assert_eq!(ws.scope, FailureScope::Credential);
    assert_eq!(
        &ws.body[..],
        br#"{"status":429,"error":{"type":"server_error","message":"Too Many Requests"}}"#
    );
    let raw = br#"{ "response":{"error":{"type":"usage_limit_reached","resets_in_seconds":3600}} }"#;
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", "1".parse().unwrap());
    let http = response::status_error(429, raw, headers, false);
    assert_eq!(http.scope, FailureScope::Model);
    assert_eq!(&http.body[..], raw);
    assert_eq!([ws.retry_after, http.retry_after], [Some(Duration::from_secs(3600)); 2]);
}

#[test]
fn stream_resets_follow_the_selected_error_after_rewrites() {
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    for (fields, expected) in [
        (format!(r#", "resets_at":{reset}, "resets_in_seconds":10"#), 3598..=3600),
        (String::new(), 1..=1),
        (
            r#", "message":"Invalid signature in thinking block", "resets_in_seconds":3600"#.into(),
            1..=1,
        ),
        (
            r#", "error":{"type":"usage_limit_reached"}, "resets_in_seconds":3600"#.into(),
            1..=1,
        ),
    ] {
        let event =
            format!(r#"{{"type":"error","error_type":"usage_limit_reached","headers":{{"retry-after":"1"}}{fields}}}"#);
        let (error, body) = response::terminal_failure(&event, false).unwrap();
        assert_eq!(error.scope, FailureScope::Credential);
        assert!(expected.contains(&error.retry_after.unwrap().as_secs()), "{event}");
        assert!(!body.contains("resets_") && !String::from_utf8_lossy(&error.body).contains("resets_"));
    }
}

/// v8.1.31 5a373ede: an explicit nested status wins over the inferred one, so a 429 rule
/// still sees the 429 of an overloaded body.
#[test]
fn websocket_nested_statuses_beat_inference() {
    for (frame, status) in [
        (
            r#"{"type":"error","headers":{"x-request-id":"r"},"body":{"status":429,"error":{"type":"service_unavailable_error","code":"server_is_overloaded","message":"busy"}}}"#,
            429,
        ),
        (
            r#"{"type":"error","error":{"status_code":429,"code":"server_is_overloaded","message":"busy"}}"#,
            429,
        ),
        (
            r#"{"type":"error","response":{"error":{"status":408,"message":"slow"}}}"#,
            408,
        ),
    ] {
        let error = ws_error(frame, false).unwrap_or_else(|| panic!("{frame}: not classified"));
        assert_eq!(error.status, status, "{frame}");
    }
}

/// Only the frame's top-level `headers` reach the client (v8.0.35's
/// `statusErrWithHeaders`); nested copies inside the error body still give the hint.
#[test]
fn websocket_error_addon_keeps_only_top_level_headers() {
    let frame = r#"{"type":"error","status":429,"headers":{"x-request-id":"r1"},"body":{"headers":{"x-upstream-secret":"s1"}},"error":{"code":"turn_rate_limit_exceeded","message":"busy","headers":{"retry-after":"9","set-cookie":"session=s2"}}}"#;
    let error = ws_error(frame, false).unwrap();
    assert_eq!(error.retry_after, Some(Duration::from_secs(9)));
    let addon = error.addon.expect("top-level headers");
    assert_eq!(error.headers, addon, "usage sees only the top-level headers");
    let names: Vec<_> = addon.keys().map(|k| k.as_str()).collect();
    assert_eq!(names, ["x-request-id"]);
    let nested_only = r#"{"type":"error","status":503,"error":{"code":"server_is_overloaded","headers":{"retry-after":"9","set-cookie":"session=s2"}}}"#;
    let error = ws_error(nested_only, false).unwrap();
    assert!(error.addon.is_none() && error.headers.is_empty());
    assert_eq!(error.retry_after, Some(Duration::from_secs(9)));
}

/// Go v8.1.31 `codexTerminalFailureBody`: `error` events read `error`, `body.error`, then
/// `response.error`; `response.failed` reads `response.error` first; nulls are skipped,
/// and the event's status reaches the body and the error.
#[test]
fn terminal_failure_bodies_follow_go_order_and_status() {
    for (event, status, message) in [
        (
            r#"{"type":"error","status":429,"body":{"error":{"type":"server_error","message":"slow down"}}}"#,
            429,
            "slow down",
        ),
        (
            r#"{"type":"error","error":null,"body":{"status_code":429,"error":{"message":"nested"}}}"#,
            429,
            "nested",
        ),
        (
            r#"{"type":"response.failed","error":{"message":"outer"},"response":{"error":{"message":"inner"}}}"#,
            502,
            "inner",
        ),
        (
            r#"{"type":"response.failed","response":{"error":null},"body":{"error":{"message":"body","code":"rate_limit_exceeded"}}}"#,
            429,
            "body",
        ),
    ] {
        let (error, body) = response::terminal_failure(event, false).unwrap();
        assert_eq!(error.status, status, "{event}: {body}");
        assert_eq!(gjson::get(&body, "error.message").str(), message, "{event}");
    }
}

/// A wait no Go duration holds is no hint where it is read, so the next source applies.
#[test]
fn unrepresentable_codex_hints_fall_back() {
    let huge = r#"{"error":{"type":"usage_limit_reached","message":"limit","resets_in_seconds":10000000000000}}"#;
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", "30".parse().unwrap());
    let error = response::status_error(429, huge.as_bytes(), headers, false);
    assert_eq!(error.retry_after, Some(Duration::from_secs(30)));
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", "10000000000000".parse().unwrap());
    let error = response::status_error(503, b"{}", headers, false);
    assert_eq!(error.retry_after, None);
}

/// Go flags a turn limit before `classifyCodexStatusError` rewrites the body; the flag is
/// the error's own, so no header carries it to usage records or the client.
#[test]
fn turn_limit_flag_survives_the_body_rewrite() {
    let raw = r#"{"error":{"type":"rate_limit_error","code":"turn_rate_limit_exceeded","message":"Turn limit (invalid_encrypted_content)"}}"#;
    let error = response::status_error(429, raw.as_bytes(), HeaderMap::new(), false);
    assert!(String::from_utf8_lossy(&error.body).contains("thinking_signature_invalid"));
    assert_eq!(error.transient_rate_limit, Some(true));
    assert!(crate::is_transient_rate_limit(&error));
    assert!(error.headers.is_empty(), "{:?}", error.headers);
    let plain = r#"{"error":{"type":"rate_limit_error","code":"rate_limit_exceeded","message":"slow"}}"#;
    let error = response::status_error(429, plain.as_bytes(), HeaderMap::new(), false);
    assert!(!crate::is_transient_rate_limit(&error));

    // Only the code-less frame takes the transient path. Both keep the same
    // v8.0.35 wire body, which omits the explicit code.
    for (code, transient) in [(r#""code":"rate_limit_exceeded","#, false), ("", true)] {
        let frame = format!(
            r#"{{"type":"error","status":429,{code}"body":{{"message":"model is at capacity"}},"headers":{{"retry-after":"1"}}}}"#
        );
        let error = ws_error(&frame, false).unwrap();
        assert_eq!(error.retry_after, Some(Duration::from_secs(1)));
        assert_eq!(crate::is_transient_rate_limit(&error), transient, "{frame}");
    }
}

#[test]
fn quota_scope_precedes_the_signature_rewrite_but_reset_parsing_follows_it() {
    for (message, seconds) in [("limit reached", 3600), ("invalid_encrypted_content", 5)] {
        let raw =
            format!(r#"{{"error":{{"type":"usage_limit_reached","message":"{message}","resets_in_seconds":3600}}}}"#);
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "5".parse().unwrap());
        let error = response::status_error(429, raw.as_bytes(), headers, false);
        assert_eq!(error.scope, FailureScope::Credential);
        assert_eq!(error.retry_after, Some(Duration::from_secs(seconds)));
        assert_eq!(
            String::from_utf8_lossy(&error.body).contains("thinking_signature_invalid"),
            seconds == 5
        );
    }
}

/// An earlier `error: null` is skipped when the body is built, as the status reader skips
/// it, so the nested message a rule matches survives; header objects never reach it.
#[test]
fn websocket_error_bodies_skip_nulls_and_drop_headers() {
    let frame = r#"{"type":"error","error":null,"response":{"error":{"status":429,"message":"slow down now","headers":{"set-cookie":"s=1"}}}}"#;
    let error = ws_error(frame, false).unwrap();
    assert_eq!(error.status, 429);
    let body = String::from_utf8_lossy(&error.body).into_owned();
    assert_eq!(gjson::get(&body, "error.message").str(), "slow down now", "{body}");
    assert!(!body.contains("set-cookie"), "{body}");
    let event = r#"{"type":"response.failed","response":{"error":{"message":"busy","headers":{"set-cookie":"s=1","retry-after":"4"}}}}"#;
    let (error, body) = response::terminal_failure(event, false).unwrap();
    assert_eq!(error.retry_after, Some(Duration::from_secs(4)));
    assert!(!body.contains("set-cookie"), "{body}");
}
/// Header objects inside an HTTP error body never reach the client body: every duplicate
/// of a `headers` key goes, also from a body without a message to classify.
#[test]
fn http_error_bodies_drop_every_header_object() {
    // With no message, auth_unavailable copies the entire sanitized body into one.
    let body = br#"{"error":{"type":"authentication_error","headers":{"Authorization":"Bearer fake"}},"headers":{"cookie":"session=1"}}"#;
    let error = response::status_error(401, body, HeaderMap::new(), false);
    assert_eq!(
        gjson::get(&String::from_utf8_lossy(&error.body), "error.message").str(),
        r#"{"error":{"type":"authentication_error"}}"#
    );
    let duplicated = r#"{"error":{"headers":{"x-a":"1"},"message":"m","headers":{"set-cookie":"s=1"}}}"#;
    let stripped = response::strip_error_headers(duplicated).unwrap();
    assert!(!stripped.contains("headers"), "{stripped}");
    assert!(stripped.contains(r#""message":"m""#), "{stripped}");
    for body in [
        duplicated,
        r#"{"error":{"message":"m"},"error":{"heade\u0072s":{"set-cookie":"s=1"}}}"#,
        r#"{"error":{"code":"server_is_overloaded","headers":{"set-cookie":"s=1"}}}"#,
        r#"{"body":{"headers":{"authorization":"Bearer sk-x"}},"error":{"type":"server_error"}}"#,
    ] {
        for status in [429, 500, 503] {
            let error = response::status_error(status, body.as_bytes(), HeaderMap::new(), false);
            let sent = String::from_utf8_lossy(&error.body);
            assert!(
                !sent.contains("s=1") && !sent.contains("sk-x") && !sent.contains("x-a"),
                "{status} {body}: {sent}"
            );
        }
    }
}
