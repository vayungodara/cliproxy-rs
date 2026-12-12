import { copyFileSync, mkdirSync } from 'node:fs';
import { execFileSync } from 'node:child_process';

mkdirSync('assets', { recursive: true });
copyFileSync('node_modules/gsap/dist/gsap.min.js', 'assets/gsap.min.js');
copyFileSync('../../ui/public/favicon.svg', 'assets/mark.svg');
copyFileSync('../../ui/public/fonts/host-grotesk.woff2', 'assets/host.woff2');
copyFileSync('node_modules/@fontsource-variable/jetbrains-mono/files/jetbrains-mono-latin-wght-normal.woff2', 'assets/mono.woff2');

// All sounds start with an oscillator or seeded white noise.
const rate = 48000;
const pcm = new Float32Array(42 * rate * 2);
const tau = Math.PI * 2;
let seed = 8317;
function noise() {
  seed = (1664525 * seed + 1013904223) >>> 0;
  return seed / 2 ** 31 - 1;
}
function mix(start, length, pan, sample, track = pcm) {
  const offset = Math.round(start * rate);
  const frames = Math.min(Math.round(length * rate), track.length / 2 - offset);
  for (let i = 0; i < frames; i++) {
    const j = 2 * (offset + i);
    const t = i / rate;
    const s = sample(t, t / length) * Math.min(1, i / 32, (length - t) * 120);
    track[j] += s * Math.sqrt(1 - pan);
    track[j + 1] += s * Math.sqrt(1 + pan);
  }
}
function tap(at, strength = 1, pan = 0) {
  const f = 310 + 62 * noise();
  mix(at, 0.1, pan, (t) => strength * (
    0.28 * Math.sin(tau * f * t) * Math.exp(-73 * t) +
    0.13 * Math.sin(tau * f * 5.16 * t) * Math.exp(-136 * t) +
    0.32 * noise() * Math.exp(-292 * t)
  ));
}
function ping(at, pitch, strength = 1, pan = 0, length = 0.65) {
  mix(at, length, pan, (t, u) => {
    const phase = tau * t * pitch;
    return strength * (1 - Math.exp(-290 * t)) * Math.exp(-6.5 * u) *
      (0.28 * Math.sin(phase) + 0.09 * Math.sin(phase * 2.002) + 0.04 * Math.sin(phase * 3.99));
  });
}
function slide(at, length, strength = 1, pan = 0) {
  let low = 0, mid = 0;
  mix(at, length, pan, (t, u) => {
    const shape = Math.sin(Math.PI * u) ** 3;
    low += (noise() - low) * (0.04 + 0.18 * shape);
    mid += (low - mid) * 0.05;
    return strength * shape * (0.48 * (low - mid) + 0.085 * Math.sin(tau * (45 + 44 * u) * t));
  });
}
function land(at) {
  tap(at, 0.75);
  mix(at, 0.52, 0, (t) => 0.48 * Math.sin(tau * (66 * t - 1.57 * Math.exp(-63 * t))) * Math.exp(-14 * t));
}

slide(0.18, 0.98, 0.53);
[0.39, 0.53, 0.62, 0.72, 0.84, 0.91, 0.97, 1.05, 1.13, 1.23, 1.32, 1.39].forEach((at, i) => {
  tap(at, 0.86 + 0.14 * noise(), -0.3 + 0.05 * i);
  tap(at + 0.044, 0.21);
});
for (const at of [2.37, 3.59, 13.25, 33.92]) {
  slide(at - 0.23, 0.45, 0.74);
  tap(at + 0.07);
  tap(at + 0.12, 0.5);
}
slide(4.57, 0.73);
land(5.16);
for (let i = 0; i < 6; i++) tap(5.86 + i * 0.065, 0.36, i / 5 - 0.5);
for (const at of [6.62, 8.19]) {
  ping(at, 330, 0.73, -0.54);
  slide(at, 1.22, 0.39);
  tap(at + 0.57, 0.63);
  ping(at + 1.17, 495, 0.8, 0.54);
}
slide(10.03, 0.92);
land(10.72);
tap(11.05);
ping(11.18, 660, 0.58);
ping(13.5, 495, 0.64);
slide(15.5, 0.79);
land(16.06);
tap(17.13);
ping(17.47, 495, 0.78);
slide(17.9, 0.48, 0.61);
for (let i = 0; i < 14; i++) tap(18.29 + i * 0.038, 0.43 + noise() * 0.1);
ping(19.06, 660, 0.82);
ping(19.16, 990, 0.54);
slide(20.57, 0.66, 0.92);
land(21.14);
ping(21.52, 220, 0.86);
ping(21.7, 165, 1);
for (let i = 0; i < 19; i++) tap(23.8 + i * 0.024, 0.49, (i - 9) * 0.058);
ping(24.28, 495, 0.78);
ping(24.39, 660, 0.71);
slide(26.29, 0.84, 0.92);
land(26.93);
tap(29.52, 0.92, -0.26);
tap(29.62, 0.67, -0.26);
ping(29.7, 825, 0.57, 0.23);
slide(30.88, 0.88);
land(31.66);
tap(31.88, 0.67);
tap(32.02, 0.49);
slide(36.23, 0.81, 0.88);
land(36.86);
slide(37.37, 0.77, 0.74);
ping(37.81, 330, 0.89, -0.23, 1.63);
ping(38, 495, 0.75, 0.22, 1.42);
for (let i = 0; i < 22; i++) tap(38.265 + i * 0.038, 0.32 + 0.1 * noise(), (i - 11) / 32);
ping(39.13, 660, 0.83, 0, 1.72);

function write(filename) {
  execFileSync('ffmpeg', [
    '-loglevel', 'error', '-y', '-f', 'f32le', '-ar', String(rate), '-ac', '2', '-i', 'pipe:0',
    '-af', 'highpass=f=39,lowpass=f=8700,alimiter=limit=0.84:level=false:latency=true',
    '-c:a', 'pcm_s16le', filename,
  ], { input: Buffer.from(pcm.buffer) });
}
write('assets/effects.wav');

// Tune E4 to the routing chime. A short, bright attack settles into a round tone.
const music = new Float32Array(pcm.length);
const pitch = (note) => tau * 330 * 2 ** ((note - 64) / 12);
function pluck(at, note, level, pan = 0) {
  const w = pitch(note);
  mix(at, 1.35, pan, (t) => {
    const phase = w * t;
    const attack = 0.46 * Math.sin(2 * phase) * Math.exp(-11 * t);
    return level * (1 - Math.exp(-135 * t)) * Math.exp(-4.6 * t) *
      (Math.sin(phase + attack) + 0.23 * Math.sin(2 * phase));
  }, music);
}

// Cue in seconds, then MIDI notes: bass, two sustained voices, syncopated reply.
// Fit each bar to its cut. Leave space at 429 and resolve on the last keystroke.
const bars = [
  [0.06,  40, 56, 59, 64, 66, 68],
  [2.37,  47, 54, 59, 66, 64],
  [5.16,  45, 52, 61, 59, 64, 66, 61],
  [7.79,  49, 56, 59, 64, 66, 68],
  [10.60, 44, 52, 59, 66, 64, 59],
  [13.25, 45, 56, 61, 64, 59],
  [15.90, 49, 52, 59, 68, 66, 64],
  [18.26, 47, 54, 59, 61, 59],
  [21.08, 45, 52, 59],
  [24.28, 40, 56, 59, 64, 66, 68, 71],
  [26.86, 45, 52, 61, 68, 64, 59],
  [29.63, 49, 56, 59, 64, 61],
  [31.40, 42, 52, 57, 61, 64, 66],
  [33.92, 47, 54, 59, 66, 64, 63],
  [36.79, 47, 52, 59, 66, 59],
  [39.13, 40, 56, 59, 64],
];
bars.forEach(([at, bass, left, right, ...reply], i) => {
  const bar = (bars[i + 1]?.[0] ?? 41.55) - at;
  pluck(at, bass, 0.067);
  for (const [note, pan] of [[left, -0.48], [right, 0.48]]) {
    const w = pitch(note);
    mix(at, bar + 0.34, pan, (t, u) => {
      const envelope = (1 - Math.exp(-12 * t)) * (1 - u ** 3) ** 2;
      return 0.017 * envelope * (Math.sin(w * t) + 0.32 * Math.sin(1.003 * w * t));
    }, music);
  }
  reply.forEach((note, j) => {
    const beat = at + bar * [0, 3, 4, 7][j] / 8;
    const pan = j % 2 ? 0.27 : -0.27;
    pluck(beat, note, j ? 0.025 : 0.035, pan);
    pluck(beat + bar * 3 / 16, note, 0.007, -pan);
  });
});

// Duck only the score, following both effects channels with a 2 ms attack and 120 ms release.
let envelope = 0;
for (let i = 0; i < pcm.length; i += 2) {
  const peak = Math.max(Math.abs(pcm[i]), Math.abs(pcm[i + 1]));
  envelope += (peak - envelope) / (rate * (peak > envelope ? 0.002 : 0.12));
  const gain = 1 / (1 + 9 * envelope);
  pcm[i] += gain * music[i];
  pcm[i + 1] += gain * music[i + 1];
}
write('assets/sound.wav');
