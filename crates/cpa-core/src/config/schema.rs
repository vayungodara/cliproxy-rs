//! Field shapes generated from Go structs at v8.1.31 (4bcc50d0), a superset of the
//! v8.0.35 target's, so a v8.1 config loads; [`super::unsupported`] lists the v8.1 keys
//! without behaviour. Runtime defaults and provider sanitizers are separate; this does
//! not claim to replace those normalizers.
use crate::gostr::GoStr;
use anyhow::{Context, bail};
use serde_json::Value as Schema;
use serde_yaml_ng::Value;
use std::sync::LazyLock;

static SCHEMA: LazyLock<Schema> =
    LazyLock::new(|| serde_json::from_str(include_str!("schema.json")).expect("generated schema"));

pub fn validate(value: &Value, reject_unknown: bool) -> anyhow::Result<()> {
    walk(value, &SCHEMA, "config", reject_unknown)
}

/// yaml.v3's YAML 1.1 compatibility for typed bool fields: these strings (plain,
/// quoted or `!!str`) decode into a Go `bool`. String fields keep them verbatim, and
/// other spellings (`yEs`, a quoted `"true"`, `1`) are type errors.
pub fn go_bool(text: &str) -> Option<bool> {
    match text {
        "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => Some(true),
        "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => Some(false),
        _ => None,
    }
}

/// The child schema of a mapping entry: the map's value schema or the named field.
fn child<'a>(schema: &'a Schema, key: &Value) -> Option<&'a Schema> {
    schema.get("map").or_else(|| schema.get("fields")?.get(key.as_str()?))
}

/// yaml.v3 decoding a number into a Go `int`: integers as they are, floats truncated
/// toward zero when they fit (`decode.go`, reflect.Int). Strings are not numbers.
///
/// Known difference: yaml.v3 only checks `f <= MaxInt64`, so on amd64 floats at or
/// beyond the range (2^63, -1e20, `-.inf`) decode to MinInt64 through the platform's
/// float-to-int conversion. That result is platform-dependent, so these are rejected
/// here instead of copied.
pub fn go_int(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.is_finite() && *f >= i64::MIN as f64 && *f < i64::MAX as f64)
            .map(|f| f.trunc() as i64)
    })
}

/// `plugins.configs`: Go keeps each entry's raw YAML (`PluginInstanceConfig.Raw`) and
/// decodes only `enabled` and `priority` from it, so its scalars are never rewritten.
fn is_raw_entries(schema: &Schema) -> bool {
    static RAW: LazyLock<&'static Schema> = LazyLock::new(|| {
        SCHEMA
            .pointer("/fields/plugins/fields/configs")
            .expect("generated schema has plugins.configs")
    });
    std::ptr::eq(schema, *RAW)
}

/// Rewrites scalars of a canonical v8 document the way yaml.v3 decodes them into the
/// Go config: YAML 1.1 bool spellings in typed bool fields become booleans, floats in
/// int fields are truncated. Plugin entries keep their raw scalars ([`is_raw_entries`]).
pub fn coerce_typed_scalars(value: &mut Value) {
    fn walk(value: &mut Value, schema: &Schema) {
        let schema = schema.get("optional").unwrap_or(schema);
        match schema.as_str() {
            Some("bool") => {
                if let Some(b) = value.as_str().and_then(go_bool) {
                    *value = Value::Bool(b);
                }
                return;
            }
            Some("image-mode") => {
                if let Ok(mode) = image_mode(value) {
                    *value = mode;
                }
                return;
            }
            Some("int" | "port") => {
                if value.as_i64().is_none()
                    && let Some(n) = go_int(value)
                {
                    *value = Value::from(n);
                }
                return;
            }
            Some(_) => return,
            None => {}
        }
        match value {
            Value::Mapping(map) => {
                for (key, item) in map.iter_mut() {
                    if let Some(field) = child(schema, key).filter(|f| !is_raw_entries(f)) {
                        walk(item, field);
                    }
                }
            }
            Value::Sequence(items) => {
                if let Some(inner) = schema.get("list") {
                    items.iter_mut().for_each(|item| walk(item, inner));
                }
            }
            _ => {}
        }
    }
    walk(value, &SCHEMA);
}

/// Whether the v8 path `keys` (a field or map key, or `None` for a list item, per step)
/// is a Go `string`, which yaml.v3 decodes any plain scalar into as its text.
pub(super) fn is_string(keys: &[Option<&str>]) -> bool {
    kind_at(keys) == Some("string")
}

/// Whether the v8 path `keys` is a `disable-image-generation` mode, whose Go parser
/// reads the scalar's source text ([`super::binary::check_image_modes`]).
pub(super) fn is_image_mode(keys: &[Option<&str>]) -> bool {
    kind_at(keys) == Some("image-mode")
}

/// The leaf kind at the v8 path `keys`, such as `string`.
fn kind_at(keys: &[Option<&str>]) -> Option<&'static str> {
    let mut schema = &*SCHEMA;
    for key in keys {
        schema = schema.get("optional").unwrap_or(schema);
        let next = match key {
            None => schema.get("list"),
            Some(key) => schema.get("map").or_else(|| schema.get("fields")?.get(*key)),
        };
        schema = next?;
    }
    schema.get("optional").unwrap_or(schema).as_str()
}

pub(super) fn is_struct(path: &str) -> bool {
    let mut schema = &*SCHEMA;
    for part in path.split('.') {
        let Some(next) = schema.get("fields").and_then(|f| f.get(part)) else {
            return false;
        };
        schema = next;
    }
    schema.get("fields").is_some()
}

fn walk(value: &Value, schema: &Schema, path: &str, strict: bool) -> anyhow::Result<()> {
    if value.is_null() {
        // Routing is shared with the legacy layout, and `models` is no v8 path parent:
        // Go decodes null into their zero structs. yaml.v3 skips the web search result
        // cache's own unmarshaler for null, which leaves its zero config.
        // yaml.v3 decodes a null `RequestScopedErrorRule` list item (on an API key or
        // group, or in an `oauth.request-scoped-errors` channel) into a zero rule, which
        // the sanitizers drop: `[null]` is an empty override.
        let null_rule = path.ends_with(']') && schema.pointer("/fields/match-regexr").is_some();
        if schema.get("fields").is_some()
            && !null_rule
            && !matches!(
                path,
                "config.routing" | "config.models" | "config.client.codex.web-search-result-cache"
            )
        {
            bail!("{path} must be a mapping");
        }
        if schema.get("list").is_some() && path.starts_with("config.api-keys.") && !path.contains('[') {
            bail!("{path} must be a list");
        }
        return Ok(());
    }
    if let Some(kind) = schema.as_str() {
        if kind == "image-mode" {
            return image_mode(value).map(drop).map_err(anyhow::Error::msg);
        }
        let valid = match kind {
            "opaque" => true,
            // yaml.v3 decodes numeric/bool scalar spellings into Go string fields.
            "string" => value.is_string() || value.is_number() || value.is_bool(),
            "bool" => value.is_bool() || value.as_str().and_then(go_bool).is_some(),
            "int" => go_int(value).is_some(),
            "port" => go_int(value).is_some(), // Config bounds listener ports separately.
            "float" => value.as_f64().is_some(),
            "version" => value.as_i64() == Some(8),
            // yaml.v3 decodes a time.Duration from a string through time.ParseDuration
            // and rejects integers.
            "duration" => value
                .as_str()
                .is_some_and(|s| super::validate::parse_duration(s).is_some()),
            _ => false,
        };
        if !valid {
            bail!("{path} has an invalid type");
        }
        return Ok(());
    }
    if let Some(inner) = schema.get("optional") {
        return walk(value, inner, path, strict);
    }
    if let Some(inner) = schema.get("list") {
        for (i, item) in value
            .as_sequence()
            .with_context(|| format!("{path} must be a list"))?
            .iter()
            .enumerate()
        {
            walk(item, inner, &format!("{path}[{i}]"), strict)?;
        }
        return Ok(());
    }
    let map = value
        .as_mapping()
        .with_context(|| format!("{path} must be a mapping"))?;
    let group = path.starts_with("config.api-keys.")
        && path.ends_with(']')
        && schema.get("fields").and_then(|s| s.get("keys")).is_some();
    if group && map.get("keys").and_then(Value::as_sequence).is_none() {
        bail!("{path}.keys must be a list");
    }
    let native_group = group && !path.starts_with("config.api-keys.openai-compatibility[");
    let native_key = path.starts_with("config.api-keys.")
        && !path.starts_with("config.api-keys.openai-compatibility[")
        && path.contains("].keys[")
        && path.matches('[').count() == 2
        && path.ends_with(']');
    for (key, value) in map {
        let key = key.as_str().context("config keys must be strings")?;
        if native_key && key == "base-url" {
            bail!("{path}: base-url belongs to the group");
        }
        if let Some(inner) = schema.get("map") {
            // A null plugin entry is a configured, disabled plugin (Go's custom
            // unmarshaler starts from the zero config).
            if value.is_null() && is_raw_entries(schema) {
                continue;
            }
            // Other keys of a plugin entry are the plugin's own settings.
            walk(
                value,
                inner,
                &format!("{path}.{key}"),
                strict && !is_raw_entries(schema),
            )?;
        } else if let Some(inner) = schema.get("fields").and_then(|f| f.get(key)) {
            walk(value, inner, &format!("{path}.{key}"), strict)?;
        } else if strict || native_group {
            bail!("unknown setting {path}.{key}");
        }
    }
    Ok(())
}

/// Go's `commentUnknownV8Sections`: removes keys that are not fields of the struct at
/// their position and returns them as `(dotted path, value)`. Only struct mappings
/// are walked; lists, user maps and `api-keys` keep their content (strict validation
/// rejects unknown fields there instead).
pub(super) fn archive_unknown(value: &mut Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    walk_unknown(value, &SCHEMA, "", &mut out);
    out
}

fn walk_unknown(value: &mut Value, schema: &Schema, path: &str, out: &mut Vec<(String, Value)>) {
    let (Some(map), Some(fields)) = (value.as_mapping_mut(), schema.get("fields")) else {
        return;
    };
    let unknown: Vec<Value> = map
        .keys()
        .filter(|k| k.as_str().is_none_or(|k| fields.get(k).is_none()))
        .cloned()
        .collect();
    for key in unknown {
        let name = key.as_str().map(str::to_owned).unwrap_or_else(|| format!("{key:?}"));
        let section = if path.is_empty() {
            name
        } else {
            format!("{path}.{name}")
        };
        if let Some(v) = map.remove(&key) {
            out.push((section, v));
        }
    }
    for (key, child) in map.iter_mut() {
        let Some(name) = key.as_str() else { continue };
        if path.is_empty() && name == "api-keys" {
            continue;
        }
        let inner = &fields[name];
        let inner = inner.get("optional").unwrap_or(inner);
        let child_path = if path.is_empty() {
            name.to_owned()
        } else {
            format!("{path}.{name}")
        };
        walk_unknown(child, inner, &child_path, out);
    }
}

/// Go's saver writes the typed value of the written keys: a null on a non-pointer
/// scalar keeps the value Go pre-set before decoding (see [`null_default`]) and a
/// number or bool in a string field becomes a string. `path` is one path the request
/// wrote; the rest of the document stays as written.
pub(super) fn typed_projection(value: &mut Value, path: &[&str]) {
    if path.first().is_none_or(|p| *p == "oauth")
        && let Some(oauth) = value.as_mapping_mut().and_then(|m| m.get_mut("oauth"))
    {
        super::sanitize::oauth_maps(oauth, path.get(1).copied(), path.get(2).copied());
    }
    // api-keys groups keep null key overrides: they mean "inherit the group value".
    if path.first() == Some(&"api-keys") {
        return;
    }
    let mut prefix: Vec<String> = Vec::new();
    if path.is_empty() {
        if let Some(map) = value.as_mapping_mut() {
            for (key, child) in map.iter_mut() {
                if let Some((key, field)) = key
                    .as_str()
                    .filter(|k| *k != "api-keys")
                    .and_then(|k| Some((k, SCHEMA["fields"].get(k)?)))
                {
                    prefix.push(key.to_owned());
                    project(child, field, &mut prefix);
                    prefix.pop();
                }
            }
        }
        return;
    }
    let mut schema = &*SCHEMA;
    let mut node = value;
    for part in path {
        let Some(next) = schema.get("fields").and_then(|f| f.get(*part)) else {
            return;
        };
        schema = next;
        let Some(child) = node.as_mapping_mut().and_then(|m| m.get_mut(*part)) else {
            return;
        };
        node = child;
        prefix.push((*part).to_owned());
    }
    project(node, schema, &mut prefix);
}

fn project(value: &mut Value, schema: &Schema, path: &mut Vec<String>) {
    if let Some(kind) = schema.as_str() {
        if value.is_null() {
            if let Some(v) = null_default(&path.join(".")).or_else(|| zero_of(kind)) {
                *value = v;
            }
        } else if kind == "string" && (value.is_number() || value.is_bool()) {
            *value = Value::from(super::go_string(value));
        }
        return;
    }
    match value {
        Value::Mapping(map) => {
            let Some(fields) = schema.get("fields") else { return };
            for (key, child) in map.iter_mut() {
                if let Some((key, field)) = key.as_str().and_then(|k| Some((k, fields.get(k)?))) {
                    path.push(key.to_owned());
                    project(child, field, path);
                    path.pop();
                }
            }
        }
        Value::Sequence(items) => {
            if let Some(inner) = schema.get("list") {
                // List items have no Go defaults; their paths never match a default.
                path.push("[]".to_owned());
                for item in items {
                    project(item, inner, path);
                }
                path.pop();
            }
        }
        _ => {}
    }
}

/// The value yaml.v3 leaves in a non-pointer field for an explicit null: what
/// `ParseConfigBytes` set before decoding (internal/config/parse.go and
/// `DefaultCredentialInFlightConfig`), after its normalizers. Verified against Go's
/// handler by the `null_writes_take_go_defaults` replay.
fn null_default(path: &str) -> Option<Value> {
    Some(match path {
        "oauth.providers.aistudio.ws-auth" => Value::Bool(true),
        "observability.logs.error-logs-max-files" => Value::from(10),
        "observability.usage.redis-usage-queue-retention-seconds" => Value::from(60),
        "observability.pprof.addr" => Value::from("127.0.0.1:8316"),
        "management.panel-github-repository" => {
            Value::from("https://github.com/router-for-me/Cli-Proxy-API-Management-Center")
        }
        "server.discovery.service-type" => Value::from("_ai-gateway._tcp"),
        "credentials.in-flight.snapshot-interval" => Value::from("2s"),
        "credentials.in-flight.stale-after" => Value::from("10s"),
        "credentials.in-flight.staging-retention" => Value::from("1m"),
        "credentials.in-flight.max-part-bytes" => Value::from(262_144),
        "credentials.in-flight.max-part-count" => Value::from(64),
        "credentials.in-flight.max-revision-bytes" => Value::from(16_777_216),
        "credentials.in-flight.max-aggregate-groups" => Value::from(100_000),
        "credentials.in-flight.max-details" => Value::from(10_000),
        "credentials.in-flight.max-string-bytes" => Value::from(256),
        _ => return None,
    })
}

/// Go's OAuth-only scope: every `oauth.providers.*` leaf field (a Go non-struct
/// field) whose v8 path is present in `source`, a null value included.
pub(super) fn oauth_only_paths(source: &Value) -> std::collections::BTreeSet<String> {
    fn walk(node: &Value, schema: &Schema, path: &mut Vec<String>, out: &mut std::collections::BTreeSet<String>) {
        let schema = schema.get("optional").unwrap_or(schema);
        let Some(fields) = schema.get("fields").and_then(Schema::as_object) else {
            out.insert(path.join("."));
            return;
        };
        for (name, field) in fields {
            if let Some(child) = node.as_mapping().and_then(|m| m.get(name.as_str())) {
                path.push(name.clone());
                walk(child, field, path, out);
                path.pop();
            }
        }
    }
    let mut out = std::collections::BTreeSet::new();
    let providers = source.get("oauth").and_then(|o| o.get("providers"));
    let schema = SCHEMA
        .pointer("/fields/oauth/fields/providers")
        .expect("generated schema has oauth.providers");
    if let Some(node) = providers {
        walk(node, schema, &mut vec!["oauth".into(), "providers".into()], &mut out);
    }
    out
}

/// Sets the field at the dotted v8 `path` to its Go zero value: scalars by kind,
/// lists and maps removed (nil).
pub(super) fn zero_at(doc: &mut Value, path: &str) {
    let parts: Vec<&str> = path.split('.').collect();
    let mut schema = &*SCHEMA;
    for part in &parts {
        let inner = schema.get("optional").unwrap_or(schema);
        match inner.get("fields").and_then(|f| f.get(*part)) {
            Some(next) => schema = next,
            None => return,
        }
    }
    let Some((last, parents)) = parts.split_last() else {
        return;
    };
    let Some(map) = parents
        .iter()
        .try_fold(&mut *doc, |node, part| node.as_mapping_mut()?.get_mut(*part))
        .and_then(Value::as_mapping_mut)
    else {
        return;
    };
    match schema.as_str().and_then(zero_of) {
        Some(zero) if map.contains_key(*last) => {
            map.insert(Value::from(*last), zero);
        }
        _ => {
            map.remove(*last);
        }
    }
}

/// Go `parseDisableImageGenerationNode`: the mode a `disable-image-generation` value
/// selects, as `false`, `true`, `"chat"` or `"passthrough"`, or Go's error. Null is
/// off; any other scalar is read as text, lowercased and trimmed.
///
/// The document keeps the scalar's YAML type; a number counts as the text `0` or `1`
/// it is when written in JSON (Go reads a JSON body's number by its text). A config
/// file's source spelling is checked first ([`super::binary::check_image_modes`]), so
/// `0x1` and `1.0` fail as in Go.
pub(super) fn image_mode(value: &Value) -> Result<Value, String> {
    let text = match value {
        Value::Null => return Ok(Value::Bool(false)),
        Value::Bool(b) => return Ok(Value::Bool(*b)),
        Value::String(s) => s.go_lower(),
        Value::Number(n) => match n.as_i64() {
            Some(0) => return Ok(Value::Bool(false)),
            Some(1) => return Ok(Value::Bool(true)),
            _ => n.to_string(),
        },
        _ => return Err("invalid disable-image-generation value".to_owned()),
    };
    let text = String::from_utf8_lossy(super::go_trim_space(text.as_bytes()));
    Ok(match &*text {
        "" | "false" | "0" | "off" | "no" => Value::Bool(false),
        "true" | "1" | "on" | "yes" => Value::Bool(true),
        "chat" | "passthrough" => Value::from(&*text),
        _ => {
            return Err(format!(
                "invalid disable-image-generation value {} (allowed: true, false, chat, passthrough)",
                crate::gostr::quote(&*text)
            ));
        }
    })
}

fn zero_of(kind: &str) -> Option<Value> {
    match kind {
        "bool" | "image-mode" => Some(Value::Bool(false)),
        "int" | "port" | "float" => Some(Value::from(0)),
        "string" => Some(Value::from("")),
        // Go marshals a zero time.Duration as "0s".
        "duration" => Some(Value::from("0s")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(text: &str) -> Value {
        serde_yaml_ng::from_str(text).unwrap()
    }

    /// Go's `ParseConfigBytes` and `ValidateV8Config` take an empty
    /// `client.codex.web-search-result-cache` as its zero config.
    #[test]
    fn null_web_search_result_cache_loads() {
        let text = "client:\n  codex:\n    web-search-result-cache:\n";
        validate(&yaml(text), true).unwrap();
        crate::config::Config::parse(text).unwrap();
    }

    /// `oauth.providers.codex.chatgpt-keep-alive` is a cliproxy-rs addition in the schema:
    /// strict management writes accept it as a bool, still reject other keys Go does not
    /// know, and the v8 migration keeps it instead of commenting it out.
    #[test]
    fn chatgpt_keep_alive_is_a_known_codex_bool() {
        let on = yaml("oauth:\n  providers:\n    codex:\n      chatgpt-keep-alive: true\n");
        validate(&on, true).unwrap();
        let wrong = yaml("oauth:\n  providers:\n    codex:\n      chatgpt-keep-alive: [1]\n");
        assert!(validate(&wrong, true).is_err());
        let other = yaml("oauth:\n  providers:\n    codex:\n      chatgpt-keep-alive-2: true\n");
        assert!(validate(&other, true).is_err());
        let mut migrated = on.clone();
        assert!(archive_unknown(&mut migrated).is_empty());
        assert_eq!(migrated, on);
    }

    #[test]
    fn claude_cache_telemetry_survives_strict_writes_and_migration() {
        let on = yaml("observability: {usage: {claude-cache-telemetry: true}}");
        validate(&on, true).unwrap();
        assert!(validate(&yaml("observability: {usage: {claude-cache-telemetry: [true]}}"), true).is_err());
        let mut migrated = on.clone();
        assert!(archive_unknown(&mut migrated).is_empty());
        assert_eq!(migrated, on);
    }

    #[test]
    fn allow_open_access_survives_strict_writes_and_migration() {
        let on = yaml("access: {api-keys: [], allow-open-access: true}");
        validate(&on, true).unwrap();
        assert!(validate(&yaml("access: {allow-open-access: [true]}"), true).is_err());
        let mut migrated = on.clone();
        assert!(archive_unknown(&mut migrated).is_empty());
        assert_eq!(migrated, on);
    }
}
