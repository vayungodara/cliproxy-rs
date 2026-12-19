//! Anthropic-Beta assembly for the Claude Code profile (claude_executor_request.go).
//! The list is per request: model capability, body features and caller requests
//! decide which managed betas appear, in the wire order of Go v8.1.31's Claude Code
//! 2.1.351 baseline (b4e7dbd2, 704d76b3, 53e6d28d; a listed v8.1 addition over the
//! v8.0.35 target).

use cpa_core::gostr::GoStr;
use std::collections::HashSet;

use super::cloak::{canonical_model, is_fable51, is_opus55, legacy_system_reminder};
use super::signals;
use crate::rawjson;

pub(crate) const TOKEN_COUNTING: &str = "token-counting-2024-11-01";
pub(crate) const FAST_MODE: &str = "fast-mode-2026-02-01";
pub(crate) const OAUTH: &str = "oauth-2025-04-20";
pub(crate) const CLAUDE_CODE: &str = "claude-code-20250219";
const CONTEXT_1M: &str = "context-1m-2025-08-07";
const MID_CONV_SYSTEM: &str = "mid-conversation-system-2026-04-07";
const PER_TURN_CONTROL: &str = "per-turn-control-2026-07-01";
const PER_TURN_TIMING: &str = "timing-2026-09-09";
const MID_CONV_TOOL_CHANGES: &str = "mid-conversation-tool-changes-2026-07-01";
const INLINE_TOOLS: &str = "inline-tools-2026-09-15";
const MID_CONV_CLEAR_AT: &str = "mid-conversation-system-clear-at-2026-08-21";
const DANGEROUS_TOOL_USE: &str = "dangerous-tool-use-2026-09-03";
pub(crate) const ADVISOR_TOOL: &str = "advisor-tool-2026-03-01";
const ADVANCED_TOOL_USE: &str = "advanced-tool-use-2025-11-20";
const TOOL_PROVENANCE: &str = "tool-provenance-2026-10-26";
pub(crate) const EFFORT: &str = "effort-2025-11-24";
pub(crate) const SERVER_SIDE_FALLBACK: &str = "server-side-fallback-2026-06-01";
const FALLBACK_CREDIT: &str = "fallback-credit-2026-06-01";
const STRUCTURED_OUTPUTS: &str = "structured-outputs-2025-12-15";
pub(crate) const THINKING_DISPLAY_UPDATES: &str = "thinking-display-updates-2026-08-18";
const THINKING_BINDING: &str = "thinking-binding-controls-2026-08-01";
const THINKING_RESUMPTION: &str = "thinking-resumption-2026-07-17";
pub(crate) const EXTENDED_CACHE_TTL: &str = "extended-cache-ttl-2025-04-11";
const PROMPT_CACHING_EVICT: &str = "prompt-caching-evict-2026-05-12";
const CACHE_DIAGNOSIS: &str = "cache-diagnosis-2026-04-07";
const REDACT_THINKING: &str = "redact-thinking-2026-02-12";
const AFK_MODE: &str = "afk-mode-2026-01-31";
const THINKING_TOKEN_COUNT: &str = "thinking-token-count-2026-05-13";
const MESSAGE_THREADS: &str = "message-threads-2026-08-12";
const INTERLEAVED_THINKING: &str = "interleaved-thinking-2025-05-14";
const CONTEXT_MANAGEMENT: &str = "context-management-2025-06-27";
const PROMPT_CACHING_SCOPE: &str = "prompt-caching-scope-2026-01-05";

/// Sent on every Messages request, after claude-code-20250219 (redact-thinking only
/// on the `cli` entrypoint).
const CONSTANT: [&str; 4] = [
    INTERLEAVED_THINKING,
    REDACT_THINKING,
    CONTEXT_MANAGEMENT,
    PROMPT_CACHING_SCOPE,
];
const TRAILING: [&str; 3] = [SERVER_SIDE_FALLBACK, FALLBACK_CREDIT, STRUCTURED_OUTPUTS];

/// Every beta the proxy assembles or gates. Other caller betas are newer-client
/// features and pass through (#5738).
pub(crate) fn managed(beta: &str) -> bool {
    const MANAGED: [&str; 29] = [
        TOKEN_COUNTING,
        FAST_MODE,
        OAUTH,
        CLAUDE_CODE,
        CONTEXT_1M,
        MID_CONV_SYSTEM,
        PER_TURN_CONTROL,
        PER_TURN_TIMING,
        MID_CONV_TOOL_CHANGES,
        INLINE_TOOLS,
        MID_CONV_CLEAR_AT,
        DANGEROUS_TOOL_USE,
        ADVISOR_TOOL,
        ADVANCED_TOOL_USE,
        TOOL_PROVENANCE,
        EFFORT,
        SERVER_SIDE_FALLBACK,
        FALLBACK_CREDIT,
        STRUCTURED_OUTPUTS,
        THINKING_DISPLAY_UPDATES,
        THINKING_BINDING,
        THINKING_RESUMPTION,
        EXTENDED_CACHE_TTL,
        PROMPT_CACHING_EVICT,
        CACHE_DIAGNOSIS,
        REDACT_THINKING,
        AFK_MODE,
        THINKING_TOKEN_COUNT,
        MESSAGE_THREADS,
    ];
    let beta = beta.trim();
    MANAGED.contains(&beta) || CONSTANT.contains(&beta) || TRAILING.contains(&beta)
}

pub(crate) type Requested = HashSet<String>;

/// `claudeRequestedBetas`: header and body-lifted betas.
pub(crate) fn requested(incoming: &str, extra: &[String]) -> Requested {
    incoming
        .split(',')
        .chain(extra.iter().map(String::as_str))
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_owned)
        .collect()
}

fn model(body: &str) -> String {
    rawjson::string(body, "model")
}

fn sonnet55(m: &str) -> bool {
    let m = canonical_model(m);
    m == "claude-sonnet-5-5" || m.starts_with("claude-sonnet-5-5-") || m.starts_with("claude-sonnet-5-5[")
}
fn sonnet5(m: &str) -> bool {
    let m = canonical_model(m);
    !sonnet55(&m) && (m == "claude-sonnet-5" || m.starts_with("claude-sonnet-5-") || m.starts_with("claude-sonnet-5["))
}
/// `isClaudeHaiku55Model`.
fn haiku55(m: &str) -> bool {
    let m = canonical_model(m);
    ["claude-haiku-5-5", "claude-haiku-5.5"]
        .iter()
        .any(|p| m == *p || m.starts_with(&format!("{p}-")) || m.starts_with(&format!("{p}[")))
}
/// `isClaudeFable52Model`.
fn fable52(m: &str) -> bool {
    let m = canonical_model(m);
    ["claude-fable-5-2", "claude-fable-5.2"]
        .iter()
        .any(|p| m == *p || m.starts_with(&format!("{p}-")) || m.starts_with(&format!("{p}[")))
}
/// `claudeModelUsesProgressDisplay`: Claude Code 2.1.321 added Fable 5.2 and Haiku 5.5.
pub(crate) fn progress_display(m: &str) -> bool {
    is_opus55(m) || is_fable51(m) || fable52(m) || sonnet5(m) || sonnet55(m) || haiku55(m)
}
fn per_turn_effort(m: &str) -> bool {
    is_opus55(m) || canonical_model(m).starts_with("claude-fable-5-1") || fable52(m) || sonnet55(m) || haiku55(m)
}
fn per_turn_timing_model(m: &str) -> bool {
    let c = canonical_model(m);
    !haiku55(&c)
        && (per_turn_effort(&c)
            || c.starts_with("claude-mythos-5-1")
            || c.starts_with("claude-mythos-5-2")
            || c.starts_with("claude-mythos-5.2"))
}

fn include_per_turn_control(body: &str, r: &Requested) -> bool {
    r.contains(PER_TURN_CONTROL) || per_turn_effort(&model(body))
}
fn include_per_turn_timing(body: &str, r: &Requested) -> bool {
    if r.contains(PER_TURN_TIMING) {
        return true;
    }
    per_turn_timing_model(&model(body))
        && (rawjson::get(body, "output_config.timing").exists()
            || rawjson::get(body, "messages")
                .values()
                .iter()
                .any(|m| m.get("output_config.timing").exists()))
}
fn include_inline_tools(body: &str, r: &Requested) -> bool {
    r.contains(INLINE_TOOLS)
        || rawjson::get(body, "messages").values().iter().any(|m| {
            m.get("content").values().iter().any(|b| {
                b.get("type").str().trim().eq_ignore_ascii_case("tool_addition") && b.get("tool.definition").exists()
            })
        })
}
fn include_clear_at(body: &str, r: &Requested) -> bool {
    r.contains(MID_CONV_CLEAR_AT)
        || progress_display(&model(body))
        || rawjson::get(body, "messages")
            .values()
            .iter()
            .any(|m| m.get("clear_at").exists())
}

/// `claudeRequestSupportsEffort`.
pub(crate) fn supports_effort(body: &str) -> bool {
    if body.is_empty() {
        return true;
    }
    if signals::probe_or_helper(body) {
        return false;
    }
    // Haiku 5.5 is the first Haiku that Claude Code 2.1.321 sends effort for.
    let m = model(body).trim().go_lower();
    if m.contains("haiku") && !haiku55(&m) {
        return false;
    }
    rawjson::string(body, "thinking.type").trim().go_lower() != "disabled"
}

fn display_updates(body: &str) -> bool {
    let d = rawjson::get(body, "thinking.display");
    d.kind() == gjson::Kind::String && d.str().trim().go_eq_fold("updates")
}
fn display_set(body: &str) -> bool {
    let d = rawjson::get(body, "thinking.display");
    d.kind() == gjson::Kind::String && !d.str().trim().is_empty()
}
fn tool_types(body: &str) -> Vec<String> {
    rawjson::get(body, "tools")
        .items()
        .iter()
        .map(|t| t.get("type").str().trim().go_lower())
        .collect()
}
fn advanced_tool_use(body: &str) -> bool {
    let tools = rawjson::get(body, "tools");
    tools.kind() == gjson::Kind::Array
        && tools.array().iter().any(|t| {
            t.get("type").str().trim().go_lower().starts_with("tool_search_tool_")
                || t.get("defer_loading").bool()
                || t.get("input_examples").exists()
                || t.get("allowed_callers").exists()
        })
}
pub(crate) fn has_advisor_tool(body: &str) -> bool {
    tool_types(body).iter().any(|t| t.starts_with("advisor_"))
}
pub(crate) fn uses_fast_mode(body: &str, r: &Requested) -> bool {
    let speed = rawjson::get(body, "speed");
    r.contains(FAST_MODE) || (speed.kind() == gjson::Kind::String && speed.str().trim().go_eq_fold("fast"))
}

/// `claudeCodeCLIBetasForEntrypoint`, 30 slots in Claude Code 2.1.351's wire order.
/// `entrypoint` is `cli` except for confirmed passthrough, whose own entrypoint decides
/// redact-thinking (omitted for `sdk-cli`).
pub(crate) fn cli(body: &str, r: &Requested, oauth: bool, entrypoint: &str) -> String {
    let probe = signals::probe_or_helper(body);
    let quota_probe = signals::quota_probe(body);
    let m = model(body);
    let claude_code_after_scope = haiku55(&m);
    let mut b: Vec<&str> = Vec::with_capacity(24);
    if !quota_probe && !claude_code_after_scope {
        b.push(CLAUDE_CODE);
    }
    if oauth {
        b.push(OAUTH);
    }
    if r.contains(CONTEXT_1M) {
        b.push(CONTEXT_1M);
    }
    let redact = !display_set(body) && !entrypoint.trim().go_eq_fold("sdk-cli");
    b.extend(CONSTANT.iter().filter(|x| **x != REDACT_THINKING || redact));
    if !quota_probe && claude_code_after_scope {
        b.push(CLAUDE_CODE);
    }
    let legacy = legacy_system_reminder(body);
    if !legacy {
        if r.contains(MID_CONV_SYSTEM) {
            b.push(MID_CONV_SYSTEM);
        }
        if include_per_turn_control(body, r) {
            b.push(PER_TURN_CONTROL);
        }
        if include_per_turn_timing(body, r) {
            b.push(PER_TURN_TIMING);
        }
        if !sonnet5(&m) {
            b.push(MID_CONV_TOOL_CHANGES);
        }
        if include_inline_tools(body, r) {
            b.push(INLINE_TOOLS);
        }
    } else {
        if include_per_turn_control(body, r) {
            b.push(PER_TURN_CONTROL);
        }
        if include_per_turn_timing(body, r) {
            b.push(PER_TURN_TIMING);
        }
    }
    if r.contains(ADVISOR_TOOL) || has_advisor_tool(body) {
        b.push(ADVISOR_TOOL);
    }
    if !probe || r.contains(TOOL_PROVENANCE) {
        b.push(TOOL_PROVENANCE);
    }
    if !quota_probe || r.contains(THINKING_TOKEN_COUNT) {
        b.push(THINKING_TOKEN_COUNT);
    }
    if r.contains(ADVANCED_TOOL_USE) || advanced_tool_use(body) {
        b.push(ADVANCED_TOOL_USE);
    }
    if !legacy && include_clear_at(body, r) {
        b.push(MID_CONV_CLEAR_AT);
    }
    if supports_effort(body) {
        b.push(EFFORT);
    }
    if r.contains(DANGEROUS_TOOL_USE) || rawjson::get(body, "safeguards").exists() {
        b.push(DANGEROUS_TOOL_USE);
    }
    let fallbacks = rawjson::get(body, "fallbacks").exists();
    if !probe && (r.contains(SERVER_SIDE_FALLBACK) || fallbacks) {
        b.push(SERVER_SIDE_FALLBACK);
    }
    if r.contains(FALLBACK_CREDIT) || rawjson::get(body, "fallback_credit_token").exists() || (oauth && fallbacks) {
        b.push(FALLBACK_CREDIT);
    }
    if r.contains(STRUCTURED_OUTPUTS) {
        b.push(STRUCTURED_OUTPUTS);
    }
    let thinking = rawjson::string(body, "thinking.type");
    if r.contains(THINKING_BINDING)
        || rawjson::get(body, "thinking.block_binding").exists()
        || (!probe && progress_display(&m) && thinking != "disabled")
    {
        b.push(THINKING_BINDING);
    }
    if !probe && thinking != "disabled" && (r.contains(THINKING_DISPLAY_UPDATES) || display_updates(body)) {
        b.push(THINKING_DISPLAY_UPDATES);
    }
    if r.contains(THINKING_RESUMPTION) {
        b.push(THINKING_RESUMPTION);
    }
    if uses_fast_mode(body, r) {
        b.push(FAST_MODE);
    }
    if r.contains(AFK_MODE) {
        b.push(AFK_MODE);
    }
    if !probe
        && ((oauth && !signals::subagent(&Default::default(), body))
            || r.contains(EXTENDED_CACHE_TTL)
            || signals::has_1h_ttl(body))
    {
        b.push(EXTENDED_CACHE_TTL);
    }
    if r.contains(PROMPT_CACHING_EVICT) || body.contains("\"evict_on_complete\"") {
        b.push(PROMPT_CACHING_EVICT);
    }
    if rawjson::get(body, "diagnostics").kind() == gjson::Kind::Object {
        b.push(CACHE_DIAGNOSIS);
    }
    if r.contains(MESSAGE_THREADS) || rawjson::get(body, "thread").kind() == gjson::Kind::Object {
        b.push(MESSAGE_THREADS);
    }
    b.join(",")
}

/// count_tokens profile: claude-code, OAuth when applicable, then the fixed trio.
pub(crate) fn count_tokens(oauth: bool) -> String {
    let mut b = vec![CLAUDE_CODE];
    if oauth {
        b.push(OAUTH);
    }
    b.extend([
        "interleaved-thinking-2025-05-14",
        "context-management-2025-06-27",
        TOKEN_COUNTING,
    ]);
    b.join(",")
}

fn dedup(betas: &str, skip: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    betas
        .split(',')
        .map(str::trim)
        .filter(|b| !b.is_empty() && *b != skip && seen.insert(b.to_string()))
        .map(str::to_owned)
        .collect()
}

fn insert_oauth(parts: &mut Vec<String>) {
    if !parts.iter().any(|p| p == OAUTH) {
        let at = usize::from(parts.first().is_some_and(|p| p == CLAUDE_CODE));
        parts.insert(at, OAUTH.into());
    }
}

/// `withClaudeCountTokensOAuthBeta`.
pub(crate) fn with_count_oauth(betas: &str) -> String {
    let mut parts = dedup(betas, "");
    insert_oauth(&mut parts);
    parts.join(",")
}

/// `withClaudeOAuthCredentialBetas`: the selected OAuth account must be described
/// even when a native caller did not know CPA would pick one.
pub(crate) fn with_oauth_credential(betas: &str, extended_ttl: bool) -> String {
    let mut parts = dedup(betas, "");
    let had_ttl = parts.iter().any(|p| p == EXTENDED_CACHE_TTL);
    insert_oauth(&mut parts);
    if extended_ttl && !had_ttl {
        parts.push(EXTENDED_CACHE_TTL.into());
    }
    parts.join(",")
}

/// `claudePassthroughFirstPartyBetas`: first-party betas genuine Claude Code drops when
/// `ANTHROPIC_BASE_URL` is not api.anthropic.com. A confirmed passthrough sent there gets
/// those of its measured baseline back (704d76b3).
const PASSTHROUGH_FIRST_PARTY: [&str; 5] = [
    PROMPT_CACHING_SCOPE,
    TOOL_PROVENANCE,
    MID_CONV_CLEAR_AT,
    THINKING_BINDING,
    CACHE_DIAGNOSIS,
];

/// `claudeFirstPartyBetaCanonicalOrder`: the relative wire order of every known beta.
const CANONICAL_ORDER: [&str; 31] = [
    CLAUDE_CODE,
    OAUTH,
    CONTEXT_1M,
    INTERLEAVED_THINKING,
    REDACT_THINKING,
    CONTEXT_MANAGEMENT,
    PROMPT_CACHING_SCOPE,
    MID_CONV_SYSTEM,
    PER_TURN_CONTROL,
    PER_TURN_TIMING,
    MID_CONV_TOOL_CHANGES,
    INLINE_TOOLS,
    ADVISOR_TOOL,
    TOOL_PROVENANCE,
    THINKING_TOKEN_COUNT,
    ADVANCED_TOOL_USE,
    MID_CONV_CLEAR_AT,
    EFFORT,
    DANGEROUS_TOOL_USE,
    SERVER_SIDE_FALLBACK,
    FALLBACK_CREDIT,
    STRUCTURED_OUTPUTS,
    THINKING_BINDING,
    THINKING_DISPLAY_UPDATES,
    THINKING_RESUMPTION,
    FAST_MODE,
    AFK_MODE,
    EXTENDED_CACHE_TTL,
    PROMPT_CACHING_EVICT,
    CACHE_DIAGNOSIS,
    MESSAGE_THREADS,
];

/// `mergeClaudePassthroughFirstPartyBetas`: the caller's betas kept in their order,
/// with each missing first-party beta of `baseline` (and extended-cache-ttl when
/// `extended_ttl`) inserted after the nearest earlier known beta the caller sent, else
/// before the nearest later one, else at the end.
pub(crate) fn merge_passthrough_first_party(incoming: &str, baseline: &str, extended_ttl: bool) -> String {
    let mut parts = dedup(incoming, "");
    let baseline: Vec<&str> = baseline.split(',').map(str::trim).filter(|b| !b.is_empty()).collect();
    for (i, beta) in baseline.iter().enumerate() {
        let allowed = PASSTHROUGH_FIRST_PARTY.contains(beta) || (extended_ttl && *beta == EXTENDED_CACHE_TTL);
        if !allowed || parts.iter().any(|p| p == beta) {
            continue;
        }
        let (order, anchor): (&[&str], usize) = match CANONICAL_ORDER.iter().position(|k| k == beta) {
            Some(at) => (&CANONICAL_ORDER, at),
            None => (&baseline, i),
        };
        let find = |target: &str| parts.iter().position(|p| p == target);
        let at = order[..anchor]
            .iter()
            .rev()
            .find_map(|k| find(k).map(|pos| pos + 1))
            .or_else(|| order[anchor + 1..].iter().find_map(|k| find(k)))
            .unwrap_or(parts.len());
        parts.insert(at, (*beta).to_owned());
    }
    parts.join(",")
}

/// `withoutClaudeBeta`.
pub(crate) fn without(betas: &str, remove: &str) -> String {
    betas
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != remove)
        .collect::<Vec<_>>()
        .join(",")
}

/// `withClaudeExtendedCacheTTLBeta`.
pub(crate) fn with_extended_ttl(betas: &str) -> String {
    let mut parts = dedup(betas, "");
    if !parts.iter().any(|p| p == EXTENDED_CACHE_TTL) {
        parts.push(EXTENDED_CACHE_TTL.into());
    }
    parts.join(",")
}

/// `withClaudeAdvisorToolBeta`: advisor goes before the first beta that follows it
/// on the native wire.
pub(crate) fn with_advisor(betas: &str) -> String {
    if betas.trim().is_empty() {
        return ADVISOR_TOOL.into();
    }
    let mut parts = dedup(betas, ADVISOR_TOOL);
    let boundary = [
        ADVANCED_TOOL_USE,
        EFFORT,
        SERVER_SIDE_FALLBACK,
        FALLBACK_CREDIT,
        STRUCTURED_OUTPUTS,
        FAST_MODE,
        AFK_MODE,
        EXTENDED_CACHE_TTL,
        CACHE_DIAGNOSIS,
    ];
    let at = parts
        .iter()
        .position(|p| boundary.contains(&p.as_str()))
        .unwrap_or(parts.len());
    parts.insert(at, ADVISOR_TOOL.into());
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Go claude_executor_cli_2321_test.go at v8.1.31: native Claude Code 2.1.321
    /// captures for an interactive cli main-thread turn, with tool-provenance in its
    /// 2.1.351 slot (OAuth, auto-mode session, hence afk-mode).
    const MAIN_2321: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,\
context-management-2025-06-27,prompt-caching-scope-2026-01-05,per-turn-control-2026-07-01,\
mid-conversation-tool-changes-2026-07-01,inline-tools-2026-09-15,advisor-tool-2026-03-01,\
tool-provenance-2026-10-26,thinking-token-count-2026-05-13,advanced-tool-use-2025-11-20,mid-conversation-system-clear-at-2026-08-21,\
effort-2025-11-24,dangerous-tool-use-2026-09-03,thinking-binding-controls-2026-08-01,\
thinking-display-updates-2026-08-18,afk-mode-2026-01-31,extended-cache-ttl-2025-04-11,\
cache-diagnosis-2026-04-07,message-threads-2026-08-12";

    fn main_2321_body(model: &str, display: &str) -> String {
        format!(
            r#"{{"model":"{model}","max_tokens":128000,"messages":[{{"role":"user","content":[{{"type":"text","text":"say ok"}}]}},{{"role":"system","content":[{{"type":"text","text":"tools changed"}},{{"type":"tool_addition","tool":{{"type":"tool_definition","definition":{{"name":"mcp__docs__guide","input_schema":{{"type":"object"}}}}}}}}]}}],"system":[{{"type":"text","text":"You are Claude Code, Anthropic's official CLI for Claude."}},{{"type":"text","text":"prompt","cache_control":{{"type":"ephemeral","ttl":"1h","scope":"global"}}}}],"tools":[{{"name":"Read","input_schema":{{"type":"object"}}}},{{"name":"DeferredToolPlaceholder","input_schema":{{"type":"object"}},"defer_loading":true}},{{"type":"advisor_20260301","name":"advisor","model":"claude-opus-5-5","defer_loading":true}}],"thinking":{{"type":"adaptive","display":"{display}"}},"context_management":{{"edits":[{{"type":"clear_thinking_20251015","keep":"all"}}]}},"safeguards":{{"type":"dangerous_tool_use"}},"output_config":{{"effort":"medium"}},"thread":{{"type":"create"}},"diagnostics":{{"previous_message_id":null}},"metadata":{{"user_id":"user"}},"stream":true}}"#
        )
    }

    #[test]
    fn cli_matches_claude_code_2321_captures() {
        let haiku55 = MAIN_2321.replacen(
            "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,",
            "oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,claude-code-20250219,",
            1,
        );
        let sdk_cli = without(MAIN_2321, THINKING_DISPLAY_UPDATES);
        let cases = [
            (main_2321_body("claude-fable-5-2", "updates"), MAIN_2321.to_owned()),
            (main_2321_body("claude-fable-5-1", "updates"), MAIN_2321.to_owned()),
            (main_2321_body("claude-opus-5-5", "updates"), MAIN_2321.to_owned()),
            (main_2321_body("claude-sonnet-5-5", "updates"), MAIN_2321.to_owned()),
            (main_2321_body("claude-haiku-5-5", "updates"), haiku55),
            (main_2321_body("claude-fable-5-2", "omitted"), sdk_cli),
            (
                r#"{"model":"claude-haiku-4-5-20251001","max_tokens":1,"messages":[{"role":"user","content":"quota"}],"metadata":{"user_id":"user"}}"#.to_owned(),
                "oauth-2025-04-20,interleaved-thinking-2025-05-14,redact-thinking-2026-02-12,context-management-2025-06-27,prompt-caching-scope-2026-01-05".to_owned(),
            ),
        ];
        for (body, native) in cases {
            assert_eq!(cli(&body, &requested(&native, &[]), true, "cli"), native, "{body}");
            // Without caller betas the list is the same minus afk-mode, which only
            // auto-mode sessions send.
            assert_eq!(
                cli(&body, &Requested::new(), true, "cli"),
                without(&native, AFK_MODE),
                "{body}"
            );
        }
        // The sdk-cli entrypoint omits redact-thinking.
        let plain = r#"{"model":"claude-opus-5-5","thinking":{"type":"disabled"}}"#;
        assert!(cli(plain, &Requested::new(), false, "cli").contains(REDACT_THINKING));
        assert!(!cli(plain, &Requested::new(), false, "sdk-cli").contains(REDACT_THINKING));
    }

    #[test]
    fn per_turn_timing_follows_the_2321_catalog() {
        for (model, want) in [
            ("claude-fable-5-2", true),
            ("claude-fable-5-2[1m]", true),
            ("claude-fable-5-1", true),
            ("claude-opus-5-5", true),
            ("claude-sonnet-5-5", true),
            ("claude-mythos-5-2", true),
            ("claude-haiku-5-5", false),
            ("claude-fable-5", false),
        ] {
            let body = format!(r#"{{"model":"{model}","output_config":{{"timing":{{"type":"enabled"}}}}}}"#);
            assert_eq!(include_per_turn_timing(&body, &Requested::new()), want, "{model}");
        }
    }

    /// Go TestMergeClaudePassthroughFirstPartyBetas* shapes: missing first-party betas
    /// land at their canonical slot among the caller's, unknown caller betas stay put.
    #[test]
    fn passthrough_merge_places_first_party_betas_in_wire_order() {
        let baseline = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,tool-provenance-2026-10-26,thinking-token-count-2026-05-13,effort-2025-11-24,extended-cache-ttl-2025-04-11,cache-diagnosis-2026-04-07";
        assert_eq!(
            merge_passthrough_first_party(
                "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,thinking-token-count-2026-05-13,effort-2025-11-24,future-beta-2027-01-01",
                baseline,
                true
            ),
            "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,tool-provenance-2026-10-26,thinking-token-count-2026-05-13,effort-2025-11-24,extended-cache-ttl-2025-04-11,cache-diagnosis-2026-04-07,future-beta-2027-01-01"
        );
        // Without the TTL allowance, extended-cache-ttl is not restored. Betas the caller
        // already sent are not moved, and each insert anchors on the nearest earlier
        // canonical beta present: cache-diagnosis follows effort.
        assert_eq!(
            merge_passthrough_first_party("effort-2025-11-24,claude-code-20250219", baseline, false),
            "effort-2025-11-24,cache-diagnosis-2026-04-07,claude-code-20250219,prompt-caching-scope-2026-01-05,tool-provenance-2026-10-26"
        );
    }

    #[test]
    fn harness_profiles_match_go_captures() {
        let body = r#"{"model":"claude-sonnet-4-6","diagnostics":{"previous_message_id":null}}"#;
        assert_eq!(
            cli(body, &Requested::new(), true, "cli"),
            "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,redact-thinking-2026-02-12,context-management-2025-06-27,prompt-caching-scope-2026-01-05,tool-provenance-2026-10-26,thinking-token-count-2026-05-13,effort-2025-11-24,extended-cache-ttl-2025-04-11,cache-diagnosis-2026-04-07"
        );
        assert_eq!(
            count_tokens(true),
            "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,token-counting-2024-11-01"
        );
        assert_eq!(
            with_oauth_credential("claude-code-20250219,interleaved-thinking-2025-05-14", true),
            "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,extended-cache-ttl-2025-04-11"
        );
        assert_eq!(
            with_advisor("a,effort-2025-11-24,b"),
            "a,advisor-tool-2026-03-01,effort-2025-11-24,b"
        );
    }
}
