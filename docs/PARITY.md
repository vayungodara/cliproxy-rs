# Compatibility and parity with CLIProxyAPI

The compatibility target is frozen at CLIProxyAPI [v8.0.35](https://github.com/router-for-me/CLIProxyAPI/tree/ae3ee3be303fb07fb8173279923413005bf32177), commit `ae3ee3be`: the same `config.yaml`, credential files, routes and answers. The source-derived checklist tracks 1,951 contracts and test suites. Moving the reference does not implement those contracts or rerecord existing fixtures.

Most existing fixtures were recorded from the previous reference, `6fecc6e` (v8.0.10). The Claude prompt-cache, prompt-shaping, continuation and error fixtures include selected [v8.0.27](https://github.com/router-for-me/CLIProxyAPI/tree/bf9341629ef2300ac9d846a2e80fe2756f63a671) changes. Those tests retain their provenance; changed Go suites are partial until their current assertions are verified. The [reference update](parity-audit/reference-v8.0.35.md) records additions, retired declarations and count changes. The [upstream inventory](parity-audit/upstream-v8.0.35.md) lists every intervening commit and its porting status. Deliberate differences, including stable caller-system placement, remain in [DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md).

## What works today

- Client APIs: `POST /v1/messages` and `/v1/messages/count_tokens` (Anthropic), `POST /v1/chat/completions`, `/v1/completions`, `/v1/responses` and `/v1/responses/compact` (OpenAI), `/v1beta/models/...` and `/v1beta/interactions` (Gemini), `GET /v1/models`, and the Codex paths under `/backend-api/codex/`. Streaming (SSE) and non-streaming, with format translation between the three protocols.
- Images, video and speech: `POST /v1/images/generations` and `/v1/images/edits` through Codex accounts, xAI and OpenAI-compatible upstreams, the `/v1/videos` and `/openai/v1/videos` routes for xAI video, and `POST /v1/audio/speech` and `/v1/tts` for xAI text-to-speech (Grok TTS).
- WebSocket: the Responses WebSocket on `GET /v1/responses` and `GET /backend-api/codex/responses`, used by Codex clients, including response steering (`upstream.codex.response-steering`) and `response.interrupt`. An open Codex or xAI upstream socket survives a reload that changes only `requests.proxy-url`, and removing a credential ends only the sessions dialed for it.
- Realtime and live through a Codex account: `/v1/realtime` (WebSocket and WebRTC calls), `/v1/live`, call sidebands and local ephemeral keys (`/v1/realtime/client_secrets`). The WebRTC media relay is an optional build feature (`cargo build --release -p cliproxy --features cpa-server/media-relay`) and is not in the release binaries.
- Providers: Claude (OAuth and API keys), Codex (OAuth and API keys), Kimi, Meta, xAI, Devin, Google Antigravity, Gemini API keys and Gemini Interactions, Vertex AI (service accounts imported with `-vertex-import` or from the dashboard, and API keys), AI Studio (through the `/v1/ws` browser relay), and OpenAI-compatible upstreams such as OpenRouter.
- Account sign-in from the command line or the dashboard: Claude, Codex (browser or device code), Google Antigravity, Kimi, Meta, xAI and Devin.
- Routing: round-robin, weighted and fill-first selection, retries, cooldowns, session affinity, model aliases and exclusions, payload rules, per-credential and global proxies.
- Configs written for CLIProxyAPI v8.1.31 load, with Vertex `request-scoped-errors` and Vertex model `max-context-length` working as in v8.1. Other v8.1 settings load without effect and are named in a warning ([CONFIGURATION.md](CONFIGURATION.md#cliproxyapi-v81-settings)).
- From CLIProxyAPI v8.1: `server.shutdown-timeout` lets requests in flight finish after SIGINT or SIGTERM, OpenAI-compatible and xAI requests carry the client's `User-Agent`, and Responses clients other than Codex no longer receive `response.metadata` ([DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md)).
- Codex rate limits (v8.0.45, v8.0.76): `turn_rate_limit_exceeded` and model-capacity 429s cool only that model until `Retry-After`, without quota backoff, and other Codex 429s and 5xx answers follow the upstream's `Retry-After`, including one nested in a WebSocket error frame or stream event, up to `max-trusted-cooldown`; nested stream errors and statuses are read in Go's order, a live quota under a turn limit is kept whole through quota 429s and restarts, and frame headers reach WebSocket clients only under passthrough, without credentials ([DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md)).
- Local Claude and Codex 429s: the final upstream rejection carries `Retry-After` from the error's own reset hint, including for request-scoped stops (v8.0.45). This works independently of header passthrough for buffered responses and before a stream starts. Fast-mode responses returned as sent by the upstream are exempt. A successful failover does not carry the rejected account's hint.
- The v8 Management API for configuration, credentials, OAuth sign-in, quota checks (`/requests/api-call`), usage counters, logs and model catalogs, plus the dashboard at `/management.html`.
- HTTPS on the main port (`server.tls`), logging in Go's format to stdout or a rotating `main.log` with Go's per-request access log lines, request log files with client and upstream sections, LAN discovery (`-discover` and the `server.discovery` advertisement), `.env` loading, and remote model catalog updates as in Go (`--local-model` turns them off).
- Plugins (`plugins`, Linux and macOS): loading and configuration, plugin-defined routes, the Management API routes to list, enable, configure and delete plugins, the plugin quota routes, and the HTTP, auth, affinity and model host callbacks. Model callbacks run through the ordinary dispatcher with inherited credential pins, execution sessions and request paths, and stream executor payloads before HTTP framing. Plugin model catalogs bind to credentials of their provider (with the credential's excluded models applied), and plugin executors serve those credentials without a model router. Auth files go to the plugin auth provider that owns their type before the built-in loader (`auth.parse`), and a file a plugin expands into several credentials loads them all. As in Go, plugins are trusted code: a file with no `type` goes to each auth provider in turn, so every auth provider can read it, and a plugin may return credentials for a built-in provider. Plugin `model.for_auth` is not used yet. WebSocket response observers receive every non-empty upstream Codex and xAI WebSocket text message of a request before the proxy handles it, as in Go. Native plugins load from content-addressed shadow copies, which keep source artifacts replaceable, and loaded images remain resident after logical unload; the copies live in a per-user directory under `$TMPDIR` ([DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md)).
- Home mode (`-home-jwt`): bootstrap, config updates (whose provider API keys register their models, as in Go; requests still take their credentials from Home), request dispatch, usage, process and request logs, in-flight reporting and shared KV state, and Home-managed plugins: each config's plugins are synced from Home's plugin plan (or installed from their `store` manifests on Homes without plugin sync) before it applies, Home's plugin delete tasks run after it applied, and every outcome, with the plugins that loaded, is reported to Home.
- The `PGSTORE_*`, `OBJECTSTORE_*` and `GITSTORE_*` storage backends, and the Redis-protocol usage subscriber on the main port.
- Config and credential files are watched and reloaded without a restart. A plaintext management key is hashed on first start, as Go does.
- The separate, optional `observability.pprof` listener follows Go v8.0.35 for startup, reload and shutdown, including active requests continuing after a drain timeout without starting a replacement until another config publication. Temporary accept errors retain the listener and back off. Its index, command line and symbol routes are always available when enabled. CPU profiles require the non-default `cpa-server/pprof` build feature on Unix; published release binaries exclude it and return no resolved symbol names. Go runtime profiles return plain-text `501` answers, as approved in [DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md).

The dashboard says when the server lacks an endpoint instead of failing: actions it cannot do are disabled and named, and pages it cannot load say which route is missing. What is still missing is listed under [Upcoming features](../README.md#upcoming-features), and the deliberate differences from Go are in [DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md).

## Where it stands

<!-- parity-summary:start -->
Audit of 2026-10-20 (v0.2.6, d1261f2) against CLIProxyAPI v8.0.35 (`ae3ee3be`).

| Milestone | Items | Covered | Partial | Missing |
|---|---:|---:|---:|---:|
| M1 | 151 | 74 | 72 | 5 |
| M2 | 189 | 119 | 70 | 0 |
| M3 | 424 | 222 | 196 | 6 |
| M4 | 589 | 262 | 322 | 5 |
| M5 | 331 | 225 | 105 | 1 |
| M6 | 267 | 151 | 107 | 9 |
| All | 1951 | 1053 | 872 | 26 |
<!-- parity-summary:end -->

An item is covered when it is implemented and a Rust test or a fixture recorded from the Go server checks it. Partial means it works but not every case is pinned by a test, or only part of it is implemented; most partial items are Go test files whose behaviour other tests cover without porting each case. Missing means it is not implemented. A deliberate difference from Go, listed in [DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md), counts as covered.

## Upstream changes since v8.0.35

The compatibility target stays v8.0.35. This list covers upstream changes up to v8.0.72, released 14 November 2026, 37 releases and 450 commits after v8.0.35; it was checked on 16 November 2026. Each is missing from cliproxy-rs or not fully matched. They are the ones a user would notice, taken from upstream's release notes and checked against the v8.0.35 to v8.0.72 diff. Internal refactors, tests and narrow provider fixes are left out. For later releases, see [upstream's releases page](https://github.com/router-for-me/CLIProxyAPI/releases).

Providers and requests:

- Codex CLI's automatic compaction (`compaction_trigger`) is answered locally for `codex-api-key` models with `is-compat: true` (v8.0.64). cliproxy-rs answers it for `openai-compatibility` providers in its own way; see the compaction v2 entry under [Deliberate differences](DIFFERENCES-FROM-GO.md#deliberate-differences).
- `gpt-image-2.6` and `grok-imagine-video-1.5-lite`, which need code and not only catalog entries (v8.0.56, v8.0.51).

Claude, Codex and Antigravity accounts:

- Claude server-side fallback is opt-in with `upstream.claude.server-side-fallback`, off by default. cliproxy-rs still adds the fallback models that v8.0.35 adds, such as `claude-opus-4-8` behind `claude-opus-5-5` (v8.0.66).
- A 429 from the local Claude cooldown carries `anthropic-ratelimit-unified-*` headers that match `Retry-After`, and its message says when the limit resets (v8.0.58, v8.0.65).
- More Claude Code clients count as native and keep their own headers: background sessions (`X-App: cli-bg`), the TypeScript Agent SDK (`sdk-ts`) and user agents with extensions. The list is configurable with `upstream.claude.header-defaults.native-entrypoints` (v8.0.36 to v8.0.64).
- Codex billing and Subscription Sharing quota errors cool the whole credential and fail over before a stream starts (v8.1.8, v8.1.18); an early WebSocket 429 retries another credential without closing the client's socket (v8.0.45); and a final 502 or 503 advertises the pool's earliest recovery instead of one credential's `Retry-After` (v8.1.15).
- An Anthropic 400 that starts "Your credit balance is too low" cools the key for 30 minutes and moves the request to another credential (v8.0.50).
- An Antigravity `403 TOS_VIOLATION` turns the credential off. `oauth.providers.antigravity.tos-pause-window` can also pause the whole pool; it is off by default from v8.0.72 (v8.0.70).

Server, configuration and routes:

- The `-login-proxy` flag sets a proxy for command-line sign-ins and saves it on the new credential (v8.0.63).
- New compression settings: `server.response-compression` (on by default), `upstream.codex.upstream-request-compression` and `websocket-compression`. cliproxy-rs already negotiates compressed responses on Codex WebSockets (v8.0.44).
- Other new keys: `server.kv-store` (v8.0.55), `sensitive-words-replace` and `sensitive-patterns-replace` (v8.0.65, v8.0.70), `client.claude.show-codex-commentary` (v8.0.49), `routing.session-affinity-rebind-on: "never"` (v8.0.61) and a `connection-pool` block on `api-keys` entries (v8.0.50).
- CORS preflight answers name `Authorization` instead of `*` (v8.0.44).
- New routes: `GET /v1/tunnel` (v8.0.68), the Muse Code relay under `/muse-code/` (v8.0.70), and Management API routes `GET /v8/management/oauth/siwc/status`, `GET /v8/management/credentials/siwc/status`, `POST /v8/management/oauth/auth-url`, `POST /v8/management/models/refresh`, `POST /v8/management/routing/model-definitions/refresh`, `POST /v8/management/credentials/verify` and `GET /v8/management/observability/requests/in-flight`.

## What each milestone covers

| Milestone | Scope |
|---|---|
| M1 | Claude: OAuth sign-in, Messages passthrough, request shaping, model catalogs and client keys |
| M2 | Translation between the OpenAI Chat, Completions and Responses formats, Gemini and Interactions, and Claude |
| M3 | The other providers: Codex, Antigravity, AI Studio, Vertex, Gemini keys, Kimi, xAI, Meta, Devin and OpenAI-compatible upstreams |
| M4 | Routing and operations: account selection, cooldowns, retries, payload rules, aliases, proxies, logging and the shared config |
| M5 | The Management API, WebSockets, realtime and live voice, and access control |
| M6 | Plugins, the terminal UI, LAN discovery and Home (cluster) mode |

Missing items now also include new configuration and plugin contracts. Model catalog sources are in: the `models.*` settings choose where each catalog is read from, at startup and on a config reload. Most v8.0.35 Management API changes are in: ETag and If-Match on v8 config, auth indexes in v8 api-keys, model definitions by channel, credential patches applied to the current record and the stale-reload guard. So are `GET /v1/models/{model}` and the watcher's handling of half-written credential files. The static model catalogs built into the binary follow router-for-me/models at release time, not v8.0.35's snapshot ([DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md)). Binding SIWC tokens to a Codex credential from the v8 Management API is in, including Go's post-binding 401 recovery but without its registration-epoch check. So is the `--siwc-bind` command, which binds them from the command line. So are requests through the bound tokens (`use_siwc`) and their refresh on a five-minute lead, beside the outer tokens, and the refresh of a Codex credential file under its lock, which adopts tokens another process rotated on disk; not yet Home-mode SIWC refresh. So are the historical v8 config aliases and Go v8.0.35's direct v8 config save, which keeps an explicit `null` and the values as written. So are Go's background refresh after a Codex 401 (which replaces a rejected token that is not yet due), the clearing of unauthorized cooldowns after a refresh that keeps live quota blocks, and the 96-hour Codex refresh lead. Not yet: the background refresh after other providers' 401s, and keeping requests off a rejected or expired token while its refresh is pending. Plugin runtime integration and parts of Home remain incomplete. The plugin store and terminal UI exist, though some Go cases remain unported.

Antigravity (M3) is implemented: sign-in from the command line, the dashboard and the Management API, the executor, AI credits, connection pool settings, reasoning replay and the web-search capability probe. The executor features have Go-recorded tests with local mock upstreams; sign-in is tested against local mock endpoints. Selected v8.0.27 changes add Claude 5.5 models, CAQS thinking signatures and backend errors inside streams. This is not full v8.0.35 parity: model entitlements, session continuation, newer schema and usage fixes, and several suites remain unported. [DIFFERENCES-FROM-GO.md](DIFFERENCES-FROM-GO.md#antigravity) and the upstream inventory list them. No live Antigravity account has been used in these tests.

The audit combines a source scan with saved route probes and manual judgments. Rerunning it reuses those saved probes and judgments. Live-provider compatibility needs separate testing. Counts can lag runtime wiring; a method implemented in a host library may still be unused by the server. The feature descriptions above follow the server's actual call paths.

## The audit files

Everything behind the numbers is in [`docs/parity-audit/`](parity-audit):

- [`checklist.md`](parity-audit/checklist.md) lists every item with a link to the Go source it comes from.
- [`status.md`](parity-audit/status.md) gives each item its status, the evidence (the Rust code and tests that cover it) and a note.
- [`manual.tsv`](parity-audit/manual.tsv) holds the judgments made by reading code, with their evidence.
- [`audit.py`](parity-audit/audit.py) rebuilds `status.md`, the table above, and the README parity sentence from the same totals. [`probe.py`](parity-audit/probe.py) starts the binary and requests every route in the checklist with a private test configuration, to see which ones are routed; its results are in `routes.json`.
- [`verify_reference.py`](parity-audit/verify_reference.py) checks the frozen checklist's IDs and retained text, test declarations, routes (method and full path), config leaves, CLI flags, RPC methods and citation bounds against a read-only Go clone. It does not establish Rust behavior coverage.

Run `python3 docs/parity-audit/audit.py` from the repository root after a change to refresh all three. The [v0.2.6 rebaseline](parity-audit/rebaseline.md) records the review against `6fecc6e`; the [v8.0.35 reference update](parity-audit/reference-v8.0.35.md) records the new target's inventory and count changes.
