# Configuration

cliproxy-rs reads one YAML file, `config.yaml`. Pass its path with `--config`; without it, the server reads `config.yaml` in the current directory. It accepts CLIProxyAPI's v8 layout (shown here) and the older flat layout, and every setting in CLIProxyAPI's [`config.example.yaml`](https://github.com/router-for-me/CLIProxyAPI/blob/6fecc6e5567912661654a4eaf9b8f5436facd1c2/config.example.yaml) is accepted. Settings for features that are not ported yet are kept in the file but have no effect.

The server watches the file and applies most changes within a second, without a restart. `server.host`, `server.port`, `server.tls` and `server.trusted-proxies` are read at start, so restart after changing them. When the dashboard or the Management API changes a setting, only that key is rewritten; the rest of the file, comments included, stays as it was. The first such save of a file in an older layout moves its settings to the current layout, with their comments, and writes Windows (CRLF) line endings as LF. Saves through the older `/v0/management` setting endpoints are the exception: as in CLIProxyAPI, they keep a file that has no current-layout sections in its older layout. When the file uses YAML that cannot be moved line by line, such as anchors, that save writes the file again from its values: the comments at the top are kept, and other comments may be lost.

## A complete small example

```yaml
config-version: 8
server:
  host: "127.0.0.1"
  port: 8317
access:
  api-keys:
    - "your-client-key"
management:
  secret-key: "your-management-key"
oauth:
  auth-dir: "~/.cliproxy-rs/auth"
routing:
  strategy: round-robin
  session-affinity: true
  retry:
    request-retry: 2
observability:
  logs:
    logging-to-file: true
```

## server

| Setting | What it does |
|---|---|
| `host` | The address to listen on. `"127.0.0.1"` accepts only this computer; `""` listens on every interface. |
| `port` | The port, `8317` by default. |
| `tls.enable`, `tls.cert`, `tls.key` | Serve HTTPS on the same port with this certificate and key file. |
| `max-request-body-bytes` | The largest request body accepted, in bytes; `0` (the default) or a negative value limits the client routes to 64 MiB and sets no limit elsewhere. A larger body gets `413` before it is processed: on the client routes, the Management API and plugin routes. As in Go, a streamed body whose JSON value or multipart form ends before the limit is handled from the bytes before it. Changes apply to the next request. Set it above 64 MiB (`67108864`) for long Codex sessions with audio or images, which resend their whole history after a reconnect: `268435456` allows 256 MiB. Each such request can hold several times its size in memory. A message on the Responses WebSocket may be as large as this setting, but the limit there is never below 64 MiB or above 1 GiB, and a change applies to new connections. A larger message closes the connection with code `1009` and a reason that names the limit. The older top-level `max-request-body-bytes` also works; the one under `server` wins. |
| `shutdown-timeout` | How many seconds a stopping server (SIGINT or SIGTERM) lets requests in flight finish, as in CLIProxyAPI v8.1. It stops accepting connections, closes idle ones, including ones still sending their first request, and closes the rest once the time is up. As in Go, the wait also ends 30 seconds after the signal, so a larger value, or a slow pprof or discovery shutdown before it, shortens it. Home finishes flushing before HTTP stops, as in Go, so it can keep the server running past those 30 seconds; the drain then closes at once. An HTTP/2 client that has made a request and then never acknowledges the shutdown can keep its connection for the whole wait. `0` (the default) or a negative value stops at once, as before. Open WebSockets are not waited for; they end with the process. The value in force when the server stops applies, including a reload during the shutdown. The older top-level `shutdown-timeout` also works; the one under `server` wins. |
| `github-token` | A GitHub token. CLIProxyAPI sends it to the GitHub API ahead of the `GITHUB_TOKEN` environment variable: on its release checks, its panel downloads and plugin store requests that no `plugins.store-auth` rule covers. cliproxy-rs keeps the setting but sends it nowhere yet: its release check sends no token, its dashboard is built in, and the plugin store use is upcoming. Management API config reads show it, as in CLIProxyAPI. The older top-level `github-token` also works; the one under `server` wins. |
| `trusted-proxies` | Addresses of reverse proxies or tunnels whose `X-Forwarded-For` header is trusted. Set it when a tunnel on the same machine forwards requests, for example `[127.0.0.1, "::1"]`. See [running it safely](GETTING-STARTED.md#running-it-safely). |

## access

| Setting | What it does |
|---|---|
| `api-keys` | The client keys your tools send, as `Authorization: Bearer <key>`, `x-api-key`, `x-goog-api-key` or `?key=`. Keep at least one. With an empty list, only programs on this computer can use the proxy, and browser requests from websites are refused; see `allow-open-access`. |
| `allow-open-access` | A cliproxy-rs addition, `false` by default. It applies only while `api-keys` is empty and no plugin checks client keys. With `false`, a request must come from a loopback address (127.0.0.0/8 or `::1`) and carry none of the headers a tunnel or reverse proxy adds (`Forwarded`, `X-Forwarded-For`, `X-Real-IP`, `CF-Connecting-IP`). It must also be addressed to `localhost`, a `.localhost` name or a loopback address (its `Host`), so a web page on a domain that resolves to 127.0.0.1 is refused. The AI Studio relay (`/v1/ws`) follows these rules even with `ws-auth: false`. A browser request from another website is refused too: one whose `Origin` is not `localhost` or a loopback address, or whose `Sec-Fetch-Site` is `cross-site` or `same-site`. A local web app on another port counts as another site. Refused requests get `403`, and only loopback origins get CORS headers. With `true`, anyone who can reach the port can use the proxy and any website can read its answers, as with CLIProxyAPI. Changes apply without a restart. Home mode (`-home-jwt`) is always open, since Home checks every request's key. Go starts with the key in the file and ignores it; a config edit through Go's v8 Management API moves it into a comment. |

## management

| Setting | What it does |
|---|---|
| `secret-key` | The dashboard and Management API password. A plaintext value is replaced by its bcrypt hash on first start. The `MANAGEMENT_PASSWORD` environment variable works too. When neither is set, the management API is off. |
| `allow-remote` | `false` (the default) accepts management requests from this computer only. Whatever its value, a browser request from another website is refused with `403` before the key is checked, and management answers carry no CORS headers. A dashboard served from the proxy's own address keeps working. |
| `disable-control-panel` | `true` stops serving the dashboard at `/management.html`; the Management API keeps working. |

## oauth

| Setting | What it does |
|---|---|
| `auth-dir` | The folder for account sign-in files, `~/.cli-proxy-api` by default. `~` is expanded. The server watches it, so a file added, edited or removed there takes effect without a restart. |
| `providers.codex.signin-with-chatgpt-identifier` | The agent name sent when binding Sign in with ChatGPT tokens to a Codex credential (`POST /v8/management/oauth/siwc/bind`), `CLIProxyAPI` when empty. Legacy spelling: `codex.signin-with-chatgpt-identifier`. Go also uses it as the SIWC request User-Agent prefix; cliproxy-rs does not send SIWC requests yet. |
| `providers.codex.chatgpt-keep-alive` | A cliproxy-rs addition, `false` by default. `true` keeps up to 2 idle connections to `chatgpt.com` per proxy for 90 seconds, so Codex HTTP requests skip the TCP and TLS handshake. Off, every Codex request opens its own connection, as CLIProxyAPI does. A change applies from the next request, without a restart. Go starts with the key in the file and ignores it. A config edit through Go's v8 Management API moves the key into a comment, so the setting is off again when you return to cliproxy-rs; edits through Go's v0 endpoints keep it. Setting the key through Go's v8 API is refused, as for any key Go does not know. |
| `providers.aistudio.ws-auth` | Whether connecting to the AI Studio relay at `/v1/ws` needs a client key, `true` by default. Legacy spelling: `ws-auth`. A browser running the AI Studio bridge connects there and becomes a credential until it disconnects, and the server sends it Gemini requests, prompts included, like any other credential. Any holder of a client key can register as the relay and will then receive the Gemini requests routed through it, so give client keys only to people you trust with those prompts. With `false`, connecting needs no client key, though a proxy without client keys still follows the local-only rules of [`allow-open-access`](#access). Registering through a client key works as in CLIProxyAPI. |

## upstream

Provider settings shared by account sign-ins and provider API keys. Settings left under `oauth.providers`, such as `oauth.providers.codex.header-defaults`, apply to sign-ins only.

| Setting | What it does |
|---|---|
| `codex.disable-codex-cloaking`, `codex.stream-bootstrap-buffering`, `codex.stream-bootstrap-timeout`, `codex.orphan-delegation-compatibility`, `codex.model-level-cooling`, `codex.response-steering` | Codex request shaping, stream start-up, cooldown scope and full-duplex WebSocket steering. |
| `claude.model-level-cooling`, `claude.disable-cloaking-model-list`, `claude.disable-claude-cloak-mode`, `claude.header-defaults.*` | Claude cooldown scope, cloaking and the fallback request headers (`user-agent`, `package-version`, `runtime-version`, `os`, `arch`, `timeout`, `timezone`, `stabilize-device-profile`). |
| `claude.tool-search` | `false` by default. `true` turns Codex client `tool_search` on Responses requests to Claude into Anthropic native tool search (`defer_loading` tools and `tool_reference` results) on credentials that support it: Anthropic's own API, or a Claude API key with `native-tool-search: true`. Other credentials and models that predate tool search get the request without `tool_search`. The Codex model catalog then advertises the search tool for a Claude model only when every credential serving it supports native tool search. |
| `xai.inject-x-search` | Adds the `x_search` tool to xAI requests. |

Older files spell these as `oauth.providers.codex.*`, `oauth.providers.claude.*` (with `claude-code.disable-cloaking-model-list`) and `oauth.providers.xai.*`, or as the flat `codex`, `claude`, `claude-code`, `disable-claude-cloak-mode`, `claude-header-defaults` and `xai` keys. They load the same way; when a setting appears more than once, `upstream` wins, then `oauth.providers`, then the flat key. The next save through the dashboard or the v8 Management API writes it under `upstream`. The Management API reads and writes these at `/v8/management/config/upstream/...`. It also accepts the `oauth/providers/...` paths, as CLIProxyAPI does: a read there shows the current value, and a write or delete there changes it under `upstream`. The same goes for `client.codex.optimize-multi-agent-v2` at its older `oauth/providers/codex`, `providers/codex` and `codex` paths.

## api-keys

Provider API keys, as opposed to account sign-ins, go here, grouped by provider: `claude`, `codex`, `gemini`, `vertex`, `xai` and `openai-compatibility` for any service that speaks the OpenAI API. The dashboard's Provider keys page edits them. An OpenAI-compatible service, for example:

```yaml
api-keys:
  openai-compatibility:
    - name: openrouter
      base-url: "https://openrouter.ai/api/v1"
      keys:
        - api-key: "sk-or-..."
      models:
        - name: "moonshotai/kimi-k2"
          alias: "kimi-k2"
```

Each `models` entry names the model at the provider (`name`) and the ID clients ask for (`alias`; the name when empty). An OpenAI-compatible group serves the models it lists (and any a provider plugin adds), so list at least one unless a plugin supplies them. Beside `name` and `alias`, a model can set `is-compat`, for providers that keep reasoning between turns:

- Claude requests, such as Claude Code's, keep their thinking text as `reasoning_content` even when it has no signature this provider accepts.
- While thinking is on, an assistant tool-call turn with no thinking text is sent with `reasoning_content: " "`. DeepSeek and Kimi refuse a tool-call turn without `reasoning_content`, so without `is-compat` Claude Code with thinking on fails after its first tool call.
- OpenAI Responses requests, such as Codex CLI's, translated to Chat Completions: every input item loses its `author`, `recipient` and `internal_chat_message_metadata_passthrough` fields, and Codex multi-agent `agent_message` items become user messages whose `encrypted_content` parts are sent as plain text, verbatim, as Go does. This applies to every client. `responses/compact` requests, which reach the provider in the Responses format, are not rewritten by this rule. Without `is-compat`, only official Codex clients with `client.codex.optimize-multi-agent-v2` on get the `agent_message` conversion (and keep those three fields); for other clients the translation drops `agent_message` items, so sub-agent messages never reach the provider.

`is-compat` is on by default for the models of a group whose `base-url` host is DeepSeek's or Kimi's official API: `api.deepseek.com`, `api.moonshot.ai`, `api.moonshot.cn`, `api.kimi.com` or `api.kimi.ai` (Kimi Code). A trailing dot (`api.deepseek.com.`) counts as the same host. Go has no such default ([DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md)). For this default only the `is-compat` spelling counts, as in Go: rename an `is_compat` setting to `is-compat`, or an `is_compat: false` opt-out leaves the default on. Set `is-compat: false` on a model to turn it off; the Management API, v0 routes included, keeps that `false` when it rewrites the group. For these models through another host, such as OpenRouter above, set `is-compat: true` yourself.

A `vertex` key with `interactions: true` sends Interactions clients (`/v1beta/interactions`) to Vertex's native Interactions API (`/v1beta1/interactions`) instead of translating them to `generateContent`. A Vertex service-account file opts in the same way with `"interactions": true` or `"native_interactions": true` at the top level. When the credential names a project (a service account's `project_id`, or a file's `project_id` next to its `access_token`), the path is `/v1beta1/projects/<project>/locations/global/interactions`; the credential's `location` is ignored, and the host is the configured `base-url` or `https://aiplatform.googleapis.com`.

Vertex partner and open models (MaaS), named `<publisher>/<model>` such as `deepseek-ai/deepseek-v4.1-flash-maas` or `publishers/<publisher>/models/<model>`, go to Vertex's OpenAI-compatible `endpoints/openapi` route as Chat Completions requests, for every client format and before the Interactions opt-in; the upstream model is `<publisher>/<model>`. Two setups reach the route:

- A `vertex` API-key entry whose `models` list names a partner model, with a third-party relay `base-url`. The request goes to `<base-url>/v1/endpoints/openapi/chat/completions` with `Authorization: Bearer <key>`. A base that already names a version segment (`/v1/`, `/v1beta1/` or a last segment such as `v1`) gets only `/endpoints/openapi` appended; a base that already ends in `/endpoints/openapi` is used as given, one that names `projects/<project>/locations/<location>` gets `/endpoints/openapi` appended, and one containing `/publishers/` is cut there before `/endpoints/openapi` is appended. On Google's own hosts (no `base-url`, or an `aiplatform.googleapis.com` one) the key is not sent and the route answers 400, since those hosts need a service account. A `base-url` that Go's URL parser rejects, such as one with a percent-escaped host like `https://%61iplatform.googleapis.com`, answers 500 without sending a request. So does a `base-url` that Go parses without a host, such as `https:relay.example` or `https:///v1`, or without an `http` or `https` scheme, such as `relay.example`. The same applies to a service account's `base_url`, after its token exchange.
- A Vertex service-account file with `"openapi": true`, which sends the catalog's Gemini models as `google/<model>` (Imagen models excepted; `"openapi": false` turns the route off). It calls `https://<location>-aiplatform.googleapis.com/v1/projects/<project>/locations/<location>/endpoints/openapi/chat/completions` (`global` uses `aiplatform.googleapis.com`) with a fresh access token; a file's `openapi_location` overrides the location. A file without a `location` uses `global`, on this route and on the native `generateContent` route; cliproxy-rs before the v8.1 port, like Go v8.0.35, used `us-central1`. The global endpoint picks the processing region itself and does not offer every model or feature, so add `"location": "us-central1"` to the file before upgrading if you need the old route. A configured Google `base_url` host follows the location of the built path; a `base_url` or API-key relay `base-url` that already names `projects/<project>/locations/<location>` keeps that location. A file `base_url` takes the place of that scheme and host and may carry a path: the version segment and the project route are appended to it under the same rules as above. Any Vertex auth file (not only a service-account one, and whatever its `openapi` setting) lists, besides the Vertex catalog, the models named in its `openapi_models` (a list, or a comma-separated string) or `models` (names, or `{name, alias}` entries), and the targets of the `oauth-model-alias.vertex` aliases. A listed partner model takes the `endpoints/openapi` route unless the file sets `"openapi": false`, in which case it goes to the native `generateContent` route. As for every OAuth alias, an alias without `fork: true` then replaces its target in the model list, so clients select the model by the alias name.

A `models` entry with an `alias` is a per-file model alias in any auth file, like `model_aliases`.

## routing

How the server picks an account for each request. [MULTI-ACCOUNT.md](MULTI-ACCOUNT.md) explains these in detail.

| Setting | What it does |
|---|---|
| `strategy` | `soonest-reset` (alias `reset-first`, the default when unset: select the account whose weekly window resets soonest), `round-robin`, `fill-first` or `weighted-round-robin`. Set `round-robin` to take the accounts in turn as Go does. [Routing strategies](MULTI-ACCOUNT.md#routing-strategies) explains each one. |
| `session-affinity` | `true` keeps a conversation on the account that served its first request. The installer writes `true` for new configs. If omitted, the server default is `false`, as in Go. |
| `session-affinity-ttl` | How long a conversation stays bound to its account, `"1h"` by default. |
| `retry.request-retry` | Extra rounds over the accounts after a failed attempt, `0` by default. |
| `retry.max-retry-credentials` | At most this many accounts tried per round; `0` means all of them. |
| `retry.max-retry-interval` | The longest wait, in seconds, for an account to come out of cooldown before retrying; `0` means do not wait. |
| `cooldown.disable-cooling` | `true` keeps failing accounts in rotation instead of resting them. |
| `cooldown.transient-error-cooldown-seconds` | How long to rest an account after a temporary upstream error; `0` means 60 seconds, a negative value turns it off. |
| `cooldown.save-cooldown-status` | `true` keeps cooldowns in `.cds` files in `auth-dir`, so a restart does not forget them. |
| `cooldown.max-trusted-cooldown` | A cliproxy-rs addition. When an account hits its usage limit, the provider says when it resets, sometimes days ahead, and the account rests until then. Providers often reset early, so cliproxy-rs trusts the stated time for at most this long (`"1h"` by default; a Go duration such as `"90m"`, or a bare number meaning seconds; at least 10 seconds), then lets the next request through to check. If the account is still limited, the next rest is twice as long, and never longer than the stated reset. `0` trusts the stated reset, as CLIProxyAPI does. An unreadable value is logged and the default is used. See [differences from Go](DIFFERENCES-FROM-GO.md#deliberate-differences). |

### Optional preset: fail over only on 429

This commented preset keeps 429 cooldown and failover for Claude and Codex OAuth accounts. It stops ordinary failover after a failed attempt for the listed non-429 statuses, without adding a cooldown. Credential-preparation failures and an enabled `requests.streaming.bootstrap-retries` can still cause another attempt. Unlisted statuses keep normal handling. The preset applies only to OAuth accounts and leaves plan limits and provider checks unchanged. A credential's own `request_scoped_errors` rules take precedence.

Uncomment the block to use it. `oauth-request-scoped-errors` is the legacy spelling of `oauth.request-scoped-errors`; use only one. `(?s).*` matches any body, including an empty one. Rules need a body matcher; status alone does not match.

```yaml
# oauth-request-scoped-errors:
#   claude: &plan-limits-only
#     - {status: 429, match-regexr: ["(?s).*"], action: continue-and-cooldown}
#     - {status: 400, match-regexr: ["(?s).*"], action: stop}
#     - {status: 401, match-regexr: ["(?s).*"], action: stop}
#     - {status: 402, match-regexr: ["(?s).*"], action: stop}
#     - {status: 403, match-regexr: ["(?s).*"], action: stop}
#     - {status: 404, match-regexr: ["(?s).*"], action: stop}
#     - {status: 408, match-regexr: ["(?s).*"], action: stop}
#     - {status: 500, match-regexr: ["(?s).*"], action: stop}
#     - {status: 502, match-regexr: ["(?s).*"], action: stop}
#     - {status: 503, match-regexr: ["(?s).*"], action: stop}
#     - {status: 504, match-regexr: ["(?s).*"], action: stop}
#   codex: *plan-limits-only
```

## requests

| Setting | What it does |
|---|---|
| `proxy-url` | An outbound proxy for every upstream request, such as `socks5://127.0.0.1:1080` or `http://proxy:3128`. A single account can use its own proxy instead; see [per-account proxies](MULTI-ACCOUNT.md#per-account-proxies-and-request-shaping). |
| `tls-handshake-timeout-seconds` | Seconds a new connection to `api.anthropic.com` (Claude) or `chatgpt.com` (Codex) may take to be ready, so a server that accepts the connection but never answers the TLS handshake fails the attempt and request retry can engage. The default `0` waits indefinitely. It never limits a request once connected. In cliproxy-rs it also covers the DNS lookup, the TCP connect and a proxy's CONNECT, which Go leaves unbounded. |

Claude accounts ignore `HTTPS_PROXY` and `HTTP_PROXY`. Without an explicit proxy, they connect directly. Set `requests.proxy-url` or the account's `proxy_url` when you need one. Claude API keys pointed at a custom, non-Anthropic base URL use the standard transport, which can inherit environment proxies.

## compaction

The internal summary request used by Codex remote compaction. These settings affect only that request; normal chat turns keep the client's budget and reasoning effort.

| Setting | What it does |
|---|---|
| `summary-max-tokens` | Output-token floor for the compaction summary, `8192` by default. The client's `max_output_tokens` is raised to this value when it is lower; a larger client value is never lowered. It reaches the upstream as `max_tokens`, or as `max_completion_tokens` for a model with `use-max-completion-tokens`. `0` disables the floor. |
| `summary-reasoning-effort` | One of `minimal`, `low`, `medium`, `high` or `xhigh`, sent as the summary's reasoning effort. `keep` leaves the client's value. Unset, or any other value, means `low` when the client sent an effort and nothing otherwise. The model's thinking rules and the payload rules still apply, as for any request. This keeps a reasoning model from spending the whole summary budget on `reasoning_content` and returning an empty `content`. |

The summary request is an ordinary chat request in every other way: it goes to `/chat/completions` with the account's headers and the same URL checks. Example:

```yaml
compaction:
  summary-max-tokens: 16384
  summary-reasoning-effort: low
```

## observability

| Setting | What it does |
|---|---|
| `logs.logging-to-file` | `true` writes the log to `main.log` in a `logs` folder, rotated, instead of standard output. |
| `logs.logs-max-total-size-mb` | The most disk space the log files may use. |
| `logs.request-log` | `true` writes one file per request with client and upstream request/response sections. Recognised sensitive headers and URL fields are masked, but bodies can contain credentials, including Realtime client secrets, as well as private prompts and output. Keep the logs private. |
| `usage.claude-cache-telemetry` | A cliproxy-rs addition, `false` by default. With `usage.usage-statistics-enabled: true` and management enabled, adds content-free final-wire Claude cache observations to the existing usage queue and RESP channel. No tokenizer or maintenance requests run. Hashes rotate on restart; additional records without returned usage have `usage_observed: false`. Large payloads add parsing and hashing work before upstream send. See [Claude cache telemetry](CLAUDE-CACHE-TELEMETRY.md). Go ignores the setting at startup, preserves it on v0 saves, and archives it on v8 edits. |
| `pprof.enable` | `false` by default. `true` starts a separate plain-HTTP debug listener, without API keys, management authentication or TLS. Keep it on loopback: its command-line route can expose arguments, and profiling consumes CPU. Changes apply without a restart. |
| `pprof.addr` | The debug listener address, `"127.0.0.1:8316"` by default, also used for an empty or whitespace-only value. Changes move the listener without a restart. A bind failure is logged without stopping the main server; another config publication retries it. |

The legacy top-level `pprof` mapping works too. `/debug/pprof/` lists the routes;
`cmdline` returns NUL-separated arguments and `symbol` accepts program counters in
the raw query or a POST body, separated by `+`. Go runtime profiles return plain-text
`501` answers. CPU `profile?seconds=30` requires a Unix build with
`cargo build --release -p cliproxy --features cpa-server/pprof` and returns a pprof
protobuf. Default builds, published release binaries and Docker images exclude the
profiler and symbol resolver. Their `symbol` route consumes POST bodies but returns
only `num_symbols: 1`, without resolving any names, including shared-library names.
With the feature, an unstripped build gives more symbol names. Do not use another
SIGPROF profiler in the same process. Listener changes allow five seconds for active
requests to finish. On timeout, the error is logged, active requests continue, and
no replacement starts until another config publication. Temporary accept errors
keep the listener open and back off from 5 ms to one second; config changes and
shutdown interrupt the wait. Addresses require numeric ports; unlike Go, `:` and
service-name ports such as `:http` are not accepted.

## models

| Setting | What it does |
|---|---|
| `catalog`, `codex-catalog`, `devin-catalog` | Where the model catalog (`models.json`), the Codex client catalog and the Devin catalog come from: an absolute local path or an `http`/`https` URL. Empty keeps the default. Any other value, such as a relative path, `~/models.json` or a `file://` URL, refuses the config, as in CLIProxyAPI v8.0.35. Each catalog is read from its source at startup and every three hours, and a config reload that changes a source switches to it at once. [DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md) lists the URL forms cliproxy-rs refuses and when the default sources are first read. |

## worker-threads

`worker-threads: 4` at the top level sets how many threads serve requests. Without it, cliproxy-rs uses the smaller of the CPU count and two, which is plenty for one person: a coding-agent request with a 300 KB prompt costs about 20 to 30 ms of CPU (a small chat request about 1 ms), and most of a request's time is spent waiting on the provider. Each extra thread can keep its own pool of freed memory, so more threads mean a larger resident size. The `TOKIO_WORKER_THREADS` environment variable overrides it.

The key is read once at start from the `-config` file (`./config.yaml` by default), before a remote store (`PGSTORE_*`, `OBJECTSTORE_*`, `GITSTORE_*`) or Home supplies a config. It has no effect in a store's `config.yaml` or in the config Home supplies (the local `-config` file still applies); set `TOKIO_WORKER_THREADS` there. A value there that differs from the running thread count logs a warning.

This setting exists only in cliproxy-rs. CLIProxyAPI starts with it in the file and keeps it through v0 Management API saves, but any v8 configuration write comments it out, and uploading a whole `config.yaml` that contains it is refused. With a config shared between the two servers, use `TOKIO_WORKER_THREADS`. See [DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md).

## CLIProxyAPI v8.1 settings

A config written for CLIProxyAPI v8.1.31 loads, in the current or the older flat layout, and saves through the v8 Management API keep its v8.1 settings instead of moving them into comments. Saves through the older `/v0/management` key-list endpoints still drop the v8.1 fields of the list they rewrite. Values are checked as Go checks them, except `server.server-id` and the `disable-image-generation` of a `codex` group or key: cliproxy-rs keeps those as written, unchecked, until it supports them. Three v8.1 settings work as in Go:

- `request-scoped-errors` on a `vertex` group or key ([`30a7c3bd`](https://github.com/router-for-me/CLIProxyAPI/commit/30a7c3bd)) classifies that key's upstream errors, as on the other providers' keys. A key's own list replaces the group's. Patterns are trimmed and rules without a positive `status`, a pattern or an `action` are dropped, as in Go.
- `max-context-length` on a `vertex` model ([`4cadbf1e`](https://github.com/router-for-me/CLIProxyAPI/commit/4cadbf1e)) sets the context window the model list reports.
- `server.shutdown-timeout` ([`73b86c7f`](https://github.com/router-for-me/CLIProxyAPI/commit/73b86c7f)) lets requests in flight finish on shutdown; see [server](#server).

The others are accepted but do nothing yet. Each one a config sets is named in a warning when the config loads or reloads, such as `config: server.kv-store (CLIProxyAPI v8.1) is not supported yet and has no effect`. The warning never includes the value.

| Setting | Go commit |
|---|---|
| `server.server-id` (Go writes it on start; cliproxy-rs never writes one) | [`69607634`](https://github.com/router-for-me/CLIProxyAPI/commit/69607634) |
| `server.kv-store` | [`ec14dc47`](https://github.com/router-for-me/CLIProxyAPI/commit/ec14dc47), [`1d16ee48`](https://github.com/router-for-me/CLIProxyAPI/commit/1d16ee48) |
| `server.response-compression`, `upstream.codex.upstream-request-compression`, `upstream.codex.upstream-request-compression-min-bytes`, `upstream.codex.websocket-compression` | [`064e008b`](https://github.com/router-for-me/CLIProxyAPI/commit/064e008b) |
| `upstream.claude.upstream-request-compression` | [`57bf1812`](https://github.com/router-for-me/CLIProxyAPI/commit/57bf1812) |
| `routing.session-affinity-rebind-on-models` | [`e4c08be1`](https://github.com/router-for-me/CLIProxyAPI/commit/e4c08be1) |
| `routing.cooldown.status-code` | [`b2e05a91`](https://github.com/router-for-me/CLIProxyAPI/commit/b2e05a91) |
| `requests.payload.replace` | [`f00a3d39`](https://github.com/router-for-me/CLIProxyAPI/commit/f00a3d39), [`cc1d5d78`](https://github.com/router-for-me/CLIProxyAPI/commit/cc1d5d78), [`25501b6b`](https://github.com/router-for-me/CLIProxyAPI/commit/25501b6b), [`9f6672f5`](https://github.com/router-for-me/CLIProxyAPI/commit/9f6672f5) |
| `multimedia.codex-video` | [`d07379ab`](https://github.com/router-for-me/CLIProxyAPI/commit/d07379ab) |
| `client.codex.extra-user-agents` | [`fa312c2b`](https://github.com/router-for-me/CLIProxyAPI/commit/fa312c2b) |
| `client.claude.show-codex-commentary` | [`cc4b9949`](https://github.com/router-for-me/CLIProxyAPI/commit/cc4b9949) |
| `upstream.claude.server-side-fallback` | [`fa11a573`](https://github.com/router-for-me/CLIProxyAPI/commit/fa11a573) |
| `upstream.claude.cloak` and, on Claude keys, `cloak.entrypoint`, `cloak.system-prompt-prefix`, `cloak.system-prompt-prefix-file` | [`63eb891f`](https://github.com/router-for-me/CLIProxyAPI/commit/63eb891f) |
| `cloak.cache-ttl` (`upstream.claude.cloak` and Claude keys) | [`bb282dba`](https://github.com/router-for-me/CLIProxyAPI/commit/bb282dba) |
| `cloak.caller-system-as-reminder` (`upstream.claude.cloak` and Claude keys) | [`0fa60fe5`](https://github.com/router-for-me/CLIProxyAPI/commit/0fa60fe5) |
| `upstream.claude.header-defaults.native-entrypoints` | [`6d4102f3`](https://github.com/router-for-me/CLIProxyAPI/commit/6d4102f3) |
| `oauth.providers.claude.oauth-include-create-api-key` | [`d0ee9ca7`](https://github.com/router-for-me/CLIProxyAPI/commit/d0ee9ca7) |
| `upstream.meta` (its `connection-pool`) | [`d8981c87`](https://github.com/router-for-me/CLIProxyAPI/commit/d8981c87) |
| `connection-pool` on any `api-keys` group or key | [`bf834311`](https://github.com/router-for-me/CLIProxyAPI/commit/bf834311), [`8643ea56`](https://github.com/router-for-me/CLIProxyAPI/commit/8643ea56) |
| `disable-image-generation` on a `codex` group or key | [`a44702ef`](https://github.com/router-for-me/CLIProxyAPI/commit/a44702ef) |
| `http-to-websockets` on `codex`, `xai` and `meta` keys | [`39c5cfce`](https://github.com/router-for-me/CLIProxyAPI/commit/39c5cfce) |
| `allow-vertex-signatures` on `gemini` and `interactions` groups and keys | [`fcf3cfc2`](https://github.com/router-for-me/CLIProxyAPI/commit/fcf3cfc2) |
| `stream-function-call-arguments` on `vertex` groups and keys | [`60c4f9a7`](https://github.com/router-for-me/CLIProxyAPI/commit/60c4f9a7) |
| `openapi` on `vertex` keys and models and on `oauth.model-alias` and `oauth.settings` entries, `openapi-location` on `vertex` keys | [`d44f8682`](https://github.com/router-for-me/CLIProxyAPI/commit/d44f8682) |
| `thinking.modes` on `api-keys` models | [`d059100f`](https://github.com/router-for-me/CLIProxyAPI/commit/d059100f) |
| `sensitive-words-replace`, `sensitive-patterns-replace` (Antigravity, Devin, Claude key `cloak`) | [`9a7e1e6b`](https://github.com/router-for-me/CLIProxyAPI/commit/9a7e1e6b), [`905e70c4`](https://github.com/router-for-me/CLIProxyAPI/commit/905e70c4) |
| `oauth.providers.antigravity`: `refresh-mode`, `refresh-lead`, `gzip-request-min-bytes`, `preserve-stream-usage-metadata`, `user-agent-platform`, `strict-hub-envelope`, `connection-pool.reuse-within-turn`, `connection-pool.share-with-probes` | [`dfeb3a86`](https://github.com/router-for-me/CLIProxyAPI/commit/dfeb3a86) |
| `oauth.providers.antigravity.tos-pause-window` | [`5a351d95`](https://github.com/router-for-me/CLIProxyAPI/commit/5a351d95) |
| `oauth.providers.antigravity`: `aicode-endpoint-mode`, `skip-refresh-on-tos-violation` | [`b90c5a58`](https://github.com/router-for-me/CLIProxyAPI/commit/b90c5a58) |
| `oauth.providers.devin.model-level-cooling` | [`1c0d1cd5`](https://github.com/router-for-me/CLIProxyAPI/commit/1c0d1cd5) |
| `oauth.providers.google-ultra` | [`8aaf875c`](https://github.com/router-for-me/CLIProxyAPI/commit/8aaf875c) |

Two `gemini`, `interactions` or `vertex` keys that differ only in `connection-pool` count as one key here, as in Go v8.0.35; Go v8.1 keeps both.

When a save moves an older-layout `codex-api-key` list into `api-keys.codex`, a `disable-image-generation` number written in another notation, such as `0x1`, is saved as `1`.

## Environment

- `MANAGEMENT_PASSWORD`: the management key, instead of `management.secret-key`.
- `TOKIO_WORKER_THREADS`: the number of request threads, instead of `worker-threads`.
- `RUST_LOG`: overrides the log level, for example `RUST_LOG=debug`.
- A `.env` file in the working directory is loaded at start, as in CLIProxyAPI.
- `PGSTORE_*`, `OBJECTSTORE_*` and `GITSTORE_*` keep the config and the account files in PostgreSQL, an S3-compatible bucket or a git repository, as in CLIProxyAPI. When the store has no config yet, the local one (or `config.example.yaml`) seeds it after a plaintext management key is replaced with its bcrypt hash and legacy settings that a v8 setting overrides are removed. A file in which the key's value would still appear as another setting's value, for example through a YAML anchor, is refused and the server does not start; comments and keys are not checked.
