//! Two CLIProxyAPI v8.1 error rules for Gemini and Vertex answers, as listed additions
//! over the v8.0.35 target (DIFFERENCES-FROM-GO.md):
//! - ed1c23f9: a 429's retry hint from Google RPC details, `Retry-After` or the message
//!   (`helps.ParseGoogleRetryAfter` as of v8.1.31). The scheduler applies it as a trusted
//!   cooldown, bounded by `routing.cooldown.max-trusted-cooldown`.
//! - cf07c78a: a complete non-streaming answer that ended abnormally with no visible
//!   output fails with a transport-class 502, which moves the request to the next
//!   credential without cooling this one (`helps.CheckGeminiZeroOutputNonStream`).

use std::borrow::Cow;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use cpa_common::gostr::trim_space;
use cpa_common::json::{self as gj, Kind, Res};
use cpa_core::exec::{ExecError, FailureScope};
use cpa_core::format::Format;
use cpa_core::gostr::GoStr;
use http::HeaderMap;

/// The details, message and LocalizedMessage roots Go reads, in its order.
const ROOTS: [&str; 4] = ["error", "response.error", "0.error", "0.response.error"];

/// `ParseGoogleRetryAfter`: for a 429 only, the first positive delay from RetryInfo
/// `retryDelay` (then ErrorInfo `quotaResetDelay`), then `retry-after-ms` and
/// `Retry-After`, then a duration in the error message or a LocalizedMessage. Details and
/// message come from the RPC error object an array body holds ([`rpc_error_object`]).
pub(crate) fn retry_after(status: u16, headers: &HeaderMap, body: &[u8], now: SystemTime) -> Option<Duration> {
    if status != 429 {
        return None;
    }
    let body = rpc_error_object(body);
    structured_delay(&body)
        .or_else(|| header_delay(headers, now))
        .or_else(|| message_delay(&body))
}

/// `UnwrapGoogleRPCErrorObjectBytes`: for a JSON array body, the first object element
/// holding a non-empty RPC error, else (in a valid array) the first element when it is
/// an object, else the body. The array is walked once, element by element.
fn rpc_error_object(body: &[u8]) -> Cow<'_, [u8]> {
    let trimmed = trim_space(body);
    if trimmed.first() != Some(&b'[') {
        return Cow::Borrowed(body);
    }
    let root = gj::parse(trimmed);
    if !root.is_array() {
        return Cow::Borrowed(body);
    }
    let valid_array = gj::valid(trimmed);
    let (mut first, mut matched, mut index) = (None, None, 0);
    root.each(|_, item| {
        let is_first = index == 0;
        index += 1;
        if !is_object(&item) || item.raw.is_empty() || (!valid_array && !gj::valid(&item.raw)) {
            return true;
        }
        if is_first {
            first = Some(item.raw.clone());
        }
        if has_rpc_error(&item) {
            matched = Some(item.raw.clone());
            return false;
        }
        true
    });
    matched
        .or_else(|| first.filter(|_| valid_array))
        .unwrap_or(Cow::Borrowed(body))
}

/// `hasGoogleRPCErrorField`.
fn has_rpc_error(obj: &Res<'_>) -> bool {
    let error = obj.get("error");
    if error.exists() && error.kind != Kind::Null {
        if is_object(&error) {
            return non_empty_rpc_error(&error);
        }
        if error.kind == Kind::String && !trim_space(&error.bytes()).is_empty() {
            return true;
        }
    }
    let response = obj.get("response");
    let error = response.get("error");
    is_object(&response) && is_object(&error) && non_empty_rpc_error(&error)
}

/// `HasNonEmptyGoogleRPCErrorFields`: a field that is not null, not a zero `code`, and
/// not a blank string or an empty array.
fn non_empty_rpc_error(error: &Res<'_>) -> bool {
    let mut found = false;
    error.each(|key, value| {
        if !value.exists() || value.kind == Kind::Null {
            return true;
        }
        if *key.bytes() == *b"code" && exact_zero(&value) {
            return true;
        }
        found = match value.kind {
            Kind::String => !trim_space(&value.bytes()).is_empty(),
            Kind::Number => !trim_space(&value.raw).is_empty(),
            Kind::True | Kind::False => true,
            Kind::Json if value.is_array() => !value.array().is_empty(),
            Kind::Json => true,
            Kind::Null => false,
        };
        !found
    });
    found
}

/// `ParseExactJSONInt64` equal to 0: a number, or a string holding one, in strict JSON
/// number grammar whose digits before the exponent are all zero.
fn exact_zero(value: &Res<'_>) -> bool {
    let text = match value.kind {
        Kind::Number => trim_space(&value.raw).to_vec(),
        Kind::String => value.bytes().into_owned(),
        _ => return false,
    };
    static NUMBER: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(r"^-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?$").unwrap());
    if !NUMBER.is_match(&text) {
        return false;
    }
    let mantissa = text.split(|b| matches!(b, b'e' | b'E')).next().unwrap_or_default();
    mantissa.iter().all(|b| matches!(b, b'-' | b'0' | b'.'))
}

/// `time.ParseDuration(strings.ToLower(strings.TrimSpace(raw)))`, positive only.
fn positive(raw: &[u8]) -> Option<Duration> {
    let raw = String::from_utf8_lossy(trim_space(raw)).go_lower();
    cpa_core::config::parse_duration(&raw)
        .filter(|d| *d > 0)
        .map(|d| Duration::from_nanos(d as u64))
}

fn details(body: &[u8]) -> Option<Vec<Res<'_>>> {
    ROOTS
        .iter()
        .map(|root| gj::get(body, &format!("{root}.details")))
        .find(|d| d.exists() && d.is_array())
        .map(|d| d.array())
}

/// `parseGoogleStructuredRetryDelay(body, false)`.
fn structured_delay(body: &[u8]) -> Option<Duration> {
    let items = details(body)?;
    let first = |kind: &str, paths: [&str; 2]| {
        items
            .iter()
            .filter(|d| d.get("@type").str() == kind)
            .find_map(|d| paths.iter().find_map(|p| positive(&d.get(*p).bytes())))
    };
    first(
        "type.googleapis.com/google.rpc.RetryInfo",
        ["retryDelay", "retry_delay"],
    )
    .or_else(|| {
        first(
            "type.googleapis.com/google.rpc.ErrorInfo",
            ["metadata.quotaResetDelay", "metadata.quota_reset_delay"],
        )
    })
}

/// `parseRetryAfterHeaderDuration(headers, now, false)`: positive `retry-after-ms`, else
/// positive `Retry-After` seconds or a future HTTP date. Each header's first non-blank
/// value counts (`getHeaderValueCaseInsensitive`); overflow saturates as in Go.
fn header_delay(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let value = |name: &str| {
        headers
            .get_all(name)
            .iter()
            .map(|v| String::from_utf8_lossy(trim_space(v.as_bytes())).into_owned())
            .find(|v| !v.is_empty())
    };
    let nanos = |n: i64, unit: i64| Duration::from_nanos(n.checked_mul(unit).unwrap_or(i64::MAX) as u64);
    if let Some(millis) = value("retry-after-ms")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|m| *m > 0)
    {
        return Some(nanos(millis, 1_000_000));
    }
    let raw = value("retry-after")?;
    if let Ok(seconds) = raw.parse::<i64>() {
        return (seconds > 0).then(|| nanos(seconds, 1_000_000_000));
    }
    let deadline = http_time(&raw)?;
    let now = chrono::DateTime::<chrono::Utc>::from(now);
    // `deadline.Sub(now)`: saturates at the largest Duration.
    let nanos = (deadline - now)
        .num_nanoseconds()
        .unwrap_or(if deadline > now { i64::MAX } else { 0 });
    (nanos > 0).then(|| Duration::from_nanos(nanos as u64))
}

/// `http.ParseTime`: RFC 1123 with `GMT`, RFC 850, then ANSI C, parsed as Go's
/// `time.Parse` does. The weekday must be a weekday name but need not match the date.
fn http_time(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    const SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const LONG: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let imf = |s: &mut Cursor<'_>| {
        s.name(&SHORT)?;
        s.lit(", ")?;
        let day = s.num(2, 2)?;
        s.lit(" ")?;
        let month = s.month()?;
        s.lit(" ")?;
        let year = s.num(4, 4)?;
        s.lit(" ")?;
        let (h, m, sec, nanos) = s.clock()?;
        s.lit(" GMT")?;
        Some((year, month, day, h, m, sec, nanos))
    };
    let rfc850 = |s: &mut Cursor<'_>| {
        s.name(&LONG)?;
        s.lit(", ")?;
        let day = s.num(2, 2)?;
        s.lit("-")?;
        let month = s.month()?;
        s.lit("-")?;
        let year = s.num(2, 2)?;
        let year = year + if year >= 69 { 1900 } else { 2000 };
        s.lit(" ")?;
        let (h, m, sec, nanos) = s.clock()?;
        s.lit(" ")?;
        s.zone()?;
        Some((year, month, day, h, m, sec, nanos))
    };
    let ansic = |s: &mut Cursor<'_>| {
        s.name(&SHORT)?;
        s.lit(" ")?;
        let month = s.month()?;
        s.lit(" ")?;
        s.0 = s.0.strip_prefix(' ').unwrap_or(s.0);
        let day = s.num(1, 2)?;
        s.lit(" ")?;
        let (h, m, sec, nanos) = s.clock()?;
        s.lit(" ")?;
        let year = s.num(4, 4)?;
        Some((year, month, day, h, m, sec, nanos))
    };
    type Layout = fn(&mut Cursor<'_>) -> Option<(u32, u32, u32, u32, u32, u32, u32)>;
    [imf as Layout, rfc850, ansic].into_iter().find_map(|layout| {
        let mut s = Cursor(raw);
        let (year, month, day, h, m, sec, nanos) = layout(&mut s).filter(|_| s.0.is_empty())?;
        let date = chrono::NaiveDate::from_ymd_opt(year as i32, month, day)?;
        Some(date.and_hms_nano_opt(h, m, sec, nanos)?.and_utc())
    })
}

/// What is left of a value being parsed against a Go time layout.
struct Cursor<'a>(&'a str);

impl Cursor<'_> {
    fn lit(&mut self, text: &str) -> Option<()> {
        self.0 = self.0.strip_prefix(text)?;
        Some(())
    }

    /// Go's `lookup`: the first name matching the value's prefix, ASCII case-folded.
    fn name(&mut self, names: &[&str]) -> Option<usize> {
        let index = names
            .iter()
            .position(|n| self.0.get(..n.len()).is_some_and(|head| head.eq_ignore_ascii_case(n)))?;
        self.0 = &self.0[names[index].len()..];
        Some(index)
    }

    fn month(&mut self) -> Option<u32> {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        self.name(&MONTHS).map(|i| i as u32 + 1)
    }

    /// `min` to `max` ASCII digits.
    fn num(&mut self, min: usize, max: usize) -> Option<u32> {
        let len = self.0.bytes().take(max).take_while(u8::is_ascii_digit).count();
        if len < min {
            return None;
        }
        let (digits, rest) = self.0.split_at(len);
        self.0 = rest;
        digits.parse().ok()
    }

    /// `15:04:05` (hour of one or two digits), then the fraction Go accepts after the
    /// seconds.
    fn clock(&mut self) -> Option<(u32, u32, u32, u32)> {
        let h = self.num(1, 2).filter(|h| *h < 24)?;
        self.lit(":")?;
        let m = self.num(2, 2).filter(|m| *m < 60)?;
        self.lit(":")?;
        let sec = self.num(2, 2).filter(|s| *s < 60)?;
        let mut nanos = 0;
        if let Some(rest) = self.0.strip_prefix(['.', ','])
            && rest.starts_with(|c: char| c.is_ascii_digit())
        {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let padded = format!("{:0<9}", &rest[..digits.min(9)]);
            nanos = padded.parse().ok()?;
            self.0 = &rest[digits..];
        }
        Some((h, m, sec, nanos))
    }

    /// Go's `MST`: three to five upper-case letters, read at offset 0.
    // ponytail: Go also reads `GMT+h` offsets and a name the local zone knows at that
    // zone's offset; servers run in UTC and HTTP dates say GMT. Upgrade: port
    // `parseTimeZone` and `parseGMT`.
    fn zone(&mut self) -> Option<()> {
        let len = self.0.bytes().take_while(u8::is_ascii_uppercase).count();
        if !(3..=5).contains(&len) {
            return None;
        }
        self.0 = &self.0[len..];
        Some(())
    }
}

/// `parseGoogleMessageRetryDelay(body, false)`: the first positive duration after
/// "after", "retry in" or "reset(s) in" in a string `message`, then in a
/// LocalizedMessage detail. `\b`, `\s` and `\d` are Go's ASCII classes.
fn message_delay(body: &[u8]) -> Option<Duration> {
    static DURATION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)(?-u:\b)(?:after|retry[\t\n\f\r ]+in|resets?[\t\n\f\r ]+in)[\t\n\f\r ]+([0-9]+(?:\.[0-9]+)?(?:h|ms|m|s)(?:[0-9]+(?:\.[0-9]+)?(?:ms|m|s))*)(?-u:\b)",
        )
        .unwrap()
    });
    let first = |message: &Res<'_>| {
        if message.kind != Kind::String {
            return None;
        }
        let text = String::from_utf8_lossy(trim_space(&message.bytes())).into_owned();
        DURATION.captures_iter(&text).find_map(|c| positive(c[1].as_bytes()))
    };
    if let Some(delay) = ROOTS
        .iter()
        .find_map(|root| first(&gj::get(body, &format!("{root}.message"))))
    {
        return Some(delay);
    }
    ROOTS.iter().find_map(|root| {
        let details = gj::get(body, &format!("{root}.details"));
        if !details.is_array() {
            return None;
        }
        details
            .array()
            .iter()
            .filter(|d| *trim_space(&d.get("@type").bytes()) == *b"type.googleapis.com/google.rpc.LocalizedMessage")
            .find_map(|d| first(&d.get("message")))
    })
}

const ZERO_OUTPUT: &str = "upstream returned zero output with finishReason ";
const ZERO_OUTPUT_CLAUDE: &str =
    r#"{"type":"error","error":{"type":"api_error","message":"Gemini response finished with "#;

/// The error [`zero_output`] builds, which keeps its 502 for status rules and the client
/// (Go's `statusErr{code: 502, transientTransport: true}`) while it fails over without
/// cooldown like a transport fault. Ordinary transport faults have no status.
pub fn is_zero_output(e: &ExecError) -> bool {
    e.status == 502
        && e.scope == FailureScope::Transport
        && e.headers.is_empty()
        && (e.body.starts_with(ZERO_OUTPUT.as_bytes()) || e.body.starts_with(ZERO_OUTPUT_CLAUDE.as_bytes()))
}

/// `CheckGeminiZeroOutputNonStream(format, body, false)`: an abnormal finish
/// (`MALFORMED_FUNCTION_CALL`, `UNEXPECTED_TOOL_CALL`, `MALFORMED_RESPONSE`) without
/// visible output fails with Go's `newGeminiZeroOutputStatusErr`: 502 marked transient
/// transport, so the scheduler fails over without cooling the credential.
pub(crate) fn zero_output(response: Format, body: &[u8]) -> Option<ExecError> {
    let (reason, visible) = inspect(body)?;
    let reason = String::from_utf8_lossy(trim_space(reason.as_bytes())).go_upper();
    if visible
        || !matches!(
            reason.as_str(),
            "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "MALFORMED_RESPONSE"
        )
    {
        return None;
    }
    // `GeminiZeroOutputErrorMessage`.
    let message = if response == Format::Claude {
        let mut doc = br#"{"type":"error","error":{"type":"api_error","message":""}}"#.to_vec();
        gj::set_str(
            &mut doc,
            "error.message",
            format!("Gemini response finished with {reason}"),
        );
        String::from_utf8(doc).expect("JSON text")
    } else {
        format!("{ZERO_OUTPUT}{reason}")
    };
    // Transport scope gives Go's failover without cooldown; `is_zero_output` keeps the 502.
    Some(ExecError::local(502, FailureScope::Transport, message))
}

/// `InspectGeminiZeroOutputPayload(body, false)`: the first candidate finish reason and
/// whether any candidate carries visible (non-thought) output. `None` for a body that is
/// not one valid JSON object.
fn inspect(body: &[u8]) -> Option<(String, bool)> {
    // `JSONPayload`, then the raw object fallback: an SSE `data:` line or a bare object.
    let trimmed = trim_space(body);
    let json = match trimmed.strip_prefix(b"data:") {
        Some(rest) => trim_space(rest),
        None => trimmed,
    };
    if json.first() != Some(&b'{') || !gj::valid(json) {
        return None;
    }
    let candidates = gj::get(json, "candidates");
    if !candidates.is_array() {
        return Some((String::new(), false));
    }
    let (mut reason, mut visible) = (String::new(), false);
    for candidate in candidates.array() {
        if candidate.kind != Kind::Json || candidate.is_array() {
            continue;
        }
        if reason.is_empty() {
            for key in ["finishReason", "finish_reason"] {
                let value = candidate.get(key).bytes();
                let value = trim_space(&value);
                if !value.is_empty() {
                    reason = String::from_utf8_lossy(value).into_owned();
                    break;
                }
            }
        }
        visible |= grounded(&candidate);
        let parts = candidate.get("content.parts");
        if !parts.is_array() {
            continue;
        }
        for part in parts.array() {
            let text = part.get("text").bytes();
            if !part.get("thought").bool() && (media_or_tool(&part) || !trim_space(&text).is_empty()) {
                visible = true;
            }
        }
    }
    Some((reason, visible))
}

fn is_object(v: &Res<'_>) -> bool {
    v.kind == Kind::Json && !v.is_array()
}

fn filled(v: &Res<'_>, key: &str) -> bool {
    !trim_space(&v.get(key).bytes()).is_empty()
}

/// `hasGeminiGroundingChunks`.
fn grounded(candidate: &Res<'_>) -> bool {
    ["groundingMetadata", "grounding_metadata"].iter().any(|meta| {
        let meta = candidate.get(*meta);
        is_object(&meta)
            && ["groundingChunks", "grounding_chunks"].iter().any(|key| {
                let chunks = meta.get(*key);
                chunks.is_array() && !chunks.array().is_empty()
            })
    })
}

/// The part kinds Go counts as output besides text (`isValidGemini*Part`), each under
/// its camelCase or snake_case name.
fn media_or_tool(part: &Res<'_>) -> bool {
    let any = |names: [&str; 2], valid: fn(&Res<'_>) -> bool| names.iter().any(|n| valid(&part.get(*n)));
    any(["functionCall", "function_call"], |fc| {
        is_object(fc)
            && (filled(fc, "name")
                || filled(fc, "id")
                || ["partialArgs", "partial_args"].iter().any(|k| {
                    let partial = fc.get(*k);
                    partial.is_array() && !partial.array().is_empty()
                })
                || {
                    let args = fc.get("args");
                    is_object(&args) && !args.map().is_empty()
                })
    }) || any(["inlineData", "inline_data"], |d| is_object(d) && filled(d, "data"))
        || any(["fileData", "file_data"], |d| {
            is_object(d) && (filled(d, "fileUri") || filled(d, "file_uri"))
        })
        || any(["executableCode", "executable_code"], |d| {
            is_object(d) && filled(d, "code")
        })
        || any(["codeExecutionResult", "code_execution_result"], |d| {
            is_object(d) && (filled(d, "output") || filled(d, "outcome"))
        })
        || any(["audioTranscription", "audio_transcription"], |d| {
            let text = d.get("text");
            is_object(d) && text.kind == Kind::String && !trim_space(&text.bytes()).is_empty()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(headers: &[(&str, &str)], body: &str) -> Option<Duration> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(
                http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        let now = httpdate::parse_http_date("Sun, 15 Nov 2026 08:00:00 GMT").unwrap();
        retry_after(429, &map, body.as_bytes(), now)
    }

    const S: fn(u64) -> Option<Duration> = |s| Some(Duration::from_secs(s));

    /// Go ed1c23f9 `json_retry_helpers_test.go` and v8.1.31's later roots: precedence,
    /// positive-only values and the cases that fall through to the next source.
    #[test]
    fn retry_hints_follow_go_precedence() {
        let retry_info = |delay: &str| {
            format!(
                r#"{{"error":{{"code":429,"message":"Quota exceeded. Please retry in 9s.","details":[{{"@type":"type.googleapis.com/google.rpc.ErrorInfo","metadata":{{"quotaResetDelay":"40s"}}}},{{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"{delay}"}}]}}}}"#
            )
        };
        // RetryInfo wins over ErrorInfo, the header and the message.
        assert_eq!(
            hint(&[("Retry-After", "5")], &retry_info("57.5S")),
            Some(Duration::from_millis(57_500))
        );
        // A zero or malformed RetryInfo falls through to ErrorInfo.
        assert_eq!(hint(&[], &retry_info("0s")), S(40));
        assert_eq!(hint(&[], &retry_info("soon")), S(40));
        // No details: retry-after-ms, then Retry-After seconds or date, then the message.
        let plain = r#"{"error":{"code":429,"message":"Resource exhausted, retry in 1m30s"}}"#;
        assert_eq!(
            hint(&[("retry-after-ms", "1500"), ("Retry-After", "5")], plain),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(hint(&[("retry-after-ms", "0"), ("Retry-After", " 5 ")], plain), S(5));
        assert_eq!(hint(&[("Retry-After", "Sun, 15 Nov 2026 08:02:00 GMT")], plain), S(120));
        assert_eq!(hint(&[("Retry-After", "0")], plain), S(90));
        assert_eq!(hint(&[("Retry-After", "Sun, 15 Nov 2026 07:59:00 GMT")], plain), S(90));
        // Message forms: "after", "resets in", a later match when the first is zero,
        // the first-element root of an array body, and a LocalizedMessage.
        assert_eq!(
            hint(&[], r#"{"error":{"message":"Try again after 0s or after 2h."}}"#),
            S(7200)
        );
        assert_eq!(hint(&[], r#"[{"error":{"message":"quota resets in 3m"}}]"#), S(180));
        assert_eq!(
            hint(
                &[],
                r#"{"error":{"message":"busy","details":[{"@type":"type.googleapis.com/google.rpc.LocalizedMessage","message":"Retry in 4s"}]}}"#
            ),
            S(4)
        );
        // Not a word boundary in Go's ASCII sense, and no hint at all.
        assert_eq!(hint(&[], r#"{"error":{"message":"retry in 5sx"}}"#), None);
        assert_eq!(hint(&[], r#"{"error":{"message":"busy"}}"#), None);
        // An array body: the first element with a non-empty RPC error supplies details
        // and message, ahead of the header (Go `UnwrapGoogleRPCErrorObjectBytes`).
        let array = r#"[{"candidates":[]},{"error":{"code":0,"message":""}},{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"120s"}]}}]"#;
        assert_eq!(hint(&[("Retry-After", "5")], array), S(120));
        let message = r#"[{"candidates":[]},{"response":{"error":{"message":"retry in 7s"}}}]"#;
        assert_eq!(hint(&[], message), S(7));
        // Dates as Go's http.ParseTime reads them: a weekday that does not match the date,
        // RFC 850 and ANSI C forms, and a deadline past Go's largest Duration.
        assert_eq!(hint(&[("Retry-After", "Fri, 15 Nov 2026 08:01:00 GMT")], "{}"), S(60));
        assert_eq!(hint(&[("Retry-After", "Sunday, 15-Nov-26 08:00:30 GMT")], "{}"), S(30));
        assert_eq!(hint(&[("Retry-After", "Sun Nov 15 08:00:10 2026")], "{}"), S(10));
        assert_eq!(
            hint(&[("Retry-After", "Sun, 15 Nov 2500 08:00:00 GMT")], "{}"),
            Some(Duration::from_nanos(i64::MAX as u64))
        );
        assert_eq!(hint(&[("Retry-After", "Sun, 31 Nov 2026 08:00:00 GMT")], "{}"), None);
        assert_eq!(hint(&[("Retry-After", "Sun, 15 Nov 2026 08:00:00 UTC")], "{}"), None);
        // Only a 429 carries a hint.
        let now = SystemTime::now();
        assert_eq!(
            retry_after(503, &HeaderMap::new(), retry_info("30s").as_bytes(), now),
            None
        );
    }

    /// Go cf07c78a `gemini_zero_output_test.go`: abnormal finishes without visible output
    /// fail; thought-only parts are not output; any real part or grounding is.
    #[test]
    fn zero_output_matches_go() {
        let body = |parts: &str, reason: &str| {
            format!(
                r#"{{"candidates":[{{"content":{{"role":"model","parts":[{parts}]}},"finishReason":"{reason}"}}],"usageMetadata":{{"candidatesTokenCount":0}}}}"#
            )
        };
        for reason in [
            "MALFORMED_FUNCTION_CALL",
            " unexpected_tool_call ",
            "MALFORMED_RESPONSE",
        ] {
            let error = zero_output(Format::OpenAI, body("", reason).as_bytes()).expect(reason);
            assert_eq!(error.status, 502);
            assert_eq!(error.scope, FailureScope::Transport);
            assert_eq!(
                String::from_utf8_lossy(&error.body),
                format!(
                    "upstream returned zero output with finishReason {}",
                    reason.trim().to_ascii_uppercase()
                )
            );
        }
        let claude = zero_output(
            Format::Claude,
            body(r#"{"text":"plan","thought":true}"#, "MALFORMED_FUNCTION_CALL").as_bytes(),
        )
        .unwrap();
        assert_eq!(
            &claude.body[..],
            br#"{"type":"error","error":{"type":"api_error","message":"Gemini response finished with MALFORMED_FUNCTION_CALL"}}"#
        );
        for parts in [
            r#"{"text":" hi "}"#,
            r#"{"functionCall":{"name":"lookup"}}"#,
            r#"{"function_call":{"args":{"q":1}}}"#,
            r#"{"inlineData":{"data":"AA=="}}"#,
            r#"{"file_data":{"file_uri":"gs://b/o"}}"#,
            r#"{"executableCode":{"code":"print(1)"}}"#,
            r#"{"codeExecutionResult":{"outcome":"OUTCOME_OK"}}"#,
            r#"{"audioTranscription":{"text":"hello"}}"#,
        ] {
            assert!(
                zero_output(Format::OpenAI, body(parts, "MALFORMED_FUNCTION_CALL").as_bytes()).is_none(),
                "{parts}"
            );
        }
        for parts in [
            r#"{"text":"  "}"#,
            r#"{"functionCall":{"args":{}}}"#,
            r#"{"audioTranscription":{"text":1}}"#,
        ] {
            assert!(
                zero_output(Format::OpenAI, body(parts, "MALFORMED_FUNCTION_CALL").as_bytes()).is_some(),
                "{parts}"
            );
        }
        let grounded = r#"{"candidates":[{"content":{"parts":[]},"finishReason":"MALFORMED_FUNCTION_CALL","groundingMetadata":{"groundingChunks":[{"web":{}}]}}]}"#;
        assert!(zero_output(Format::OpenAI, grounded.as_bytes()).is_none());
        // Normal finishes, missing candidates and invalid JSON are left alone.
        assert!(zero_output(Format::OpenAI, body("", "STOP").as_bytes()).is_none());
        assert!(zero_output(Format::OpenAI, br#"{"usageMetadata":{}}"#).is_none());
        assert!(
            zero_output(
                Format::OpenAI,
                br#"{"candidates":[{"finishReason":"MALFORMED_RESPONSE"}"#
            )
            .is_none()
        );
    }
}
