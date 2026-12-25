//! Codex one-shot dictation, an addition to Go: one recording in, its transcript out.
//!
//! Codex posts `{base}/transcribe` with a multipart `file` part (Desktop adds `language`)
//! and reads `{"text": ...}`. The multipart body is forwarded byte for byte on a Codex
//! OAuth credential, and the upstream answer comes back with its status. Request logging
//! skips both paths (`request_logging::eligible`).

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::Response;
use cpa_exec::codex_live::{self as live, BodyError, LiveTarget};

use super::http::{HANDSHAKE_HEADERS, ReadError, copy_headers, header_text, read_limited, written};
use super::{header_session, live_error, select_oauth, trace, with_trace};
use crate::runtime::Runtime;

/// The whole multipart body. OpenAI's transcription API takes files up to 25 MB; the
/// dictation endpoint's own limit is not published.
const MAX_UPLOAD: usize = 32 << 20;

/// `POST /backend-api/transcribe` and `/transcribe`.
// ponytail: one selection, no failover, outcome or usage record, like the live calls;
// retry another account on 401/429 if dictation turns out to hit account limits.
pub(super) async fn transcribe(State(rt): State<Arc<Runtime>>, headers: HeaderMap, body: Body) -> Response {
    let fail = |status, message: &str| live_error(false, status, message);
    // Home picks a credential by model, and a recording names none.
    if rt.remote_dispatch().is_some() {
        return fail(501, "Codex dictation is not supported in Home mode");
    }
    let content_type = header_text(&headers, header::CONTENT_TYPE);
    let media = content_type.split(';').next().unwrap_or_default().trim();
    if !media.eq_ignore_ascii_case("multipart/form-data") {
        return fail(415, "Codex dictation request must be multipart/form-data");
    }
    let body = match read_limited(body, MAX_UPLOAD).await {
        Ok(body) => body,
        Err(ReadError::TooLarge) => return fail(413, "Codex dictation request body too large"),
        Err(ReadError::Read(e, status)) => {
            return fail(status, &format!("failed to read Codex dictation request: {e}"));
        }
    };
    let cfg = rt.config();
    // The recording is not JSON, so the session comes from the headers alone.
    let lease = match select_oauth(&rt, &cfg, None, &headers, &[], None, "", "http").await {
        Ok((lease, _)) => lease,
        Err(rejection) => return rejection.render(false),
    };
    let trace = trace(&lease.credential);
    let traced = |response| with_trace(response, &trace);
    // Only these: the client's key, cookies and account ID stay here.
    let mut upstream_headers = vec![("Content-Type".to_owned(), content_type)];
    for name in ["User-Agent", "Originator"] {
        let value = header_text(&headers, name);
        if !value.is_empty() {
            upstream_headers.push((name.into(), value));
        }
    }
    let target = LiveTarget {
        credential: &lease.credential,
        cfg: &cfg,
        client: &headers,
        session: header_session(&headers, &[], None, ""),
        capture: Default::default(),
    };
    let upstream = match rt
        .executors
        .codex
        .transcribe(&target, upstream_headers, Bytes::from(body))
        .await
    {
        Ok(upstream) => upstream,
        Err(e) => {
            let status = if e.status == 0 { 502 } else { e.status };
            return traced(fail(status, &String::from_utf8_lossy(&e.body)));
        }
    };
    let status = upstream.status;
    let mut response_headers = HeaderMap::new();
    copy_headers(&mut response_headers, &upstream.headers, &["content-type"]);
    copy_headers(&mut response_headers, &upstream.headers, &HANDSHAKE_HEADERS);
    let (data, error) = live::read_limited(upstream).await;
    traced(match error {
        None => written(status, response_headers, data),
        Some(BodyError::TooLarge) => fail(502, "Codex dictation response body too large"),
        Some(BodyError::Read(_)) => fail(502, "Failed to read Codex dictation response"),
    })
}
