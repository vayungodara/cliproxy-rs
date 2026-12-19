//! CLIProxyAPI v8.1 settings that load but do nothing yet. The schema accepts every
//! v8.1.31 key so a Go v8.1 config loads; the keys listed here have no ported
//! behaviour, and loading a config that sets one logs a warning naming it
//! (docs/CONFIGURATION.md lists them with their Go commits).
use serde_yaml_ng::Value;
use std::collections::BTreeSet;

/// Canonical v8 paths. `*` matches any mapping key (an api-keys family or a channel);
/// `[]` after a segment walks the items of its list.
const PATHS: &[&str] = &[
    "server.server-id",
    "server.shutdown-timeout",
    "server.kv-store",
    "server.response-compression",
    "routing.session-affinity-rebind-on-models",
    "routing.cooldown.status-code",
    "requests.payload.replace",
    "multimedia.codex-video",
    "client.codex.extra-user-agents",
    "client.claude.show-codex-commentary",
    "oauth.model-alias.*[].openapi",
    "oauth.settings.*[].openapi",
    "oauth.providers.claude.oauth-include-create-api-key",
    "oauth.providers.antigravity.refresh-mode",
    "oauth.providers.antigravity.refresh-lead",
    "oauth.providers.antigravity.gzip-request-min-bytes",
    "oauth.providers.antigravity.preserve-stream-usage-metadata",
    "oauth.providers.antigravity.user-agent-platform",
    "oauth.providers.antigravity.strict-hub-envelope",
    "oauth.providers.antigravity.sensitive-words-replace",
    "oauth.providers.antigravity.sensitive-patterns-replace",
    "oauth.providers.antigravity.connection-pool.reuse-within-turn",
    "oauth.providers.antigravity.connection-pool.share-with-probes",
    "oauth.providers.antigravity.tos-pause-window",
    "oauth.providers.antigravity.aicode-endpoint-mode",
    "oauth.providers.antigravity.skip-refresh-on-tos-violation",
    "oauth.providers.devin.model-level-cooling",
    "oauth.providers.devin.sensitive-words-replace",
    "oauth.providers.devin.sensitive-patterns-replace",
    "oauth.providers.google-ultra",
    "upstream.codex.upstream-request-compression",
    "upstream.codex.upstream-request-compression-min-bytes",
    "upstream.codex.websocket-compression",
    "upstream.claude.server-side-fallback",
    "upstream.claude.upstream-request-compression",
    "upstream.claude.cloak",
    "upstream.claude.header-defaults.native-entrypoints",
    "upstream.meta",
    "api-keys.*[].connection-pool",
    "api-keys.*[].keys[].connection-pool",
    "api-keys.*[].models[].thinking.modes",
    "api-keys.*[].keys[].models[].thinking.modes",
    "api-keys.gemini[].allow-vertex-signatures",
    "api-keys.gemini[].keys[].allow-vertex-signatures",
    "api-keys.interactions[].allow-vertex-signatures",
    "api-keys.interactions[].keys[].allow-vertex-signatures",
    "api-keys.vertex[].stream-function-call-arguments",
    "api-keys.vertex[].keys[].stream-function-call-arguments",
    "api-keys.vertex[].models[].openapi",
    "api-keys.vertex[].keys[].models[].openapi",
    "api-keys.vertex[].keys[].openapi",
    "api-keys.vertex[].keys[].openapi-location",
    "api-keys.codex[].disable-image-generation",
    "api-keys.codex[].keys[].disable-image-generation",
    "api-keys.codex[].keys[].http-to-websockets",
    "api-keys.xai[].keys[].http-to-websockets",
    "api-keys.meta[].keys[].http-to-websockets",
    "api-keys.claude[].keys[].cloak.sensitive-words-replace",
    "api-keys.claude[].keys[].cloak.sensitive-patterns-replace",
    "api-keys.claude[].keys[].cloak.entrypoint",
    "api-keys.claude[].keys[].cloak.system-prompt-prefix",
    "api-keys.claude[].keys[].cloak.system-prompt-prefix-file",
    "api-keys.claude[].keys[].cloak.cache-ttl",
    "api-keys.claude[].keys[].cloak.caller-system-as-reminder",
];

/// The listed settings `doc` (a canonical v8 document) sets to a non-null value, as
/// paths with `*` replaced by the key found, such as `api-keys.codex[].connection-pool`.
pub(super) fn present(doc: &Value) -> BTreeSet<String> {
    fn walk(node: &Value, steps: &[&str], path: String, out: &mut BTreeSet<String>) {
        let Some((step, rest)) = steps.split_first() else {
            if !node.is_null() {
                out.insert(path);
            }
            return;
        };
        let (name, list) = match step.strip_suffix("[]") {
            Some(name) => (name, true),
            None => (*step, false),
        };
        let Some(map) = node.as_mapping() else { return };
        for (key, child) in map {
            let Some(key) = key.as_str().filter(|k| name == "*" || k == &name) else {
                continue;
            };
            let here = if path.is_empty() {
                key.to_owned()
            } else {
                format!("{path}.{key}")
            };
            if !list {
                walk(child, rest, here, out);
                continue;
            }
            for item in child.as_sequence().into_iter().flatten() {
                walk(item, rest, format!("{here}[]"), out);
            }
        }
    }
    let mut out = BTreeSet::new();
    for path in PATHS {
        let steps: Vec<&str> = path.split('.').collect();
        walk(doc, &steps, String::new(), &mut out);
    }
    out
}
