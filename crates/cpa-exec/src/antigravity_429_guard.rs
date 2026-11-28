use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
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

pub(crate) struct Guard429 {
    entries: Mutex<HashMap<String, RefusalEntry>>,
}

impl Guard429 {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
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

pub(crate) fn default_guard() -> &'static Guard429 {
    static GUARD: OnceLock<Guard429> = OnceLock::new();
    GUARD.get_or_init(Guard429::new)
}

pub(crate) fn fingerprint_request(auth_id: &str, model: &str, payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    let mut write_part = |label: &str, val: &[u8]| {
        hasher.update(label.as_bytes());
        hasher.update(b":");
        hasher.update(val);
        hasher.update([0]);
    };
    write_part("auth", auth_id.trim().as_bytes());
    write_part("model", model.trim().as_bytes());

    for field in [
        "enabledCreditTypes",
        "request.systemInstruction",
        "request.contents",
        "request.tools",
        "request.toolConfig",
        "request.generationConfig",
    ] {
        let res = gj::get(payload, field);
        if res.exists() {
            write_part(field, res.raw());
        } else {
            write_part(field, b"");
        }
    }

    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn refusal_replay_error(remaining: Duration, strikes: u32) -> ExecError {
    let seconds = remaining.as_secs().max(1);
    let mut err = ExecError::local(
        429,
        FailureScope::Request,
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
        let t0 = Instant::now();
        assert!(guard.check("k", t0).is_none());

        assert_eq!(guard.remember("k", None, t0), (Duration::ZERO, 1));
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
    fn refusal_error_is_request_scoped_429() {
        let err = refusal_replay_error(Duration::from_millis(1500), 2);
        assert_eq!(err.status, 429);
        assert_eq!(err.scope, FailureScope::Request);
        assert_eq!(err.retry_after, Some(Duration::from_secs(1)));
    }
}
