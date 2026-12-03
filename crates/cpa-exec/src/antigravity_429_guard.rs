use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use cpa_common::json as gj;
use cpa_core::exec::{ExecError, FailureScope};
use sha2::{Digest, Sha256};

const BASE_BLOCK: Duration = Duration::from_secs(2 * 60);
const MAX_BLOCK: Duration = Duration::from_secs(30 * 60);
const STRIKE_WINDOW: Duration = Duration::from_secs(60 * 60);
const MAX_ENTRIES: usize = 500;

#[derive(Clone, Copy)]
struct RefusalEntry {
    blocked_until: Option<Instant>,
    strikes: u32,
    last_updated: Instant,
}

/// Per-executor cache of repeated `429 RESOURCE_EXHAUSTED` refusals, keyed by
/// `(auth_id, model, request_fingerprint)`.
pub(crate) struct Guard429 {
    entries: Mutex<HashMap<String, RefusalEntry>>,
}

impl Guard429 {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }

    pub(crate) fn check(&self, key: &str, now: Instant) -> Option<(Duration, u32)> {
        if key.is_empty() {
            return None;
        }
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = entries.get(key)?;
        let until = entry.blocked_until?;
        if until > now {
            Some((until.duration_since(now), entry.strikes))
        } else {
            None
        }
    }

    pub(crate) fn remember(&self, key: &str, retry_after: Option<Duration>, now: Instant) -> (Duration, u32) {
        if key.is_empty() {
            return (Duration::ZERO, 0);
        }
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let strikes = match entries.get(key) {
            Some(prev) if prev.last_updated + STRIKE_WINDOW >= now => prev.strikes.saturating_add(1),
            _ => 1,
        };

        let (block_duration, blocked_until) = if strikes >= 2 {
            let d = match retry_after.filter(|d| !d.is_zero()) {
                Some(hint) => hint.min(MAX_BLOCK),
                None => {
                    let shift = (strikes - 2).min(4);
                    BASE_BLOCK.saturating_mul(1u32 << shift).min(MAX_BLOCK)
                }
            };
            (d, Some(now + d))
        } else {
            (Duration::ZERO, None)
        };

        entries.insert(
            key.to_owned(),
            RefusalEntry {
                blocked_until,
                strikes,
                last_updated: now,
            },
        );
        prune_locked(&mut entries, now);
        (block_duration, strikes)
    }
}

fn prune_locked(entries: &mut HashMap<String, RefusalEntry>, now: Instant) {
    entries.retain(|_, entry| {
        let ref_time = entry
            .blocked_until
            .map_or(entry.last_updated, |u| u.max(entry.last_updated));
        ref_time + STRIKE_WINDOW >= now
    });
    while entries.len() > MAX_ENTRIES {
        let oldest = entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_updated)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                entries.remove(&k);
            }
            None => break,
        }
    }
}

fn key_bytes(raw: &[u8], escaped: bool) -> Cow<'_, [u8]> {
    if escaped {
        Cow::Owned(gj::unescape(raw))
    } else {
        Cow::Borrowed(raw)
    }
}

/// Fingerprints the semantic request fields in a single linear walk over `payload`
/// and its nested `request` object, ignoring volatile envelope IDs (`project`,
/// `requestId`, `request.sessionId`).
pub(crate) fn fingerprint_request(auth_id: &str, model: &str, payload: &[u8]) -> String {
    let mut enabled_credit_types: Option<&[u8]> = None;
    let mut request_obj: Option<&[u8]> = None;

    gj::object_members(payload, |key, escaped, val| {
        match key_bytes(key, escaped).as_ref() {
            b"enabledCreditTypes" => enabled_credit_types = Some(val),
            b"request" => request_obj = Some(val),
            _ => {}
        }
        enabled_credit_types.is_none() || request_obj.is_none()
    });

    let mut system_instruction: Option<&[u8]> = None;
    let mut contents: Option<&[u8]> = None;
    let mut tools: Option<&[u8]> = None;
    let mut tool_config: Option<&[u8]> = None;
    let mut generation_config: Option<&[u8]> = None;

    if let Some(req_raw) = request_obj {
        gj::object_members(req_raw, |key, escaped, val| {
            match key_bytes(key, escaped).as_ref() {
                b"systemInstruction" => system_instruction = Some(val),
                b"contents" => contents = Some(val),
                b"tools" => tools = Some(val),
                b"toolConfig" => tool_config = Some(val),
                b"generationConfig" => generation_config = Some(val),
                _ => {}
            }
            system_instruction.is_none()
                || contents.is_none()
                || tools.is_none()
                || tool_config.is_none()
                || generation_config.is_none()
        });
    }

    let mut hasher = Sha256::new();
    let mut write_part = |label: &str, val: &[u8]| {
        hasher.update(label.as_bytes());
        hasher.update(b":");
        hasher.update(val);
        hasher.update([0]);
    };
    write_part("auth", auth_id.trim().as_bytes());
    write_part("model", model.trim().as_bytes());
    write_part("enabledCreditTypes", enabled_credit_types.unwrap_or(b""));
    write_part("request.systemInstruction", system_instruction.unwrap_or(b""));
    write_part("request.contents", contents.unwrap_or(b""));
    write_part("request.tools", tools.unwrap_or(b""));
    write_part("request.toolConfig", tool_config.unwrap_or(b""));
    write_part("request.generationConfig", generation_config.unwrap_or(b""));

    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Returns `true` when an upstream 429 body explicitly carries `error.status == "RESOURCE_EXHAUSTED"`.
pub(crate) fn is_resource_exhausted_429(body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    let status = gj::get(body, "error.status").bytes();
    status.trim_ascii().eq_ignore_ascii_case(b"RESOURCE_EXHAUSTED")
}

/// Builds a model-scoped 429 so the scheduler can fail over to another credential
/// for this model rather than aborting the entire request.
pub(crate) fn refusal_replay_error(remaining: Duration, strikes: u32) -> ExecError {
    let seconds = remaining.as_secs().max(1);
    let mut err = ExecError::local(
        429,
        FailureScope::Model,
        format!(
            "Antigravity refused this exact request with 429 RESOURCE_EXHAUSTED; suppressed locally for {seconds}s (repeat {strikes}) to avoid hammering upstream"
        ),
    );
    err.retry_after = Some(Duration::from_secs(seconds));
    err
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_ignores_volatile_envelope_fields() {
        let a = br#"{
            "project": "proj-a",
            "requestId": "agent/1/100/t1/2",
            "request": {
                "sessionId": "-111",
                "systemInstruction": {"parts": [{"text": "sys"}]},
                "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
                "generationConfig": {"temperature": 0.2}
            }
        }"#;
        let b = br#"{
            "project": "proj-b",
            "requestId": "agent/2/999/t2/5",
            "request": {
                "sessionId": "-999",
                "systemInstruction": {"parts": [{"text": "sys"}]},
                "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
                "generationConfig": {"temperature": 0.2}
            }
        }"#;
        let diff = br#"{
            "project": "proj-a",
            "requestId": "agent/1/100/t1/2",
            "request": {
                "systemInstruction": {"parts": [{"text": "other"}]},
                "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
                "generationConfig": {"temperature": 0.2}
            }
        }"#;

        let ka = fingerprint_request("auth-1", "gemini-2.5-pro", a);
        let kb = fingerprint_request("auth-1", "gemini-2.5-pro", b);
        assert_eq!(ka, kb);
        assert_ne!(ka, fingerprint_request("auth-1", "gemini-2.5-pro", diff));
        assert_ne!(ka, fingerprint_request("auth-2", "gemini-2.5-pro", a));
    }

    #[test]
    fn guard_backoff_and_expiry() {
        let guard = Guard429::new();
        assert!(guard.is_empty());
        let t0 = Instant::now();
        assert!(guard.check("k", t0).is_none());

        assert_eq!(guard.remember("k", None, t0), (Duration::ZERO, 1));
        assert!(!guard.is_empty());
        assert!(guard.check("k", t0).is_none());

        assert_eq!(guard.remember("k", None, t0), (Duration::from_secs(120), 2));
        assert_eq!(
            guard.check("k", t0 + Duration::from_secs(30)),
            Some((Duration::from_secs(90), 2))
        );
        assert!(guard.check("k", t0 + Duration::from_secs(120)).is_none());

        assert_eq!(
            guard.remember("k", None, t0 + Duration::from_secs(120)),
            (Duration::from_secs(240), 3)
        );
        assert_eq!(
            guard.remember("k", Some(Duration::from_secs(90 * 60)), t0 + Duration::from_secs(120)),
            (Duration::from_secs(30 * 60), 4)
        );
    }

    #[test]
    fn resource_exhausted_detection_excludes_empty_and_other_statuses() {
        assert!(!is_resource_exhausted_429(b""));
        assert!(!is_resource_exhausted_429(br#"{"error":{"status":"UNAVAILABLE"}}"#));
        assert!(is_resource_exhausted_429(
            br#"{"error":{"status":"RESOURCE_EXHAUSTED"}}"#
        ));
    }

    #[test]
    fn refusal_error_is_model_scoped_429() {
        let err = refusal_replay_error(Duration::from_millis(1500), 2);
        assert_eq!(err.status, 429);
        assert_eq!(err.scope, FailureScope::Model);
        assert_eq!(err.retry_after, Some(Duration::from_secs(1)));
    }
}
