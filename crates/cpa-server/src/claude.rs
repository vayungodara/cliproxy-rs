//! Anthropic Messages routes (sdk/api/handlers/claude/code_handlers.go).

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{MatchedPath, OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use cpa_core::exec::{Caller, ExecError, Operation};
use cpa_core::format::Format;
use serde_json::Value;

use crate::dispatch::{self, Call, Done};
use crate::respond::{self, Writer};
use crate::{Runtime, errors, gojson};

const DD_PREFIX: &str = "claude-fable-5-dd-";

/// Go `ResolveClaudeModelIDPrefix`: `claude-fable-5-dd-<reversed>` names the reversed
/// model, which the Anthropic catalog advertises for non-Claude IDs.
pub fn resolve_dd(id: &str) -> String {
    let (base, suffix) = match id.rfind('(') {
        Some(i) if id.ends_with(')') => (&id[..i], Some(&id[i + 1..id.len() - 1])),
        _ => (id, None),
    };
    let Some(encoded) = base.strip_prefix(DD_PREFIX).filter(|e| !e.is_empty()) else {
        return id.to_owned();
    };
    let resolved: String = encoded.chars().rev().collect();
    match suffix {
        Some(s) => format!("{resolved}({s})"),
        None => resolved,
    }
}

/// Go `EnsureClaudeModelIDPrefix`.
pub fn ensure_dd(id: &str) -> String {
    if id.is_empty() || id.starts_with("claude-") {
        id.to_owned()
    } else {
        format!("{DD_PREFIX}{}", id.chars().rev().collect::<String>())
    }
}

pub async fn messages(
    State(rt): State<Arc<Runtime>>,
    Extension(caller): Extension<Caller>,
    peer: dispatch::Peer,
    matched: Option<MatchedPath>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    handle(
        rt,
        caller,
        dispatch::peer(peer),
        &uri,
        matched.as_ref(),
        headers,
        body,
        Operation::Generate,
    )
    .await
}

pub async fn count_tokens(
    State(rt): State<Arc<Runtime>>,
    Extension(caller): Extension<Caller>,
    peer: dispatch::Peer,
    matched: Option<MatchedPath>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    handle(
        rt,
        caller,
        dispatch::peer(peer),
        &uri,
        matched.as_ref(),
        headers,
        body,
        Operation::CountTokens,
    )
    .await
}

/// Go `GetAlt`: `alt` when present (even empty), else `$alt`; `sse` and the empty
/// string both mean none, as Go's `""`.
pub fn alt(query: &str) -> Option<String> {
    let value = crate::access::query_get(query, "alt").or_else(|| crate::access::query_get(query, "$alt"))?;
    let value = String::from_utf8_lossy(&value).into_owned();
    (!value.is_empty() && value != "sse").then_some(value)
}

/// Reads the top-level fields a route needs without materializing the rest.
pub fn peek(body: &[u8]) -> serde_json::Map<String, Value> {
    #[derive(serde::Deserialize, Default)]
    struct Peek {
        #[serde(default)]
        model: Option<Value>,
        #[serde(default)]
        stream: Option<Value>,
    }
    let peek: Peek = serde_json::from_slice(body).unwrap_or_default();
    let mut out = serde_json::Map::new();
    if let Some(m) = peek.model {
        out.insert("model".into(), m);
    }
    if let Some(s) = peek.stream {
        out.insert("stream".into(), s);
    }
    out
}

/// gin `GetRawData` failure: 400 `Invalid request: ...`.
pub fn read_failed(rejection: &BytesRejection) -> Response {
    let (status, reason) = read_error(rejection);
    respond::error_detail(status, &format!("Invalid request: {reason}"), "invalid_request_error")
}

/// The status and text for a failed body read: Go's `HTTPStatusFromErrorOr(err, 400)`
/// and `err.Error()`, which is 413 for the configured body limit; the default cap
/// ([`crate::MAX_REQUEST_BYTES`]) answers the same.
pub(crate) fn read_error(rejection: &BytesRejection) -> (u16, String) {
    if crate::body_limit::is_too_large(rejection) || rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        (413, crate::body_limit::MESSAGE.to_owned())
    } else {
        (400, rejection.body_text())
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle(
    rt: Arc<Runtime>,
    caller: Caller,
    peer: Option<std::net::SocketAddr>,
    uri: &axum::http::Uri,
    matched: Option<&MatchedPath>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
    operation: Operation,
) -> Response {
    // Latency marks for examples/claude_latency.rs; free unless a subscriber enables them.
    tracing::trace!(target: "cpa_latency", stage = "handler");
    let mut body = match body {
        Ok(body) => body,
        Err(rejection) => return read_failed(&rejection),
    };
    let fields = peek(&body);
    let raw_model = gojson::gjson_string(fields.get("model"));
    let resolved = resolve_dd(&raw_model);
    if resolved != raw_model
        && let Some(updated) = cpa_common::json::try_set_str(&body, "model", &resolved).ok()
    {
        body = Bytes::from(updated);
    }
    // Go: anything but a missing or literal-false `stream` takes the streaming path.
    let stream = operation == Operation::Generate && !matches!(fields.get("stream"), None | Some(Value::Bool(false)));
    let call = Call {
        entry: Format::Claude,
        response: Format::Claude,
        operation,
        model: resolved,
        body,
        stream,
        // Go passes no alt to the streaming path.
        alt: if stream {
            None
        } else {
            alt(uri.query().unwrap_or_default())
        },
        headers,
        caller,
        forced_provider: None,
        selection_model: None,
        execution_session: None,
        request_path: dispatch::route_path(matched, uri),
        peer,
        turn: None,
        media: None,
    };
    let keepalive = respond::keepalive(&rt.config());
    dispatch::serve(&rt, call, move |result| async move {
        match result {
            Err(failure) => errors::claude(&failure),
            Ok(Done::Buffered { body, .. }) => respond::json(200, "application/json", body),
            Ok(Done::Stream { first, rest, .. }) => {
                respond::sse(respond::stream(first, rest, ClaudeSse::default(), keepalive))
            }
        }
    })
    .await
}

/// Go `claudeSSEStreamState` (4f2e5270), fed every byte written to the client. It
/// parses whole SSE events, so an `error` or `message_stop` inside a multi-line JSON
/// value does not count. After an error event the stream's terminal error writes
/// nothing more (7f2f17d7); a clean end without `message_stop` or an error event
/// writes a 502 error; a generated error starts on a fresh event.
struct ClaudeSse {
    saw_error_event: bool,
    saw_message_stop: bool,
    saw_bare_message_json: bool,
    /// Line feeds at the end of the output so far (CR ignored), capped at 2.
    trailing_newlines: u8,
    current_event: String,
    /// The current event's `data:` payloads, trimmed and joined with LF.
    event_data: Vec<u8>,
    has_data: bool,
    /// The unterminated last line of the output so far.
    line: Vec<u8>,
}

impl Default for ClaudeSse {
    fn default() -> Self {
        Self {
            saw_error_event: false,
            saw_message_stop: false,
            saw_bare_message_json: false,
            trailing_newlines: 2,
            current_event: String::new(),
            event_data: Vec::new(),
            has_data: false,
            line: Vec::new(),
        }
    }
}

impl ClaudeSse {
    fn observe_chunk(&mut self, chunk: &[u8]) {
        for b in chunk {
            match b {
                b'\r' => {}
                b'\n' => self.trailing_newlines = (self.trailing_newlines + 1).min(2),
                _ => self.trailing_newlines = 0,
            }
        }
        let mut rest = chunk;
        while let Some(pos) = rest.iter().position(|b| *b == b'\n') {
            if self.line.is_empty() {
                self.observe_line(&rest[..pos]);
            } else {
                let mut line = std::mem::take(&mut self.line);
                line.extend_from_slice(&rest[..pos]);
                self.observe_line(&line);
            }
            rest = &rest[pos + 1..];
        }
        self.line.extend_from_slice(rest);
    }

    /// `FlushPendingLine`.
    fn flush_pending_line(&mut self) {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.observe_line(&line);
        }
        self.flush_event_data();
    }

    fn flush_event_data(&mut self) {
        if !self.has_data {
            return;
        }
        let data = std::mem::take(&mut self.event_data);
        self.has_data = false;
        let joined = data.trim_ascii();
        if !joined.is_empty() && cpa_common::json::valid(joined) {
            self.observe_payload(joined, true);
        }
    }

    fn observe_line(&mut self, line: &[u8]) {
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            self.flush_event_data();
            self.current_event.clear();
        } else if let Some(name) = trimmed.strip_prefix(b"event:") {
            self.current_event = String::from_utf8_lossy(name.trim_ascii()).into_owned();
        } else if let Some(payload) = trimmed.strip_prefix(b"data:") {
            let payload = payload.trim_ascii();
            if !payload.is_empty() {
                if self.has_data {
                    self.event_data.push(b'\n');
                }
                self.event_data.extend_from_slice(payload);
                self.has_data = true;
            }
        } else if trimmed.starts_with(b"{") && cpa_common::json::valid(trimmed) {
            self.observe_payload(trimmed, false);
        }
    }

    fn observe_payload(&mut self, payload: &[u8], has_data_prefix: bool) {
        let root = cpa_common::json::parse(payload);
        match &*root.get("type").str() {
            "message_stop" => self.saw_message_stop = true,
            "error" => self.saw_error_event = true,
            "message" => {
                if !has_data_prefix && !root.get("stop_reason").str().trim().is_empty() {
                    self.saw_message_stop = true;
                    self.saw_bare_message_json = true;
                }
            }
            _ => {
                if has_data_prefix && self.current_event == "error" && root.get("error").exists() {
                    self.saw_error_event = true;
                }
            }
        }
    }

    /// `ensureSSEEventBoundary`: end the open event before anything generated.
    fn boundary(&mut self) -> Option<Bytes> {
        if self.saw_bare_message_json {
            return None;
        }
        let pad = match self.trailing_newlines {
            0 => Some(Bytes::from_static(b"\n\n")),
            1 => Some(Bytes::from_static(b"\n")),
            _ => None,
        };
        self.trailing_newlines = 2;
        pad
    }

    /// `WriteTerminalError`.
    fn terminal(&mut self, status: u16, text: &str) -> Vec<Bytes> {
        self.flush_pending_line();
        let mut out: Vec<Bytes> = self.boundary().into_iter().collect();
        if !self.saw_error_event {
            let body = errors::claude_body(status, text);
            out.push(Bytes::from(format!("event: error\ndata: {body}\n\n")));
        }
        out
    }
}

impl Writer for ClaudeSse {
    fn chunk(&mut self, event: Bytes) -> Vec<Bytes> {
        self.observe_chunk(&event);
        vec![event]
    }

    fn error(&mut self, error: &ExecError) -> Vec<Bytes> {
        let status = crate::classify::response_status(error);
        self.terminal(status, &crate::classify::error_text(error))
    }

    /// `CloseError`, then `WriteDone`.
    fn end(&mut self) -> Vec<Bytes> {
        self.flush_pending_line();
        if !self.saw_message_stop && !self.saw_error_event {
            return self.terminal(502, "upstream stream closed before message_stop");
        }
        self.boundary().into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Go `GetAlt` goldens (tests/reference/server/main.go `alts`): an empty `alt`
    /// stops the `$alt` fallback and means none.
    #[test]
    fn alt_matches_go() {
        let fixture: Value = serde_json::from_str(include_str!("../tests/fixtures/server_go.json")).unwrap();
        let cases = fixture["alt"].as_array().unwrap();
        assert_eq!(cases.len(), 13);
        for case in cases {
            let want = case["out"].as_str().unwrap();
            let got = alt(case["in"].as_str().unwrap());
            assert_eq!(got.as_deref().unwrap_or(""), want, "query {}", case["in"]);
            assert_eq!(got.is_some(), !want.is_empty());
        }
    }

    #[test]
    fn dd_model_ids_round_trip_like_go() {
        assert_eq!(ensure_dd("gpt-5.5"), "claude-fable-5-dd-5.5-tpg");
        assert_eq!(ensure_dd("claude-opus-5"), "claude-opus-5");
        assert_eq!(resolve_dd("claude-fable-5-dd-5.5-tpg(high)"), "gpt-5.5(high)");
        assert_eq!(resolve_dd("claude-fable-5-dd-"), "claude-fable-5-dd-");
        assert_eq!(resolve_dd("claude-opus-5"), "claude-opus-5");
    }

    #[test]
    fn peek_fields_are_independent() {
        let fields = peek(br#"{"model":" claude-opus-5 ","stream":"yes","x":[1]}"#);
        assert_eq!(gojson::gjson_string(fields.get("model")), " claude-opus-5 ");
        assert_eq!(fields.get("stream"), Some(&Value::String("yes".into())));
        assert!(peek(b"not json").is_empty());
    }
}
