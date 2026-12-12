# cliproxy-rs launch film

[Watch the test cut](cliproxy-rs.mp4) (42 seconds, 1920 × 1080, 60 fps). The windows are animated HTML, so the film needs no running proxy, provider accounts or keys.

## Render a new copy

Use Node.js 22.19 or later, pnpm 12, FFmpeg and Chrome. From this directory:

```sh
pnpm install --frozen-lockfile
pnpm run render --workers 2
```

Set `HYPERFRAMES_BROWSER_PATH` to the Chrome executable if HyperFrames can't find it. The render writes `renders/cliproxy-rs.mp4` without replacing the checked-in cut. For a quick check after editing, run `pnpm run prepare` and `pnpm exec hyperframes snapshot --review`.

`index.html` sets the shot boundaries. `film.css` uses the dashboard's [Instrument design](../../ui/DESIGN.md). `motion.js` runs one paused GSAP timeline that HyperFrames seeks frame by frame. `assets.mjs` copies the local fonts, logo and GSAP, then synthesizes the taps, sweeps and chimes from oscillators and seeded noise. There are no samples or music tracks.

## What the film shows

- The [README](../../README.md#quick-start) describes the local endpoint, API translation and setup. The opening `codex -m` commands assume Codex already points at the proxy and the model aliases exist.
- The file edit and check restage the [recorded Codex CLI run](../../README.md#api-keys-codex-cli-and-mixed-providers) with DeepSeek V4.1 Flash on OpenCode Go. The [local demo](../demo/README.md) supplies the separate 429 and 200 responses for alias `demo`.
- The dashboard enlarges the [Codex CLI setup](../../ui/src/pages/Use.svelte) and shows the first six lines of its [configuration snippet](../../ui/src/core.ts).
- [The 0.4.0 Linux x86_64 release](../BENCHMARKS.md#size-and-idle-memory-040-against-v8035) measured 44.6 MB for the binary including the dashboard and 19.0 MB for the archive. The [Cargo command](../../README.md#other-ways-to-install) builds from source.
