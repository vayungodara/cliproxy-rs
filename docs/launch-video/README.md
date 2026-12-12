# cliproxy-rs launch film

[Watch with music and effects](cliproxy-rs.mp4) or [with effects only](cliproxy-rs-no-music.mp4). Both MP4s use the same 42 seconds of video at 1920 × 1080 and 60 fps. The windows are animated HTML, so the film needs no running proxy, provider accounts or keys.

## Render both versions

Use Node.js 22.19 or later, pnpm 12, FFmpeg and Chrome. If HyperFrames can't find Chrome, set `HYPERFRAMES_BROWSER_PATH` to the executable. Run these commands from this directory:

```sh
pnpm install --frozen-lockfile
HF_STATIC_DEDUP=false pnpm run render --workers 2
```

HyperFrames captures every frame in headless Chrome and writes `renders/cliproxy-rs.mp4`. The `postrender` script copies the video and swaps in the effects track for `renders/cliproxy-rs-no-music.mp4`. Neither step replaces the checked-in files.

`index.html` sets the shot boundaries. `film.css` uses the dashboard's [Instrument design](../../ui/DESIGN.md). `motion.js` runs one paused GSAP timeline. To preview an edit, run `pnpm run prepare` and `pnpm exec hyperframes snapshot --review`.

`assets.mjs` copies the fonts, logo and GSAP. It synthesizes the score and effects from oscillators and seeded noise, without samples. Each bar follows a cut. The music dips under the taps and chimes, then resolves on the last keystroke of the install command.

## What the film shows

- The [README](../../README.md#quick-start) describes the local endpoint, API translation and setup. The opening `codex -m` commands assume Codex already points at the proxy and the model aliases exist.
- The file edit and check restage the [recorded Codex CLI run](../../README.md#api-keys-codex-cli-and-mixed-providers) with DeepSeek V4.1 Flash on OpenCode Go. The [local demo](../demo/README.md) supplies the separate 429 and 200 responses for alias `demo`.
- The dashboard enlarges the [Codex CLI setup](../../ui/src/pages/Use.svelte) and shows the first six lines of its [configuration snippet](../../ui/src/core.ts).
- The Linux x86_64 sizes are upper bounds: under 46 MB for the binary and under 20 MB for the download. The [release workflow](../../.github/workflows/release.yml) checks both against the [size budgets](../../bench/budgets.txt). With the 2% tolerance, the [check](../../bench/gate.sh) allows 45,620,128 and 19,405,465 bytes respectively.
- `cargo install cliproxy` builds from source. The [Cargo manifest](../../crates/cliproxy/Cargo.toml) and [crates.io](https://crates.io/crates/cliproxy) both name the package `cliproxy`.
