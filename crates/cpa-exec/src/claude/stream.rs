//! Native Claude SSE relay (claude_executor_stream.go).
//!
//! Upstream bytes are read as lines like Go's `bufio.Scanner` (LF split, one
//! trailing CR dropped), MCP aliases are restored per line, and each blank line ends
//! an event. Each whole event is inspected once (4f2e5270): the relay stops after the
//! event whose joined `data:` payload is `message_stop` or `error`, so anything an
//! upstream appends after it is never forwarded. A stream that ends any other way
//! fails exactly once: a transport read failure becomes Go's `unexpected EOF`, an
//! `error` event a 502 carrying its payload, and a clean end a 502
//! `upstream stream closed before message_stop`.

use std::collections::VecDeque;
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use cpa_core::exec::{ExecError, ExecStream, FailureScope};
use futures_util::StreamExt;

use super::alias::{self, Reverse};
use crate::rawjson;

/// Go `bufio.Scanner` buffer limit (50 MB).
const MAX_LINE: usize = 52_428_800;

/// `observeClaudeStreamJSONPayload`.
fn observe_payload(payload: &str, has_data_prefix: bool, message_id: &mut String, completed: &mut bool) {
    match rawjson::get(payload, "type").str() {
        "message_start" => {
            let id = rawjson::string(payload, "message.id");
            if !id.trim().is_empty() {
                *message_id = id.trim().to_owned();
            }
        }
        "message_stop" => *completed = true,
        // A bare (non-SSE) final message, as some Claude-compatible upstreams send.
        "message" if !has_data_prefix && !rawjson::string(payload, "stop_reason").trim().is_empty() => {
            let id = rawjson::string(payload, "id");
            if !id.trim().is_empty() {
                *message_id = id.trim().to_owned();
            }
            *completed = true;
        }
        _ => {}
    }
}

/// `observeClaudeSSEEvent` (4f2e5270): the event's `data:` payloads joined with LF
/// decide its type, so a `data:` line inside a multi-line JSON value is not an event
/// of its own. Returns the payload of an `error` event, which ends the stream.
fn observe_event(event: &[u8], message_id: &mut String, completed: &mut bool) -> Option<String> {
    let mut joined = Vec::new();
    let mut has_data = false;
    for line in event.split(|b| *b == b'\n') {
        let Some(payload) = line.trim_ascii().strip_prefix(b"data:") else {
            continue;
        };
        let payload = payload.trim_ascii();
        if payload.is_empty() {
            continue;
        }
        if has_data {
            joined.push(b'\n');
        }
        joined.extend_from_slice(payload);
        has_data = true;
    }
    if !has_data {
        let trimmed = event.trim_ascii();
        if trimmed.starts_with(b"{")
            && let Ok(payload) = std::str::from_utf8(trimmed)
            && rawjson::valid(payload)
        {
            observe_payload(payload, false, message_id, completed);
        }
        return None;
    }
    let payload = std::str::from_utf8(joined.trim_ascii()).ok()?;
    if !rawjson::valid(payload) {
        return None;
    }
    observe_payload(payload, true, message_id, completed);
    (rawjson::get(payload, "type").str() == "error").then(|| payload.to_owned())
}

/// `reverseRemapOAuthToolNamesFromStreamLine` on one raw line.
pub(crate) fn restore_line(line: &[u8], reverse: &Reverse) -> Result<Vec<u8>, String> {
    if reverse.is_empty() {
        return Ok(line.to_vec());
    }
    let trimmed = line.trim_ascii();
    if trimmed.is_empty() || trimmed == b"[DONE]" || trimmed.starts_with(b"event:") {
        return Ok(line.to_vec());
    }
    let is_data = trimmed.starts_with(b"data:");
    let payload = if is_data { trimmed[5..].trim_ascii() } else { trimmed };
    let Ok(payload) = std::str::from_utf8(payload) else {
        return Ok(line.to_vec());
    };
    Ok(match alias::restore_event_payload(payload, reverse)? {
        Some(updated) if is_data => [b"data: ".as_slice(), updated.as_bytes()].concat(),
        Some(updated) => updated.into_bytes(),
        None => line.to_vec(),
    })
}

/// Message ID of a completed stream; `None` when `message_stop` was never seen.
pub(crate) type OnComplete = Box<dyn FnOnce(String) + Send>;

struct Relay {
    body: ExecStream,
    reverse: Arc<Reverse>,
    line: BytesMut,
    /// Bytes of `line` already searched for a newline, so each byte is scanned once.
    scanned: usize,
    event: BytesMut,
    ready: VecDeque<Result<Bytes, ExecError>>,
    message_id: String,
    completed: bool,
    /// Payload of an upstream `error` event, which ends the stream as a failure.
    stream_error: Option<String>,
    finished: bool,
    done: Option<OnComplete>,
    /// Go's usage reporter: every upstream line, before alias restore.
    usage: cpa_core::exec::UsageSink,
    /// Request logs: every scanner line before restore (`AppendAPIResponseChunk`) and
    /// the error that ends the stream (`RecordAPIResponseError`).
    capture: cpa_core::exec::CaptureSink,
}

impl Relay {
    /// Handles one line; returns false once the relay has finished.
    fn accept(&mut self, line: &[u8]) -> bool {
        if self.finished {
            return false;
        }
        // reporter.ObserveResponseModel and StreamUsageBuffer.ObserveClaudeStream.
        self.usage.response_line(cpa_core::format::Format::Claude, line);
        self.capture.record(cpa_core::exec::CaptureEvent::ResponseChunk(line));
        let restored = match restore_line(line, &self.reverse) {
            Ok(restored) => restored,
            Err(message) => {
                self.fail(super::plain_error(format!(
                    "restore Claude OAuth tool name from streaming response: {message}"
                )));
                return false;
            }
        };
        self.event.extend_from_slice(&restored);
        self.event.extend_from_slice(b"\n");
        if restored.trim_ascii().is_empty() {
            self.flush();
            if self.completed || self.stream_error.is_some() {
                self.finish(None);
                return false;
            }
        }
        true
    }

    fn take_partial(&mut self) {
        self.scanned = 0;
        let mut partial = std::mem::take(&mut self.line);
        if partial.is_empty() {
            return;
        }
        if partial.last() == Some(&b'\r') {
            partial.truncate(partial.len() - 1);
        }
        self.accept(&partial);
    }

    fn flush(&mut self) {
        if !self.event.is_empty() {
            let event = std::mem::take(&mut self.event).freeze();
            let error = observe_event(&event, &mut self.message_id, &mut self.completed);
            if self.stream_error.is_none() {
                self.stream_error = error;
            }
            self.ready.push_back(Ok(event));
        }
    }

    fn fail(&mut self, error: ExecError) {
        self.capture_error(&error);
        self.event.clear();
        self.ready.push_back(Err(error));
        self.finished = true;
        self.done = None;
    }

    fn capture_error(&self, error: &ExecError) {
        if self.capture.enabled() {
            let text = String::from_utf8_lossy(&error.body);
            self.capture.record(cpa_core::exec::CaptureEvent::ResponseError(&text));
        }
    }

    /// Ends the relay: a completed stream settles its message ID; any other fails once
    /// with the read error, the upstream `error` event or the missing `message_stop`.
    fn finish(&mut self, error: Option<ExecError>) {
        if self.completed {
            self.finished = true;
            if let Some(done) = self.done.take() {
                done(std::mem::take(&mut self.message_id));
            }
            return;
        }
        // statusErr{502}: classified by status like any upstream 502.
        let upstream = |message: String| ExecError::local(502, crate::upstream::scope_for(502), message);
        let error = match (error, self.stream_error.take()) {
            (Some(mut error), _) => {
                if error.scope == FailureScope::Transport {
                    error.body = Bytes::from_static(b"unexpected EOF");
                }
                error
            }
            (None, Some(payload)) => upstream(payload),
            (None, None) => upstream("upstream stream closed before message_stop".into()),
        };
        self.fail(error);
    }

    fn chunk(&mut self, chunk: &[u8]) {
        self.line.extend_from_slice(chunk);
        while let Some(found) = self.line[self.scanned..].iter().position(|b| *b == b'\n') {
            let pos = self.scanned + found;
            self.scanned = 0;
            // bufio.Scanner holds at most MAX_LINE bytes: the line and its newline must fit.
            if pos + 1 > MAX_LINE {
                self.fail(super::plain_error("bufio.Scanner: token too long"));
                return;
            }
            let mut line = self.line.split_to(pos + 1);
            line.truncate(pos);
            if line.last() == Some(&b'\r') {
                line.truncate(line.len() - 1);
            }
            if !self.accept(&line) {
                return;
            }
        }
        self.scanned = self.line.len();
        if self.line.len() > MAX_LINE {
            self.fail(super::plain_error("bufio.Scanner: token too long"));
        }
    }

    fn end(&mut self, error: Option<ExecError>) {
        // bufio.Scanner hands an unterminated final line to the split function on EOF
        // and on read errors alike (atEOF is true once any error is set).
        self.take_partial();
        if self.finished {
            return;
        }
        self.flush();
        self.finish(error);
    }
}

/// Relays decoded upstream bytes as whole native SSE events. `done` runs once with
/// the message ID when the upstream completed with `message_stop`.
/// Every upstream line is reported to `usage` and `capture` before alias restore.
/// Translated clients use it too: since 4f2e5270 Go's translated loop also ends on
/// the terminal event's blank line.
pub(crate) fn relay(
    body: ExecStream,
    reverse: Arc<Reverse>,
    done: OnComplete,
    usage: cpa_core::exec::UsageSink,
    capture: cpa_core::exec::CaptureSink,
) -> ExecStream {
    let relay = Relay {
        usage,
        capture,
        body,
        reverse,
        line: BytesMut::new(),
        scanned: 0,
        event: BytesMut::new(),
        ready: VecDeque::new(),
        message_id: String::new(),
        completed: false,
        stream_error: None,
        finished: false,
        done: Some(done),
    };
    futures_util::stream::unfold(relay, |mut st| async move {
        loop {
            if let Some(item) = st.ready.pop_front() {
                return Some((item, st));
            }
            if st.finished {
                return None;
            }
            match st.body.next().await {
                Some(Ok(chunk)) => st.chunk(&chunk),
                Some(Err(error)) => st.end(Some(error)),
                None => st.end(None),
            }
        }
    })
    .boxed()
}

/// `validateClaudeStreamingResponse` for buffered SSE behind a non-stream client.
pub(crate) fn validate_buffered(data: &[u8]) -> Result<(), ExecError> {
    // statusErr{502}: classified by status like any upstream 502.
    let bad = |m: &str| ExecError::local(502, crate::upstream::scope_for(502), m.to_owned());
    let (mut has_data, mut start, mut delta) = (false, false, false);
    for line in data.split(|b| *b == b'\n') {
        let line = line.trim_ascii();
        let Some(payload) = line.strip_prefix(b"data:") else {
            continue;
        };
        let payload = payload.trim_ascii();
        if payload.is_empty() || payload == b"[DONE]" {
            continue;
        }
        has_data = true;
        let payload = std::str::from_utf8(payload).unwrap_or("");
        if !rawjson::valid(payload) {
            return Err(bad("claude executor: upstream returned malformed stream data"));
        }
        match rawjson::get(payload, "type").str() {
            "error" => {
                let mut message = rawjson::string(payload, "error.message").trim().to_owned();
                if message.is_empty() {
                    message = rawjson::string(payload, "error.type").trim().to_owned();
                }
                if message.is_empty() {
                    message = "unknown upstream error".into();
                }
                return Err(bad(&format!(
                    "claude executor: upstream returned error event: {message}"
                )));
            }
            "message_start" => {
                if rawjson::string(payload, "message.id").trim().is_empty()
                    || rawjson::string(payload, "message.model").trim().is_empty()
                {
                    return Err(bad(
                        "claude executor: upstream stream message_start is missing id or model",
                    ));
                }
                start = true;
            }
            "message_delta" => delta = true,
            _ => {}
        }
    }
    if !has_data {
        return Err(bad("claude executor: upstream returned empty stream response"));
    }
    if !start {
        return Err(bad(
            "claude executor: upstream stream response is missing message_start",
        ));
    }
    if !delta {
        return Err(bad(
            "claude executor: upstream stream response ended before message completion",
        ));
    }
    Ok(())
}

/// `claudeMessageIDFromSSE`: the message ID only when the buffered stream completed.
pub(crate) fn buffered_message_id(data: &[u8]) -> String {
    let (mut id, mut completed) = (String::new(), false);
    let mut start = 0;
    let mut at = 0;
    for line in data.split(|b| *b == b'\n') {
        at = (at + line.len() + 1).min(data.len());
        if line.trim_ascii().is_empty() {
            observe_event(&data[start..at], &mut id, &mut completed);
            start = at;
        }
    }
    if start < data.len() {
        observe_event(&data[start..], &mut id, &mut completed);
    }
    if completed { id } else { String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(items: Vec<Result<&'static [u8], ExecError>>) -> ExecStream {
        futures_util::stream::iter(items.into_iter().map(|r| r.map(Bytes::from_static))).boxed()
    }

    /// Request logs: every scanner line before restore, then Go's
    /// RecordAPIResponseError for the scanner error (`unexpected EOF`) or the restore
    /// failure that ends the stream.
    #[tokio::test]
    async fn request_logs_record_lines_then_the_ending_error() {
        let run = |body: ExecStream, reverse: Arc<Reverse>| async move {
            let captured = std::sync::Arc::new(crate::claude::tests::Captured::default());
            let _: Vec<_> = relay(
                body,
                reverse,
                Box::new(|_| {}),
                Default::default(),
                cpa_core::exec::CaptureSink::new(captured.clone()),
            )
            .collect()
            .await;
            std::mem::take(&mut *captured.0.lock().unwrap())
        };
        let broken = chunks(vec![
            Ok(b"event: ping\r\ndata: {}\n\npartial"),
            Err(ExecError::local(502, FailureScope::Transport, "connection reset")),
        ]);
        assert_eq!(
            run(broken, Arc::default()).await,
            [
                "chunk event: ping",
                "chunk data: {}",
                "chunk ",
                "chunk partial",
                "error unexpected EOF"
            ]
        );
        // Two declared aliases share the suffix: the restore fails on the alias line.
        let mut reverse = Reverse::new();
        reverse.insert("mcp__srv1__query".into(), "mcp__srv1__query".into());
        reverse.insert("mcp__srv2__query".into(), "mcp__srv2__query".into());
        reverse.insert("mcp__virt__word_other".into(), "other".into());
        let ambiguous = chunks(vec![Ok(
            b"data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"mcp__virt__query\",\"input\":{}}}\n\n",
        )]);
        let events = run(ambiguous, Arc::new(reverse)).await;
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(events[0].starts_with("chunk data: "), "{events:?}");
        assert!(
            events[1].starts_with("error restore Claude OAuth tool name from streaming response: "),
            "{events:?}"
        );
    }

    /// Go 4f2e5270 inspects whole events: the relay ends on the terminal event's
    /// blank line, so it waits while the upstream holds the connection open.
    #[tokio::test]
    async fn the_relay_ends_on_the_terminal_events_blank_line() {
        let input = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n";
        let open = futures_util::stream::iter([Ok(Bytes::from_static(input))])
            .chain(futures_util::stream::pending())
            .boxed();
        let mut native = relay(
            open,
            Arc::default(),
            Box::new(|_| {}),
            Default::default(),
            Default::default(),
        );
        assert!(native.next().await.is_some());
        let waited = tokio::time::timeout(std::time::Duration::from_millis(50), native.next()).await;
        assert!(waited.is_err(), "output waits for the blank line");
    }

    /// Go `observeClaudeSSEEvent`: the joined payload decides, so a data line inside a
    /// multi-line JSON value is not terminal; an `error` event ends the stream with a
    /// 502 carrying its payload; a clean end without `message_stop` is a 502.
    #[tokio::test]
    async fn whole_events_decide_how_the_stream_ends() {
        let run = |input: &'static [u8]| async move {
            let done = std::sync::Arc::new(std::sync::Mutex::new(None));
            let seen = done.clone();
            let out: Vec<_> = relay(
                chunks(vec![Ok(input)]),
                Arc::default(),
                Box::new(move |id| *seen.lock().unwrap() = Some(id)),
                Default::default(),
                Default::default(),
            )
            .collect()
            .await;
            let done = done.lock().unwrap().take();
            (out, done)
        };
        let (out, done) = run(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\"}}\n\nevent: content_block_start\ndata: {\"input\":\ndata: {\"type\":\"message_stop\"}\ndata: }\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n").await;
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(Result::is_ok));
        assert_eq!(done.as_deref(), Some("m"));

        let error = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        let (out, done) = run(b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\nevent: ping\ndata: {}\n\n").await;
        assert_eq!(out.len(), 2, "nothing after the error event is read");
        assert_eq!(out[0].as_ref().unwrap().as_ref(), error);
        let err = out[1].as_ref().unwrap_err();
        assert_eq!(
            (err.status, err.body.as_ref()),
            (
                502,
                &b"{\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}"[..]
            )
        );
        assert_eq!(done, None);

        let (out, done) = run(b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\"}\n\n").await;
        let err = out[1].as_ref().unwrap_err();
        assert_eq!(
            (err.status, err.body.as_ref()),
            (502, &b"upstream stream closed before message_stop"[..])
        );
        assert_eq!(done, None);
    }

    #[tokio::test]
    async fn crlf_terminal_and_truncation_follow_go() {
        let done = std::sync::Arc::new(std::sync::Mutex::new(None));
        let seen = done.clone();
        let body = chunks(vec![
            Ok(b"event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\r\n\r\nevent: message_st"),
            Ok(b"op\r\ndata: {\"type\":\"message_stop\"}\r\n\r\nevent: ping\r\ndata: {}\r\n\r\n"),
        ]);
        let out: Vec<_> = relay(
            body,
            Arc::default(),
            Box::new(move |id| *seen.lock().unwrap() = Some(id)),
            Default::default(),
            Default::default(),
        )
        .map(Result::unwrap)
        .collect()
        .await;
        assert_eq!(
            out,
            [
                Bytes::from_static(
                    b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n"
                ),
                Bytes::from_static(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"),
            ]
        );
        assert_eq!(done.lock().unwrap().as_deref(), Some("msg_1"));

        let body = chunks(vec![
            Ok(b"event: content_block_delta\ndata: {}\n\nevent: x\ndata: {"),
            Err(ExecError::local(
                502,
                FailureScope::Transport,
                "upstream request failed",
            )),
        ]);
        let out: Vec<_> = relay(
            body,
            Arc::default(),
            Box::new(|_| panic!("not completed")),
            Default::default(),
            Default::default(),
        )
        .collect()
        .await;
        assert_eq!(out.len(), 3);
        assert_eq!(out[1].as_ref().unwrap().as_ref(), b"event: x\ndata: {\n");
        assert_eq!(out[2].as_ref().unwrap_err().body.as_ref(), b"unexpected EOF");
    }

    #[tokio::test]
    async fn every_upstream_line_is_reported_before_alias_restore() {
        let usage = std::sync::Arc::new(crate::claude::tests::Usage::default());
        let mut reverse = Reverse::new();
        reverse.insert("mcp__poem_real__leisure_fixture_lookup".into(), "fixture_lookup".into());
        let body = chunks(vec![
            Ok(b"event: content_block_start\r\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"mcp__poem_real__leisure_fixture_lookup\",\"input\":{}}}\r\n\r\n"),
            Ok(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\nevent: ping\n"),
        ]);
        let out: Vec<_> = relay(
            body,
            Arc::new(reverse),
            Box::new(|_| {}),
            cpa_core::exec::UsageSink::new(usage.clone()),
            Default::default(),
        )
        .map(Result::unwrap)
        .collect()
        .await;
        assert!(String::from_utf8_lossy(&out[0]).contains("\"name\":\"fixture_lookup\""));
        let lines: Vec<String> = usage.0.lock().unwrap().iter().map(|(_, _, l)| l.clone()).collect();
        // Scanner lines (CR dropped), the alias as upstream sent it, up to the terminal
        // event's blank line where the relay stops reading.
        assert_eq!(
            lines,
            [
                "event: content_block_start",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"mcp__poem_real__leisure_fixture_lookup\",\"input\":{}}}",
                "",
                "event: message_stop",
                "data: {\"type\":\"message_stop\"}",
                "",
            ]
        );
    }
}
