//! Claude Code cloaking (claude_executor_cloaking.go): billing and identity system
//! blocks, caller prompt relocation, current-date reminder, context management,
//! cache-control placement and TTL policy, and the fake/derived user identity.

use cpa_core::gostr::GoStr;
use sha2::{Digest, Sha256};

use super::signals;
use crate::rawjson::{self, js_string};

pub(crate) const CLI_IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
/// The identity of non-interactive Claude Code (`claude -p`, the Agent SDK CLI), which
/// a cloak with the `sdk-cli` entrypoint claims (63eb891f).
pub(crate) const SDK_CLI_IDENTITY: &str = "You are a Claude agent, built on Anthropic's Claude Agent SDK.";
const AGENT_SDK_IDENTITY: &str =
    "You are Claude Code, Anthropic's official CLI for Claude, running within the Claude Agent SDK.";
pub(crate) const BILLING_PREFIX: &str = "x-anthropic-billing-header:";
const FINGERPRINT_SALT: &str = "59cf53e54c78";
pub(crate) const CONTEXT_MANAGEMENT: &str = r#"{"edits":[{"type":"clear_thinking_20251015","keep":"all"}]}"#;
pub(crate) const FABLE_REPORTING: &str = "# Reporting outcomes\n\nReport what actually happened, not what you intended. When you say something is done, sent, saved, fixed, or verified, that claim must rest on a result you observed in this session — tool output, the file as it now reads, the page as it now loads — not on what the step should have produced. If you did not check, say you did not check. If any step failed, was skipped, or came back different from what you expected, say so in the first sentence of your report, before anything else, even when the rest of the work succeeded. Never quietly work around a failure in a way that makes it look resolved; a problem the user can see is recoverable, one your summary hides is not. When you stop before the task is complete, your first line says so plainly and names what is left. Do not describe partial work as done, and do not let a summary read as more certain than the evidence behind it.";

/// Official model IDs that reject a mid-conversation `role: system` turn.
const LEGACY_SYSTEM_REMINDER_MODELS: &[&str] = &[
    "claude-3-5-haiku-20241022",
    "claude-3-5-haiku-latest",
    "claude-3-7-sonnet-20250219",
    "claude-3-7-sonnet-latest",
    "claude-haiku-4-5",
    "claude-haiku-4-5-20251001",
    "claude-opus-4",
    "claude-opus-4-20250514",
    "claude-opus-4-1",
    "claude-opus-4-1-20250805",
    "claude-opus-4-5",
    "claude-opus-4-5-20251101",
    "claude-opus-4-6",
    "claude-opus-4-7",
    "claude-sonnet-4",
    "claude-sonnet-4-20250514",
    "claude-sonnet-4-5",
    "claude-sonnet-4-5-20250929",
    "claude-sonnet-4-6",
];

/// Lowercased model without any `provider/` prefix.
pub(crate) fn canonical_model(model: &str) -> String {
    let m = model.trim().go_lower();
    m.rsplit('/').next().unwrap_or_default().to_owned()
}

pub(crate) fn legacy_system_reminder(body: &str) -> bool {
    LEGACY_SYSTEM_REMINDER_MODELS.contains(&canonical_model(rawjson::get(body, "model").str()).as_str())
}

pub(crate) fn is_fable51(model: &str) -> bool {
    let m = model.trim().go_lower();
    ["fable-5-1", "fable-5.1", "mythos-5-1", "mythos-5.1"].iter().any(|t| {
        m.match_indices(t).take(1).any(|(i, _)| {
            let next = i + t.len();
            next >= m.len() || !m.as_bytes()[next].is_ascii_digit()
        })
    })
}
pub(crate) fn is_opus55(model: &str) -> bool {
    let m = canonical_model(model);
    m == "claude-opus-5-5" || m.starts_with("claude-opus-5-5[")
}

/// `{"type":"text","text":...}` with JSON.stringify escaping and an optional marker.
pub(crate) fn text_block(text: &str, cache: Option<&str>) -> String {
    match cache {
        Some(ttl) if !ttl.is_empty() => {
            format!(
                r#"{{"type":"text","text":{},"cache_control":{{"type":"ephemeral","ttl":{}}}}}"#,
                js_string(text),
                js_string(ttl)
            )
        }
        Some(_) => format!(
            r#"{{"type":"text","text":{},"cache_control":{{"type":"ephemeral"}}}}"#,
            js_string(text)
        ),
        None => format!(r#"{{"type":"text","text":{}}}"#, js_string(text)),
    }
}
const EPHEMERAL: Option<&str> = Some("");

/// The 3-character build hash Claude Code embeds in `cc_version`, sampling UTF-16
/// code units 4, 7 and 20 of the first user text.
fn fingerprint(message: &str, version: &str) -> String {
    let units: Vec<u16> = message.encode_utf16().collect();
    let sampled: Vec<u16> = [4, 7, 20]
        .iter()
        .map(|&i| units.get(i).copied().unwrap_or(u16::from(b'0')))
        .collect();
    let sampled = String::from_utf16_lossy(&sampled);
    let digest = Sha256::digest(format!("{FINGERPRINT_SALT}{sampled}{version}").as_bytes());
    super::session::hex(&digest)[..3].to_owned()
}

pub(crate) struct Billing<'a> {
    pub signed: bool,
    pub version: &'a str,
    pub message: &'a str,
    pub entrypoint: &'a str,
    pub workload: &'a str,
    pub subagent: bool,
    pub prev_req: &'a str,
    pub prompt_id: &'a str,
    /// `cc_turn_origin`: `human`, `sdk`, or empty for none.
    pub turn_origin: &'a str,
    /// `cc_prompt_index` and `cc_turn_index`, sent only on first-party upstreams.
    pub turn_counters: Option<(u64, u64)>,
}

/// `claudeTurnOriginForEntrypoint` (704d76b3): SDK entrypoints start `sdk` turns.
pub(crate) fn turn_origin(entrypoint: &str) -> &'static str {
    match entrypoint.trim().go_lower().as_str() {
        "sdk-cli" | "sdk-ts" | "sdk-py" => "sdk",
        _ => "human",
    }
}

/// `resolveConfiguredClaudeCloakEntrypoint`: a configured cloak entrypoint, `cli` or
/// `sdk-cli`, or empty when unset. An unrecognized value reads as unset, so the cloak
/// stays `cli`; the first one is logged, without the value.
pub(crate) fn configured_entrypoint(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    match trimmed.go_lower().as_str() {
        "" => "",
        "cli" => "cli",
        "sdk-cli" => "sdk-cli",
        _ => {
            // Once per process and without the value: it comes from config or a
            // credential attribute, and each distinct value would otherwise be kept.
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    "unrecognized claude cloak entrypoint (supported: \"cli\", \"sdk-cli\"); falling back to \"cli\""
                );
            });
            ""
        }
    }
}

/// `claudeCodeIdentityForEntrypoint`.
pub(crate) fn identity_for(entrypoint: &str) -> &'static str {
    if entrypoint.trim().go_eq_fold("sdk-cli") {
        SDK_CLI_IDENTITY
    } else {
        CLI_IDENTITY
    }
}

/// `isClaudeCodeIdentitySystemText`: any of the Claude Code identity prompts.
pub(crate) fn is_identity(text: &str) -> bool {
    matches!(text.trim(), CLI_IDENTITY | SDK_CLI_IDENTITY | AGENT_SDK_IDENTITY)
}

/// More top-level members than a Messages request has parameters.
const MAX_MOVED_MEMBERS: usize = 32;

/// `ensureClaudeSDKCLIEmptyToolsDoc` (4264d35a): a cloaked `sdk-cli` request without
/// `tools` gets `"tools": []`, as native non-interactive Claude Code sends it: right
/// after `system`, with a `metadata` that came before `system` moved after it. Without
/// `system`, with `system` last and no `metadata`, or with an empty or duplicate
/// member name, `tools` goes last.
///
/// Per request: one walk over the top-level members, then a delete and an append for
/// each member that moves, a handful in a Claude request. Each costs a pass over the
/// body, so more than [`MAX_MOVED_MEMBERS`] members put `tools` last instead.
// ponytail: Go reorders any number of members, quadratic in a body of many small ones.
// Past the bound the Messages API refuses the body for its unknown fields anyway; a
// single-pass rebuild that copies sjson's delete whitespace would lift the bound.
pub(crate) fn ensure_sdk_cli_empty_tools(body: String) -> Result<String, String> {
    if rawjson::get(&body, "tools").exists() {
        return Ok(body);
    }
    let root = rawjson::parse(&body);
    if root.kind() != gjson::Kind::Object {
        return Ok(body);
    }
    let mut keys: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let (mut system, mut metadata, mut reorder) = (None, None, true);
    root.each(|key, _| {
        let key = key.str().to_owned();
        if key.is_empty() || !seen.insert(key.clone()) {
            reorder = false;
        }
        if key == "system" && system.is_none() {
            system = Some(keys.len());
        }
        if key == "metadata" && metadata.is_none() {
            metadata = Some(keys.len());
        }
        keys.push(key);
        true
    });
    let set_tools = |json: &[u8]| {
        cpa_common::json::try_set_raw(json, "tools", "[]")
            .map_err(|e| format!("inject empty tools for sdk-cli cloak: {e}"))
    };
    let moved_count = |i: usize| keys.len() - i - 1 + usize::from(metadata.is_some_and(|m| m < i));
    // sjson's delete scans back from an escaped quote as if it closed the key, so a
    // moved key holding a quote goes the append-only way.
    let moves_quoted_key = |i: usize| {
        keys.iter()
            .enumerate()
            .any(|(at, key)| (at > i || (Some(at) == metadata && at < i)) && key.contains('"'))
    };
    let system = match system {
        Some(i)
            if reorder
                && (i + 1 < keys.len() || metadata.is_some())
                && moved_count(i) <= MAX_MOVED_MEMBERS
                && !moves_quoted_key(i) =>
        {
            i
        }
        _ => return set_tools(body.as_bytes()).map(utf8),
    };
    // A second walk copies only the members that move, once the bound holds: in walk
    // order, a metadata before system and then the members after it, as Go re-appends
    // them.
    let metadata = metadata.filter(|&m| m < system);
    let mut moved: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    root.each(|key, value| {
        if Some(at) == metadata || at > system {
            moved.push((key.str().to_owned(), value.json().to_owned()));
        }
        at += 1;
        true
    });
    let path = |key: &str| format!(":{}", path_escape(key));
    let mut out = body.into_bytes();
    for (key, _) in &moved {
        out = cpa_common::json::try_delete(&out, &path(key))
            .map_err(|e| format!("reorder {key:?} for sdk-cli empty tools: {e}"))?;
    }
    out = set_tools(&out)?;
    for (key, raw) in &moved {
        out = cpa_common::json::try_set_raw(&out, &path(key), raw)
            .map_err(|e| format!("restore {key:?} after sdk-cli empty tools: {e}"))?;
    }
    Ok(utf8(out))
}

fn utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// gjson `Escape`: a backslash before each character that is not safe in a path key.
fn path_escape(key: &str) -> String {
    let safe = |c: u8| c.is_ascii_alphanumeric() || c <= b' ' || c > b'~' || matches!(c, b'_' | b'-' | b':');
    let mut out = String::with_capacity(key.len());
    for c in key.chars() {
        if c.is_ascii() && !safe(c as u8) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `extractClaudeBillingTagValue`: the trimmed value of `key=` in a billing block, where
/// the key follows the prefix's colon, a `;` or whitespace.
pub(crate) fn billing_tag<'a>(billing: &'a str, key: &str) -> &'a str {
    if !billing.starts_with(BILLING_PREFIX) || key.is_empty() {
        return "";
    }
    let needle = format!("{key}=");
    let mut from = BILLING_PREFIX.len();
    while let Some(rel) = billing[from..].find(&needle) {
        let at = from + rel;
        if matches!(billing.as_bytes()[at - 1], b':' | b';' | b' ' | b'\t') {
            let value = &billing[at + needle.len()..];
            return value[..value.find(';').unwrap_or(value.len())].trim();
        }
        from = at + needle.len();
    }
    ""
}

/// `generateBillingHeader`.
pub(crate) fn billing_header(b: &Billing<'_>) -> String {
    let entrypoint = if b.entrypoint.is_empty() { "cli" } else { b.entrypoint };
    let mut s = format!(
        "{BILLING_PREFIX} cc_version={}.{}; cc_entrypoint={entrypoint};",
        b.version,
        fingerprint(b.message, b.version)
    );
    if b.signed {
        s.push_str(" cch=00000;");
    }
    if !b.workload.is_empty() {
        s.push_str(&format!(" cc_workload={};", b.workload));
    }
    if b.subagent {
        s.push_str(" cc_is_subagent=true;");
    }
    if b.signed {
        if !b.prev_req.is_empty() {
            s.push_str(&format!(" cc_prev_req={};", b.prev_req));
        }
        if !b.prompt_id.is_empty() {
            s.push_str(&format!(" cc_prompt_id={};", b.prompt_id));
        }
        if matches!(b.turn_origin, "human" | "sdk") {
            s.push_str(&format!(" cc_turn_origin={};", b.turn_origin));
            if let Some((prompt, turn)) = b.turn_counters.filter(|_| !b.prompt_id.is_empty()) {
                s.push_str(&format!(" cc_prompt_index={prompt}; cc_turn_index={};", turn.max(1)));
            }
        }
    }
    s
}

/// `claudeBillingRawHasCCHDigits`: a `cch=` followed by five lowercase hex digits and `;`.
fn has_cch_digits(text: &str) -> bool {
    let raw = text.as_bytes();
    let mut from = 0;
    while let Some(rel) = text[from..].find("cch=") {
        let digits = from + rel + 4;
        let end = digits + 5;
        if end < raw.len()
            && raw[end] == b';'
            && raw[digits..end].iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return true;
        }
        from = digits;
    }
    false
}

/// `rewriteClaudeBillingHeaderVersion`: `cc_version=<version>.<hash>` moved to `target`
/// with its hash recomputed, only when the incoming hash reproduces from `message`.
fn rewrite_version(billing: &str, message: &str, target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty() || !billing.starts_with(BILLING_PREFIX) {
        return None;
    }
    let key = "cc_version=";
    let mut from = BILLING_PREFIX.len();
    let start = loop {
        let at = from + billing[from..].find(key)?;
        if matches!(billing.as_bytes()[at - 1], b':' | b';' | b' ' | b'\t') {
            break at + key.len();
        }
        from = at + key.len();
    };
    let end = billing[start..]
        .find([';', ' ', '\t', '\r', '\n'])
        .map_or(billing.len(), |i| start + i);
    let (version, hash) = billing[start..end].rsplit_once('.')?;
    let semver = version.split('.').count() == 3
        && version
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let hex = hash.len() == 3 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if version.is_empty() || !semver || !hex || version == target || fingerprint(message, version) != hash {
        return None;
    }
    Some(format!(
        "{}{target}.{}{}",
        &billing[..start],
        fingerprint(message, target),
        &billing[end..]
    ))
}

/// `rewriteClaudeBillingHeaderVersionDoc` (d30609e1): a stabilized device profile pins
/// a confirmed native client to another version, so its billing block follows. A signed
/// block is left alone unless `allow_signed`; a string system becomes one text block.
pub(crate) fn rewrite_billing_version(body: String, target: &str, allow_signed: bool) -> String {
    let system = rawjson::get(&body, "system");
    let (text, string_system) = match system.kind() {
        gjson::Kind::Array => {
            let first = rawjson::get(&body, "system.0.text");
            if first.kind() != gjson::Kind::String {
                return body;
            }
            (first.str().to_owned(), false)
        }
        gjson::Kind::String => (system.str().to_owned(), true),
        _ => return body,
    };
    if !text.starts_with(BILLING_PREFIX) || (!allow_signed && has_cch_digits(&text)) {
        return body;
    }
    let Some(updated) = rewrite_version(&text, &fingerprint_message(&body), target) else {
        return body;
    };
    set_billing_text(&body, &updated, string_system)
}

/// `rewriteClaudeBillingHeaderIdentityDoc` (1fb379b7): a stabilized device profile also
/// names the caller's entrypoint, so the billing block's `cc_entrypoint` follows it, and
/// `cc_turn_origin` with it. A signed block is left alone unless `allow_signed`.
pub(crate) fn rewrite_billing_identity(body: String, version: &str, entrypoint: &str, allow_signed: bool) -> String {
    if !allow_signed {
        let system = rawjson::get(&body, "system");
        let signed = match system.kind() {
            gjson::Kind::Array => {
                let first = rawjson::get(&body, "system.0.text");
                has_cch_digits(first.json()) || has_cch_digits(first.str())
            }
            gjson::Kind::String => has_cch_digits(system.json()) || has_cch_digits(system.str()),
            _ => false,
        };
        if signed {
            return body;
        }
    }
    let body = if version.trim().is_empty() {
        body
    } else {
        rewrite_billing_version(body, version, allow_signed)
    };
    if entrypoint.is_empty() {
        return body;
    }
    let mut billing = rawjson::string(&body, "system.0.text");
    if billing.is_empty() {
        billing = rawjson::string(&body, "system");
    }
    if !billing.starts_with(BILLING_PREFIX) {
        return body;
    }
    const MARKER: &str = "cc_entrypoint=";
    let Some(at) = billing.find(MARKER) else {
        return body;
    };
    let start = at + MARKER.len();
    let end = billing[start..]
        .find([';', ' ', '\t'])
        .map_or(billing.len(), |i| start + i);
    if billing[start..end].trim() == entrypoint {
        return body;
    }
    let path = if rawjson::get(&body, "system.0.text").kind() == gjson::Kind::String {
        "system.0.text"
    } else {
        "system"
    };
    let mut updated = format!("{}{entrypoint}{}", &billing[..start], &billing[end..]);
    let origin = turn_origin(entrypoint);
    let existing = billing_tag(&updated, "cc_turn_origin");
    if !existing.is_empty() && existing != origin {
        updated = rewrite_tag(&updated, "cc_turn_origin", origin);
    }
    rawjson::set_str(&body, path, &updated)
}

/// `rewriteClaudeBillingTag`: the value after the first `key=`, up to `;`, replaced.
fn rewrite_tag(billing: &str, key: &str, value: &str) -> String {
    let needle = format!("{key}=");
    let Some(at) = billing.find(&needle) else {
        return billing.to_owned();
    };
    let start = at + needle.len();
    let end = billing[start..].find(';').map_or(billing.len(), |i| start + i);
    format!("{}{value}{}", &billing[..start], &billing[end..])
}

/// Writes the billing block back: into `system.0.text`, or as the one block of a system
/// that was a string.
pub(crate) fn set_billing_text(body: &str, text: &str, string_system: bool) -> String {
    if string_system {
        rawjson::set_raw(body, "system", &format!("[{}]", text_block(text, None)))
    } else {
        rawjson::set_str(body, "system.0.text", text)
    }
}

pub(crate) fn first_user_index(body: &str) -> Option<usize> {
    rawjson::get(body, "messages")
        .items()
        .iter()
        .position(|m| m.get("role").str() == "user")
}

fn date_reminder_prefix(text: &str) -> bool {
    text.starts_with("<system-reminder>\nAs you answer the user's questions, you can use the following context:\n# currentDate\nToday's date is ")
}
fn context_reminder(text: &str) -> bool {
    text.starts_with("<system-reminder>") && text.contains("</system-reminder>")
}

/// `claudeBillingFingerprintMessageText`: the first user text that is not a reminder.
pub(crate) fn fingerprint_message(body: &str) -> String {
    let Some(idx) = first_user_index(body) else {
        return String::new();
    };
    let content = rawjson::get(body, &format!("messages.{idx}.content")).json().to_owned();
    let content = rawjson::parse(&content);
    match content.kind() {
        gjson::Kind::String => content.str().to_owned(),
        gjson::Kind::Array => content
            .array()
            .iter()
            .filter(|p| p.get("type").str() == "text")
            .map(|p| p.get("text").str().to_owned())
            .find(|t| !date_reminder_prefix(t) && !context_reminder(t))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// `isValidClaudeCacheControl` (v8.0.27, be8c35f): only an object whose `type` is the
/// string `ephemeral` is a breakpoint; `null` and other shapes are ignored.
pub(crate) fn valid_cache_control(cc: &rawjson::Value) -> bool {
    cc.kind() == gjson::Kind::Object
        && cc.get("type").kind() == gjson::Kind::String
        && cc.get("type").str() == "ephemeral"
}

/// A caller system block that cloaking moves: its text and, when it carried a valid
/// breakpoint, that breakpoint's raw JSON (`forwardedClaudeSystemPromptBlock`).
#[derive(Clone)]
pub(crate) struct Forwarded {
    pub text: String,
    pub cache: Option<String>,
}

impl Forwarded {
    pub(crate) fn plain(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            cache: None,
        }
    }
}

/// `collectForwardedClaudeSystemPromptBlocksWithCache`.
pub(crate) fn forwarded_system_blocks(body: &str) -> Vec<Forwarded> {
    let system = rawjson::get(body, "system");
    let keep = |t: &str| !t.trim().is_empty() && !t.trim_start().starts_with(BILLING_PREFIX) && !is_identity(t);
    match system.kind() {
        gjson::Kind::Array => system
            .array()
            .iter()
            .filter(|p| p.get("type").str() == "text" && keep(p.get("text").str()))
            .map(|p| {
                let cc = p.get("cache_control");
                Forwarded {
                    text: p.get("text").str().to_owned(),
                    cache: valid_cache_control(&cc).then(|| cc.json().to_owned()),
                }
            })
            .collect(),
        gjson::Kind::String if keep(system.str()) => vec![Forwarded::plain(system.str())],
        _ => Vec::new(),
    }
}

/// The breakpoint a caller put on its own Claude Code identity block, which cloaking
/// replaces: in explicit cache mode the replacement carries it (the last one, with its
/// TTL), so a caller whose only system breakpoint sat there keeps a cached prefix. Go
/// drops it with the block (docs/DIFFERENCES-FROM-GO.md).
fn identity_marker(body: &str) -> Option<String> {
    let system = rawjson::get(body, "system");
    if system.kind() != gjson::Kind::Array {
        return None;
    }
    system
        .array()
        .iter()
        .rev()
        .filter(|p| p.get("type").str() == "text" && is_identity(p.get("text").str()))
        .map(|p| p.get("cache_control"))
        .find(valid_cache_control)
        .map(|cc| cc.json().to_owned())
}

/// `buildForwardedSystemBlock` (v8.0.27, eb6a768): CPA's default breakpoint, or in
/// explicit cache mode exactly the breakpoint the caller put on the block (or none).
fn forwarded_block(text: &str, block: &Forwarded, explicit: bool) -> String {
    match (&block.cache, explicit) {
        (Some(cc), true) => format!(r#"{{"type":"text","text":{},"cache_control":{cc}}}"#, js_string(text)),
        (None, true) => text_block(text, None),
        (_, false) => text_block(text, EPHEMERAL),
    }
}

/// `validateClaudeCallerSystemBlocks`: non-text system blocks have no destination.
pub(crate) fn invalid_system_block(body: &str) -> Option<String> {
    let system = rawjson::get(body, "system");
    if system.kind() != gjson::Kind::Array {
        return None;
    }
    system.array().iter().enumerate().find_map(|(i, p)| {
        let kind = p.get("type").str().trim().to_owned();
        (kind != "text").then(|| {
            let kind = if kind.is_empty() { "unknown".to_owned() } else { kind };
            format!(
                "invalid_request_error: system.{i}.type: Input should be 'text'. System instructions support text only, but this block has type {}. Move non-text content into a user message.",
                rawjson::go_string(&kind).replace("\\u003c", "<").replace("\\u003e", ">").replace("\\u0026", "&")
            )
        })
    })
}

fn reminder(text: &str) -> String {
    let mut r = format!("<system-reminder>\n{text}");
    if !text.ends_with('\n') {
        r.push('\n');
    }
    r.push_str("</system-reminder>");
    r
}

/// Legacy models: caller system prompts become reminders in the first user turn
/// (`prependClaudeSystemReminderBlocksToFirstUserMessage`). In explicit cache mode a
/// reminder keeps the breakpoint its system block carried.
pub(crate) fn prepend_reminders(body: &str, blocks: &[Forwarded], explicit: bool) -> String {
    let Some(idx) = first_user_index(body) else {
        return body.to_owned();
    };
    if blocks.is_empty() {
        return body.to_owned();
    }
    let reminders: Vec<String> = blocks.iter().map(|b| reminder(&b.text)).collect();
    let reminder_block = |i: usize| match (&blocks[i].cache, explicit) {
        (Some(cc), true) => format!(
            r#"{{"type":"text","text":{},"cache_control":{cc}}}"#,
            js_string(&reminders[i])
        ),
        _ => text_block(&reminders[i], None),
    };
    let path = format!("messages.{idx}.content");
    let content = rawjson::get(body, &path);
    if content.kind() == gjson::Kind::Array {
        let blocks = content.array();
        let mut existing: std::collections::HashMap<String, usize> = Default::default();
        for b in &blocks {
            if b.get("type").str() == "text" {
                *existing.entry(b.get("text").str().to_owned()).or_default() += 1;
            }
        }
        let mut new_blocks = Vec::new();
        for (i, r) in reminders.iter().enumerate() {
            match existing.get_mut(r) {
                Some(n) if *n > 0 => *n -= 1,
                _ => new_blocks.push(reminder_block(i)),
            }
        }
        if new_blocks.is_empty() {
            return body.to_owned();
        }
        let at = blocks
            .iter()
            .take_while(|b| b.get("type").str() == "tool_result")
            .count();
        let mut raw: Vec<String> = blocks.iter().map(|b| b.json().to_owned()).collect();
        raw.splice(at..at, new_blocks);
        return rawjson::set_raw(body, &path, &format!("[{}]", raw.join(",")));
    }
    if content.kind() == gjson::Kind::String {
        let mut raw: Vec<String> = (0..reminders.len()).map(reminder_block).collect();
        raw.push(text_block(content.str(), None));
        return rawjson::set_raw(body, &path, &format!("[{}]", raw.join(",")));
    }
    body.to_owned()
}

pub(crate) fn message_text(content: &rawjson::Value) -> String {
    match content.kind() {
        gjson::Kind::String => content.str().to_owned(),
        gjson::Kind::Array => content
            .array()
            .iter()
            .filter(|b| b.get("type").str() == "text")
            .map(|b| b.get("text").str().to_owned())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

/// `isClaudeSystemDirectiveMessage` (v8.0.27, 2d8ec73): a `role: system` turn with an
/// empty content array and an `output_config`, which Anthropic accepts anywhere.
fn system_directive(message: &rawjson::Value) -> bool {
    let content = message.get("content");
    message.get("role").str() == "system"
        && message.get("output_config").exists()
        && content.kind() == gjson::Kind::Array
        && content.array().is_empty()
}

/// `claudeLeadingUserRunEnd`: the index after the first user turn and the user turns
/// that follow it, skipping effort directives between them.
pub(crate) fn leading_user_run_end(messages: &[rawjson::Value], first_user: usize) -> usize {
    let mut at = first_user + 1;
    while at < messages.len() && (messages[at].get("role").str() == "user" || system_directive(&messages[at])) {
        at += 1;
    }
    at
}

/// Current models: each caller system block becomes an operator-level system turn
/// after the first user turn(s), leaving the cached top-level prefix untouched
/// (`insertClaudeMidConversationSystemBlocks`).
pub(crate) fn insert_mid_system(body: &str, blocks: &[Forwarded], explicit: bool) -> String {
    let Some(first) = first_user_index(body) else {
        return body.to_owned();
    };
    let messages = rawjson::get(body, "messages");
    if blocks.is_empty() || messages.kind() != gjson::Kind::Array {
        return body.to_owned();
    }
    let msgs = messages.array();
    let at = leading_user_run_end(&msgs, first);
    if msgs.len() - at >= blocks.len()
        && blocks.iter().enumerate().all(|(i, b)| {
            let m = &msgs[at + i];
            m.get("role").str() == "system" && message_text(&m.get("content")) == b.text
        })
    {
        return body.to_owned();
    }
    let inserted: Vec<String> = blocks
        .iter()
        .map(|b| {
            format!(
                r#"{{"role":"system","content":[{}]}}"#,
                forwarded_block(&b.text, b, explicit)
            )
        })
        .collect();
    // The messages joined with the new turns at `at`, written once: per-message copies,
    // their join and its bracketing were three more body-sized buffers.
    let size = messages.json().len() + inserted.iter().map(|m| m.len() + 1).sum::<usize>();
    let mut array = String::with_capacity(size);
    array.push('[');
    for (i, message) in msgs[..at]
        .iter()
        .map(|m| m.json())
        .chain(inserted.iter().map(String::as_str))
        .chain(msgs[at..].iter().map(|m| m.json()))
        .enumerate()
    {
        if i > 0 {
            array.push(',');
        }
        array.push_str(message);
    }
    array.push(']');
    rawjson::set_raw(body, "messages", &array)
}

/// Advisor results are bound to message positions; splicing would break them.
pub(crate) fn has_advisor_history(body: &str) -> bool {
    rawjson::get(body, "messages").items().iter().any(|msg| {
        let content = msg.get("content");
        match content.kind() {
            gjson::Kind::Array => content.array().iter().any(|b| match b.get("type").str() {
                "advisor_tool_result" | "advisor_redacted_result" => true,
                "server_tool_use" => b.get("name").str() == "advisor",
                "tool_result" => {
                    let inner = b.get("content");
                    match inner.kind() {
                        gjson::Kind::Array => inner
                            .array()
                            .iter()
                            .any(|x| x.get("type").str() == "advisor_redacted_result"),
                        gjson::Kind::Object => inner.get("type").str() == "advisor_redacted_result",
                        _ => false,
                    }
                }
                _ => false,
            }),
            gjson::Kind::Object => matches!(
                content.get("type").str(),
                "advisor_tool_result" | "advisor_redacted_result"
            ),
            _ => false,
        }
    })
}

pub(crate) fn date_reminder(date: &str) -> String {
    format!(
        "<system-reminder>\nAs you answer the user's questions, you can use the following context:\n# currentDate\nToday's date is {date}.\n\n      IMPORTANT: this context may or may not be relevant to your tasks. You should not respond to this context unless it is highly relevant to your task.\n</system-reminder>\n\n"
    )
}

/// `withEphemeralCacheControl`.
fn with_ephemeral(raw: &str) -> String {
    rawjson::set_raw(raw, "cache_control", r#"{"type":"ephemeral"}"#)
}

/// `injectClaudeCodeCurrentDateInternal`: date reminder first (after tool results), and
/// the first real user text carries the default breakpoint, except in explicit cache
/// mode (v8.0.27, eb6a768), where CPA adds no breakpoint.
pub(crate) fn inject_current_date(body: &str, date: &str, explicit: bool) -> String {
    let Some(idx) = first_user_index(body) else {
        return body.to_owned();
    };
    let path = format!("messages.{idx}.content");
    let content = rawjson::get(body, &path);
    let date_block = text_block(&date_reminder(date), None);
    if content.kind() == gjson::Kind::String {
        let user = text_block(content.str(), if explicit { None } else { EPHEMERAL });
        return rawjson::set_raw(body, &path, &format!("[{date_block},{user}]"));
    }
    if content.kind() != gjson::Kind::Array {
        return body.to_owned();
    }
    let mut raw = Vec::new();
    let mut cached = false;
    for block in content.array() {
        if block.get("type").str() == "text" {
            let text = block.get("text").str().to_owned();
            if date_reminder_prefix(&text) {
                continue;
            }
            if !explicit && !cached && !context_reminder(&text) {
                raw.push(with_ephemeral(block.json()));
                cached = true;
                continue;
            }
        }
        raw.push(block.json().to_owned());
    }
    let at = raw
        .iter()
        .take_while(|b| rawjson::get(b, "type").str() == "tool_result")
        .count();
    raw.insert(at, date_block);
    rawjson::set_raw(body, &path, &format!("[{}]", raw.join(",")))
}

pub(crate) struct SystemPlan<'a> {
    pub strict: bool,
    /// The Claude Code identity text ([`identity_for`]).
    pub identity: &'a str,
    pub billing: Billing<'a>,
    /// The session-pinned date, else today's.
    pub date: &'a str,
    /// `prompt_cache_options.mode: explicit`: CPA adds no breakpoints of its own.
    pub explicit: bool,
}

/// `checkSystemInstructionsWithSigningModeAt`. Takes the body so it is freed as soon as
/// the first rewrite has copied it.
///
/// Without advisor history, caller system text on a current model goes after the
/// leading user run, for API keys as for OAuth logins. Go v8.0.27 keeps it top-level
/// for an API key while the leading user run ends the conversation or holds more than
/// one turn (5d89040, eca1d11, 39632e5), so the second turn of a conversation moves it
/// and misses the cache from the identity block on (docs/DIFFERENCES-FROM-GO.md).
pub(crate) fn install_system(body: String, plan: &SystemPlan<'_>) -> String {
    // Explicit mode only: the caller's identity-block breakpoint moves to ours unless
    // that breaks the breakpoint order or budget, which then drops just that marker.
    if plan.explicit
        && let Some(cc) = identity_marker(&body)
    {
        let moved = install_system_with(body.clone(), plan, Some(&cc));
        if breakpoints_valid(&moved) {
            return moved;
        }
    }
    install_system_with(body, plan, None)
}

/// Whether `body`'s breakpoints, in tools, system, messages order and then a top-level
/// automatic one, stay within Anthropic's four (three with a thread) and never put a
/// 1h TTL after a 5m one.
fn breakpoints_valid(body: &str) -> bool {
    let long = |cc: &rawjson::Value| cc.get("ttl").str() == "1h";
    let blocks = signals::blocks(body);
    let mut ttls: Vec<bool> = blocks
        .iter()
        .map(|(_, block)| rawjson::get(block, "cache_control"))
        .filter(valid_cache_control)
        .map(|cc| long(&cc))
        .collect();
    let top = rawjson::get(body, "cache_control");
    if valid_cache_control(&top) {
        ttls.push(long(&top));
    }
    let budget = if super::thread::present(body) { 3 } else { 4 };
    ttls.len() <= budget && ttls.windows(2).all(|w| w[0] || !w[1])
}

fn install_system_with(body: String, plan: &SystemPlan<'_>, marker: Option<&str>) -> String {
    let forwarded = forwarded_system_blocks(&body);
    let message = fingerprint_message(&body);
    let billing = Billing {
        message: &message,
        ..plan.billing
    };
    let identity = match (plan.explicit, marker) {
        (true, Some(cc)) => format!(
            r#"{{"type":"text","text":{},"cache_control":{cc}}}"#,
            js_string(plan.identity)
        ),
        (true, None) => text_block(plan.identity, None),
        (false, _) => text_block(plan.identity, EPHEMERAL),
    };
    let mut blocks = vec![text_block(&billing_header(&billing), None), identity];
    if is_fable51(rawjson::get(&body, "model").str()) && !signals::probe_or_helper(&body) {
        blocks.push(text_block(FABLE_REPORTING, None));
    }
    let mut body = {
        let input = body;
        rawjson::set_raw(&input, "system", &format!("[{}]", blocks.join(",")))
    };
    if !plan.strict && !forwarded.is_empty() {
        if has_advisor_history(&body) {
            blocks.extend(forwarded.iter().map(|b| forwarded_block(&b.text, b, plan.explicit)));
            body = rawjson::set_raw(&body, "system", &format!("[{}]", blocks.join(",")));
        } else if legacy_system_reminder(&body) {
            body = prepend_reminders(&body, &forwarded, plan.explicit);
        } else {
            body = insert_mid_system(&body, &forwarded, plan.explicit);
        }
    }
    inject_current_date(&body, plan.date, plan.explicit)
}

/// `relocateClaudeSystemPromptForCountTokensWithPolicy`: count_tokens carries no CLI
/// blocks but caller system text is still counted in its Messages position, which is
/// [`install_system`]'s for API keys too.
pub(crate) fn relocate_system_for_count(body: &str, strict: bool, explicit: bool) -> String {
    if !rawjson::get(body, "system").exists() {
        return body.to_owned();
    }
    let forwarded = if strict {
        Vec::new()
    } else {
        forwarded_system_blocks(body)
    };
    if forwarded.is_empty() {
        return rawjson::delete(body, "system");
    }
    if has_advisor_history(body) {
        let blocks: Vec<_> = forwarded
            .iter()
            .map(|b| forwarded_block(&b.text, b, explicit))
            .collect();
        return rawjson::set_raw(body, "system", &format!("[{}]", blocks.join(",")));
    }
    let body = rawjson::delete(body, "system");
    if legacy_system_reminder(&body) {
        prepend_reminders(&body, &forwarded, explicit)
    } else {
        insert_mid_system(&body, &forwarded, explicit)
    }
}

/// `isExplicitPromptCacheMode` (v8.0.27, eb6a768): any of the request's forms sets
/// `prompt_cache_options.mode` to `explicit` (case-insensitive).
///
/// Per request: a substring scan of each form, and a key lookup only in a form that
/// may hold the key. The lookup is Go's gjson: with duplicate `prompt_cache_options`
/// members it reads the first one that has a `mode`.
pub(crate) fn explicit_cache_mode(bodies: &[&str]) -> bool {
    bodies.iter().any(|body| {
        signals::may_contain(body, &["prompt_cache_options"])
            && cpa_common::json::get(body.as_bytes(), "prompt_cache_options.mode")
                .str()
                .trim()
                .eq_ignore_ascii_case("explicit")
    })
}

/// `stripPromptCacheOptions`: the option is CPA's, never Anthropic's.
pub(crate) fn strip_prompt_cache_options(body: String) -> String {
    rawjson::delete_owned(body, "prompt_cache_options")
}

pub(crate) fn thinking_accepts_clear(body: &str) -> bool {
    matches!(rawjson::get(body, "thinking.type").str(), "enabled" | "adaptive")
}

/// `injectClaudeCodeContextManagement`.
pub(crate) fn inject_context_management(body: &str) -> Option<String> {
    (!rawjson::get(body, "context_management").exists() && thinking_accepts_clear(body))
        .then(|| rawjson::set_raw(body, "context_management", CONTEXT_MANAGEMENT))
}

/// `reconcileClaudeCodeContextManagement`.
pub(crate) fn reconcile_context_management(body: String, eligible: bool, caller_owned: bool, injected: bool) -> String {
    let current = rawjson::get(&body, "context_management");
    if !thinking_accepts_clear(&body) {
        if caller_owned || !injected || current.json() != CONTEXT_MANAGEMENT {
            return body;
        }
        return rawjson::delete(&body, "context_management");
    }
    if !eligible || caller_owned || current.exists() {
        return body;
    }
    rawjson::set_raw(&body, "context_management", CONTEXT_MANAGEMENT)
}

pub(crate) fn count_cache_controls(body: &str) -> usize {
    // Go counts system, tools, then messages; the total is order-independent.
    signals::blocks(body)
        .iter()
        .filter(|(_, block)| valid_cache_control(&rawjson::get(block, "cache_control")))
        .count()
}

/// `upgradeClaudeCacheControlTTL`: every marker without an explicit ttl joins `ttl`.
pub(crate) fn upgrade_ttl(body: String, ttl: &str) -> String {
    if !rawjson::valid(&body) {
        return body;
    }
    // Go visits the blocks of the payload it was given; each edit touches only its own
    // block, so the remaining blocks read the same before and after the others.
    let mut edits = Vec::new();
    for (path, block) in signals::blocks(&body) {
        let parsed = rawjson::get(&block, "cache_control");
        if parsed.kind() != gjson::Kind::Object
            || parsed.get("ttl").exists()
            || parsed.get("type").kind() != gjson::Kind::String
        {
            continue;
        }
        let mut upgraded = format!(
            r#"{{"type":{},"ttl":{}"#,
            js_string(parsed.get("type").str()),
            js_string(ttl)
        );
        let scope = parsed.get("scope");
        if scope.exists() {
            upgraded.push_str(&format!(r#","scope":{}"#, scope.json()));
        }
        upgraded.push('}');
        edits.push((format!("{path}.cache_control"), upgraded));
    }
    edits
        .into_iter()
        .fold(body, |body, (path, upgraded)| rawjson::set_raw(&body, &path, &upgraded))
}

/// `stripClaudeCacheControlTTL`.
pub(crate) fn strip_ttl(body: String) -> String {
    if !rawjson::valid(&body) {
        return body;
    }
    let paths: Vec<String> = signals::blocks(&body)
        .into_iter()
        .filter(|(_, block)| {
            let cc = rawjson::get(block, "cache_control");
            cc.kind() == gjson::Kind::Object && cc.get("ttl").exists()
        })
        .map(|(path, _)| format!("{path}.cache_control.ttl"))
        .collect();
    paths.iter().fold(body, |body, path| rawjson::delete(&body, path))
}

/// `normalizeCacheControlTTL`: a 1h marker may not follow a 5m one in evaluation order.
pub(crate) fn normalize_ttl(body: String) -> String {
    if !rawjson::valid(&body) {
        return body;
    }
    let mut paths = Vec::new();
    let mut seen_5m = false;
    for (path, block) in signals::blocks(&body) {
        let parsed = rawjson::get(&block, "cache_control");
        if !valid_cache_control(&parsed) {
            continue;
        }
        let ttl = parsed.get("ttl");
        if ttl.kind() != gjson::Kind::String || ttl.str() != "1h" {
            seen_5m = true;
            continue;
        }
        if seen_5m {
            paths.push(format!("{path}.cache_control.ttl"));
        }
    }
    paths.iter().fold(body, |body, path| rawjson::delete(&body, path))
}

/// `enforceCacheControlLimit`: drop the earliest non-final system/tool markers, then
/// message markers, then any remaining system/tool markers.
///
/// One walk finds every marker; the chosen blocks are rewritten on their own and
/// spliced into one copy of the body (removing a `cache_control` key never moves
/// another block, so their offsets and paths stay valid).
pub(crate) fn enforce_cache_limit(body: String, mut max: usize) -> String {
    if !rawjson::valid(&body) {
        return body;
    }
    let blocks = signals::blocks(&body);
    let marked: Vec<&(String, std::borrow::Cow<'_, str>)> = blocks
        .iter()
        .filter(|(_, block)| valid_cache_control(&rawjson::get(block, "cache_control")))
        .collect();
    let total = marked.len();
    // Anthropic reserves one breakpoint for thread continuation (v8.0.27, 26e5efb). The
    // lookup matters only once the markers reach the limit.
    if total >= max && super::thread::present(&body) {
        max = max.saturating_sub(1);
    }
    if total <= max {
        drop(blocks);
        return body;
    }
    let in_section = |section: &str| -> Vec<_> {
        marked
            .iter()
            .copied()
            .filter(|(path, _)| path.split('.').next() == Some(section))
            .collect()
    };
    let (system, tools, messages) = (in_section("system"), in_section("tools"), in_section("messages"));
    // Go's phases in order: each one is reached only once every earlier candidate went.
    let last = |marked: &[_]| marked.len().saturating_sub(1);
    let (s, t) = (last(&system), last(&tools));
    let order = [&system[..s], &tools[..t], &messages[..], &system[s..], &tools[t..]].concat();
    let mut edits = Vec::new();
    let mut by_path = Vec::new();
    for (path, block) in order.into_iter().take(total - max) {
        match block {
            std::borrow::Cow::Borrowed(raw) => {
                let start = raw.as_ptr() as usize - body.as_ptr() as usize;
                edits.push((start, start + raw.len(), rawjson::delete(raw, "cache_control")));
            }
            std::borrow::Cow::Owned(_) => by_path.push(format!("{path}.cache_control")),
        }
    }
    edits.sort_by_key(|(start, ..)| *start);
    let mut out = String::with_capacity(body.len());
    let mut at = 0;
    for (start, end, block) in &edits {
        out.push_str(&body[at..*start]);
        out.push_str(block);
        at = *end;
    }
    out.push_str(&body[at..]);
    drop(blocks);
    by_path.iter().fold(out, |body, path| rawjson::delete(&body, path))
}

fn cacheable_system(body: &str) -> bool {
    let system = rawjson::get(body, "system");
    match system.kind() {
        gjson::Kind::Array => !system.array().is_empty(),
        gjson::Kind::String => !system.str().trim().is_empty(),
        _ => false,
    }
}

/// `ensureCacheControl`: CPA-owned breakpoints for non-native callers.
pub(crate) fn ensure_cache_control(mut body: String) -> String {
    if !cacheable_system(&body) {
        body = inject_tools_cache(&body);
    }
    body = inject_system_cache(&body);
    inject_messages_cache(&body)
}

const MARKER: &str = r#"{"type":"ephemeral"}"#;

fn inject_tools_cache(body: &str) -> String {
    let tools = rawjson::get(body, "tools");
    if tools.kind() != gjson::Kind::Array {
        return body.to_owned();
    }
    let mut last = None;
    for (i, tool) in tools.array().iter().enumerate() {
        if valid_cache_control(&tool.get("cache_control")) {
            return body.to_owned();
        }
        if !tool.get("defer_loading").bool() {
            last = Some(i);
        }
    }
    match last {
        Some(i) => rawjson::set_raw(body, &format!("tools.{i}.cache_control"), MARKER),
        None => body.to_owned(),
    }
}

fn inject_system_cache(body: &str) -> String {
    let system = rawjson::get(body, "system");
    match system.kind() {
        gjson::Kind::Array => {
            let items = system.array();
            if items.is_empty() || items.iter().any(|b| valid_cache_control(&b.get("cache_control"))) {
                return body.to_owned();
            }
            rawjson::set_raw(body, &format!("system.{}.cache_control", items.len() - 1), MARKER)
        }
        gjson::Kind::String if !system.str().trim().is_empty() => {
            rawjson::set_raw(body, "system", &format!("[{}]", text_block(system.str(), EPHEMERAL)))
        }
        _ => body.to_owned(),
    }
}

fn eligible_for_rolling_cache(message: &rawjson::Value) -> bool {
    let content = message.get("content");
    if content.kind() == gjson::Kind::String {
        return true;
    }
    let blocks = content.array();
    if content.kind() != gjson::Kind::Array || blocks.is_empty() {
        return false;
    }
    if message.get("role").str() != "assistant" {
        return true;
    }
    !matches!(
        blocks.last().map(|b| b.get("type").str().to_owned()).as_deref(),
        Some("thinking" | "redacted_thinking")
    )
}

fn inject_messages_cache(body: &str) -> String {
    let messages = rawjson::get(body, "messages");
    if messages.kind() != gjson::Kind::Array {
        return body.to_owned();
    }
    let msgs = messages.array();
    let last_eligible = msgs
        .iter()
        .rposition(|m| matches!(m.get("role").str(), "user" | "assistant") && eligible_for_rolling_cache(m));
    let Some(idx) = last_eligible else {
        return body.to_owned();
    };
    if let Some(final_msg) = msgs.last() {
        let content = final_msg.get("content");
        if final_msg.get("role").str() == "system"
            && content.kind() == gjson::Kind::String
            && !content.str().trim().is_empty()
        {
            return rawjson::set_raw(
                body,
                &format!("messages.{}.content", msgs.len() - 1),
                &format!("[{}]", text_block(content.str(), EPHEMERAL)),
            );
        }
    }
    let path = format!("messages.{idx}.content");
    let content = rawjson::get(body, &path);
    match content.kind() {
        gjson::Kind::Array => {
            let blocks = content.array();
            if blocks.iter().any(|b| valid_cache_control(&b.get("cache_control"))) || blocks.is_empty() {
                return body.to_owned();
            }
            rawjson::set_raw(body, &format!("{path}.{}.cache_control", blocks.len() - 1), MARKER)
        }
        gjson::Kind::String => rawjson::set_raw(body, &path, &format!("[{}]", text_block(content.str(), EPHEMERAL))),
        _ => body.to_owned(),
    }
}

/// `generateFakeUserIDWithSessionID` for non-CLI-profile cloaking.
pub(crate) fn fake_user_id(session_id: &str) -> String {
    let session = uuid::Uuid::parse_str(session_id)
        .map(|_| session_id.to_owned())
        .unwrap_or_else(|_| super::session::new_v4());
    let mut bytes = [0u8; 32];
    let _ = getrandom::fill(&mut bytes);
    format!(
        r#"{{"device_id":"{}","account_uuid":"","session_id":{}}}"#,
        super::session::hex(&bytes),
        rawjson::go_string(&session)
    )
}

/// Case-insensitive literal matcher, longest words first (`BuildSensitiveWordMatcher`).
pub(crate) struct SensitiveWords(regex::Regex);

impl SensitiveWords {
    pub fn new(words: &[String]) -> Option<Self> {
        let mut valid: Vec<&str> = words
            .iter()
            .map(|w| w.trim())
            .filter(|w| w.chars().count() >= 2 && !w.contains('\u{200B}'))
            .collect();
        if valid.is_empty() {
            return None;
        }
        // Go's sort.Slice is not stable; equal-length order cannot change which
        // text matches because alternatives of equal length cannot both match at
        // one position unless they are equal ignoring case.
        valid.sort_by_key(|w| std::cmp::Reverse(w.len()));
        let pattern = format!(
            "(?i){}",
            valid.iter().map(|w| regex::escape(w)).collect::<Vec<_>>().join("|")
        );
        regex::Regex::new(&pattern).ok().map(Self)
    }

    fn apply(&self, text: &str) -> String {
        self.0
            .replace_all(text, |c: &regex::Captures<'_>| {
                let word = &c[0];
                let mut chars = word.chars();
                match chars.next() {
                    Some(first) if !word.contains('\u{200B}') && first.len_utf8() < word.len() => {
                        format!("{first}\u{200B}{}", chars.as_str())
                    }
                    _ => word.to_owned(),
                }
            })
            .into_owned()
    }

    /// `ObfuscateSensitiveWords`: system (except billing) and message text.
    pub fn obfuscate(&self, body: &str) -> String {
        let mut body = body.to_owned();
        let system = rawjson::get(&body, "system");
        match system.kind() {
            gjson::Kind::Array => {
                let edits: Vec<(String, String)> = system
                    .array()
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| b.get("type").str() == "text" && !b.get("text").str().starts_with(BILLING_PREFIX))
                    .filter_map(|(i, b)| {
                        let text = b.get("text").str().to_owned();
                        let out = self.apply(&text);
                        (out != text).then(|| (format!("system.{i}.text"), out))
                    })
                    .collect();
                for (path, text) in edits {
                    body = rawjson::set_str(&body, &path, &text);
                }
            }
            gjson::Kind::String if !system.str().starts_with(BILLING_PREFIX) => {
                let text = system.str().to_owned();
                let out = self.apply(&text);
                if out != text {
                    body = rawjson::set_str(&body, "system", &out);
                }
            }
            _ => {}
        }
        let count = rawjson::get(&body, "messages").items().len();
        for m in 0..count {
            let path = format!("messages.{m}.content");
            let content = rawjson::get(&body, &path).json().to_owned();
            let parsed = rawjson::parse(&content);
            match parsed.kind() {
                gjson::Kind::String => {
                    let out = self.apply(parsed.str());
                    if out != parsed.str() {
                        body = rawjson::set_str(&body, &path, &out);
                    }
                }
                gjson::Kind::Array => {
                    for (i, block) in parsed.array().iter().enumerate() {
                        if block.get("type").str() != "text" {
                            continue;
                        }
                        let text = block.get("text").str().to_owned();
                        let out = self.apply(&text);
                        if out != text {
                            body = rawjson::set_str(&body, &format!("{path}.{i}.text"), &out);
                        }
                    }
                }
                _ => {}
            }
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In explicit cache mode the caller's breakpoint on its own identity block, TTL
    /// included, moves to the identity block cloaking installs; without one, or in the
    /// default mode, the identity block is as before.
    #[test]
    fn identity_block_keeps_the_callers_explicit_breakpoint() {
        let plan = |explicit| SystemPlan {
            strict: false,
            identity: CLI_IDENTITY,
            billing: Billing {
                signed: false,
                version: "2.1.351",
                message: "",
                entrypoint: "cli",
                workload: "",
                subagent: false,
                prev_req: "",
                prompt_id: "",
                turn_origin: "",
                turn_counters: None,
            },
            date: "2026-12-19",
            explicit,
        };
        let body = |identity: &str| {
            format!(
                r#"{{"model":"claude-sonnet-4-6","system":[{{"type":"text","text":"{identity}","cache_control":{{"type":"ephemeral","ttl":"1h"}}}}],"messages":[{{"role":"user","content":"hi"}}]}}"#
            )
        };
        for identity in [CLI_IDENTITY, SDK_CLI_IDENTITY, AGENT_SDK_IDENTITY] {
            let out = install_system(body(identity), &plan(true));
            assert_eq!(
                rawjson::get(&out, "system.1.cache_control").json(),
                r#"{"type":"ephemeral","ttl":"1h"}"#,
                "{out}"
            );
            assert_eq!(rawjson::string(&out, "system.1.text"), CLI_IDENTITY);
        }
        let unmarked = body(CLI_IDENTITY).replace(r#","cache_control":{"type":"ephemeral","ttl":"1h"}"#, "");
        assert!(!rawjson::get(&install_system(unmarked, &plan(true)), "system.1.cache_control").exists());
        let default = install_system(body(SDK_CLI_IDENTITY), &plan(false));
        assert_eq!(
            rawjson::get(&default, "system.1.cache_control").json(),
            r#"{"type":"ephemeral"}"#
        );
    }

    /// A transfer that would put a 5m breakpoint before a caller's 1h one, or exceed the
    /// budget with a top-level automatic breakpoint, is skipped; the caller's other
    /// markers stay as they were.
    #[test]
    fn identity_marker_transfer_keeps_order_and_budget() {
        let plan = SystemPlan {
            strict: false,
            identity: CLI_IDENTITY,
            billing: Billing {
                signed: false,
                version: "2.1.351",
                message: "",
                entrypoint: "cli",
                workload: "",
                subagent: false,
                prev_req: "",
                prompt_id: "",
                turn_origin: "",
                turn_counters: None,
            },
            date: "2026-12-19",
            explicit: true,
        };
        let order = format!(
            r#"{{"model":"claude-sonnet-4-6","system":[{{"type":"text","text":"Be brief.","cache_control":{{"type":"ephemeral","ttl":"1h"}}}},{{"type":"text","text":"{CLI_IDENTITY}","cache_control":{{"type":"ephemeral"}}}}],"messages":[{{"role":"user","content":"hi"}}]}}"#
        );
        let out = install_system(order, &plan);
        assert!(!rawjson::get(&out, "system.1.cache_control").exists(), "{out}");
        assert_eq!(out.matches(r#""ttl":"1h""#).count(), 1, "{out}");
        let marked = r#"{"type":"text","text":"m","cache_control":{"type":"ephemeral"}}"#;
        let budget = format!(
            r#"{{"model":"claude-sonnet-4-6","cache_control":{{"type":"ephemeral"}},"system":[{{"type":"text","text":"{CLI_IDENTITY}","cache_control":{{"type":"ephemeral"}}}}],"messages":[{{"role":"user","content":[{marked},{marked},{marked}]}}]}}"#
        );
        let out = install_system(budget, &plan);
        assert!(!rawjson::get(&out, "system.1.cache_control").exists(), "{out}");
        assert!(rawjson::get(&out, "cache_control").exists());
        assert_eq!(
            out.matches(r#""cache_control":{"type":"ephemeral"}"#).count(),
            4,
            "{out}"
        );
    }

    /// A moved member whose name holds a quote would let the delete eat the member before
    /// it, so `tools` goes last.
    #[test]
    fn sdk_cli_empty_tools_appends_past_a_quoted_key() {
        let body = r#"{"system":"s","\"x":1,"b":2}"#;
        assert_eq!(
            ensure_sdk_cli_empty_tools(body.to_owned()).unwrap(),
            r#"{"system":"s","\"x":1,"b":2,"tools":[]}"#
        );
    }

    /// Go v8.1.31's `ensureClaudeSDKCLIEmptyToolsDoc` on the same bodies: a moved member
    /// is re-appended as `"key":value` and the whitespace around a deleted one is what
    /// sjson's delete leaves, so these bytes are Go's.
    #[test]
    fn sdk_cli_empty_tools_matches_go_bytes() {
        for (input, go) in [
            (
                r#"{"model":"m","system":"s","messages":[],"metadata":{}}"#,
                r#"{"model":"m","system":"s","tools":[],"messages":[],"metadata":{}}"#,
            ),
            (
                "{ \"model\" : \"m\" ,\n \"system\":\"s\" ,\n  \"messages\" : [] ,\n \"metadata\" : {}\n}",
                "{ \"model\" : \"m\" ,\n \"system\":\"s\"  \n,\"tools\":[],\"messages\":[],\"metadata\":{}}",
            ),
            (
                "{\"metadata\":{}, \"system\":\"s\"  }",
                "{ \"system\":\"s\"  ,\"tools\":[],\"metadata\":{}}",
            ),
            (
                "{\"a\":1,\"system\":\"s\",\"b\":2 ,\t\"c\":3   }",
                "{\"a\":1,\"system\":\"s\"    ,\"tools\":[],\"b\":2,\"c\":3}",
            ),
            (
                "  {\"system\":\"s\",\"b\":2}  \n",
                "{\"system\":\"s\",\"tools\":[],\"b\":2}",
            ),
        ] {
            assert_eq!(ensure_sdk_cli_empty_tools(input.to_owned()).unwrap(), go, "{input:?}");
        }
    }

    /// Go's reorder runs up to `MAX_MOVED_MEMBERS` moved members; past that, a body the
    /// Messages API would refuse anyway gets `tools` last in one pass.
    #[test]
    fn sdk_cli_empty_tools_bounds_the_reorder() {
        let body = |n: usize| {
            let rest: String = (0..n).map(|i| format!(r#","k{i}":{i}"#)).collect();
            format!(r#"{{"model":"m","system":"s"{rest}}}"#)
        };
        let reordered = ensure_sdk_cli_empty_tools(body(MAX_MOVED_MEMBERS)).unwrap();
        assert!(
            reordered.starts_with(r#"{"model":"m","system":"s","tools":[],"k0":0,"#),
            "{reordered}"
        );
        let last = ensure_sdk_cli_empty_tools(body(MAX_MOVED_MEMBERS + 1)).unwrap();
        assert_eq!(last, body(MAX_MOVED_MEMBERS + 1).replace("}", r#","tools":[]}"#));
    }

    #[test]
    fn billing_header_matches_go_capture() {
        let b = Billing {
            signed: true,
            version: "2.1.280",
            message: "Local question",
            entrypoint: "cli",
            workload: "",
            subagent: false,
            prev_req: "",
            prompt_id: "83ec619f-ab81-4d70-9c67-44c3865291b9",
            turn_origin: "human",
            turn_counters: None,
        };
        assert_eq!(
            billing_header(&b),
            "x-anthropic-billing-header: cc_version=2.1.280.b43; cc_entrypoint=cli; cch=00000; cc_prompt_id=83ec619f-ab81-4d70-9c67-44c3865291b9; cc_turn_origin=human;"
        );
        // 704d76b3: first-party upstreams also get the prompt and turn counters, SDK
        // entrypoints an sdk turn origin; neither appears unsigned.
        let counted = Billing {
            version: "2.1.351",
            prev_req: "req_011CabcDEF",
            turn_origin: turn_origin("sdk-cli"),
            turn_counters: Some((2, 3)),
            ..b
        };
        assert_eq!(
            billing_header(&counted),
            "x-anthropic-billing-header: cc_version=2.1.351.1e0; cc_entrypoint=cli; cch=00000; cc_prev_req=req_011CabcDEF; cc_prompt_id=83ec619f-ab81-4d70-9c67-44c3865291b9; cc_turn_origin=sdk; cc_prompt_index=2; cc_turn_index=3;"
        );
        assert_eq!(
            billing_header(&Billing {
                signed: false,
                ..counted
            }),
            "x-anthropic-billing-header: cc_version=2.1.351.1e0; cc_entrypoint=cli;"
        );
        let text = billing_header(&counted);
        assert_eq!(billing_tag(&text, "cc_entrypoint"), "cli");
        assert_eq!(billing_tag(&text, "cc_turn_index"), "3");
        assert_eq!(billing_tag(&text, "turn_index"), "");
        assert_eq!(billing_tag("cc_entrypoint=cli;", "cc_entrypoint"), "");
    }

    #[test]
    fn cache_control_walk_reads_each_block_in_go_order() {
        // Evaluation order is tools, system, messages; the 1h marker on tools comes
        // first and stays, the system marker is 5m, so the later 1h message marker loses
        // its ttl. Text that mentions cache_control and a string content are not blocks.
        let body = r#"{"messages":[{"role":"user","content":"cache_control"},{"role":"user","content":[{"type":"text","text":"\"cache_control\":{}"},{"type":"text","text":"b","cache_control":{"type":"ephemeral","ttl":"1h"}}]}],"system":[{"type":"text","text":"s","cache_control":{"type":"ephemeral"}}],"tools":[{"name":"t","cache_control":{"type":"ephemeral","ttl":"1h"}}]}"#;
        assert_eq!(count_cache_controls(body), 3);
        assert!(signals::has_1h_ttl(body));
        assert_eq!(
            normalize_ttl(body.to_owned()),
            body.replace(
                r#""text":"b","cache_control":{"type":"ephemeral","ttl":"1h"}"#,
                r#""text":"b","cache_control":{"type":"ephemeral"}"#
            )
        );
        assert_eq!(strip_ttl(body.to_owned()).matches(r#""ttl""#).count(), 0);
        let upgraded = upgrade_ttl(body.to_owned(), "1h");
        assert!(
            upgraded
                .contains(r#""system":[{"type":"text","text":"s","cache_control":{"type":"ephemeral","ttl":"1h"}}]"#)
        );
        assert_eq!(upgraded.matches(r#""ttl":"1h""#).count(), 3);
        let paths: Vec<String> = signals::blocks(body).into_iter().map(|(p, _)| p).collect();
        assert_eq!(
            paths,
            ["tools.0", "system.0", "messages.1.content.0", "messages.1.content.1"]
        );
    }

    #[test]
    fn sensitive_words_split_first_rune() {
        let m = SensitiveWords::new(&["Proxy".into(), "x".into(), "proxy api".into()]).unwrap();
        assert_eq!(
            m.apply("my PROXY API and proxy"),
            "my P\u{200B}ROXY API and p\u{200B}roxy"
        );
    }
}
