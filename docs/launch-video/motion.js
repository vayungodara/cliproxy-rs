const tl = gsap.timeline({ paused: true, defaults: { duration: 0.58, ease: 'power3.out' } });
const all = gsap.utils.toArray;

// Each line of type sits behind its own one-line mask.
function rise(line, at) {
  tl.from(line, { yPercent: 105 }, at);
}
function replace([a, b], at) {
  tl.to(a, { yPercent: -105, duration: 0.35, ease: 'power3.in' }, at);
  rise(b, at + 0.23);
}

// Pull back from the prompt as the model flag is typed. JetBrains Mono is 0.6 em wide.
const models = all('#models span');
const keys = [0.39, 0.53, 0.62, 0.72, 0.84, 0.91, 0.97, 1.05, 1.13, 1.23, 1.32, 1.39];
const letters = [document.querySelector('#flag'), models[0]].flatMap((part) => {
  const chars = [...part.textContent].map((char) => {
    const node = document.createElement('b');
    node.textContent = char;
    node.style.fontWeight = 'inherit';
    return node;
  });
  part.replaceChildren(...chars);
  return chars;
});
tl.from('#terminal', { x: -620, y: -757, scale: 3.7, duration: 1.25, ease: 'power3.inOut' }, 0.13)
  .from('#terminal .bar', { opacity: 0, duration: 0.4 }, 0.59)
  .set(letters, { opacity: 0 }, 0);
keys.forEach((at, i) => {
  tl.set(letters[i], { opacity: 1 }, at).set('#caret', { x: (i + 1) * 49.2 }, at);
});
rise('#keep', 0.83);
replace(all('#intro div'), 2.07);
replace(models, 2.09);
replace(models.slice(1), 3.31);
tl.to('#caret', { x: 7 * 49.2, duration: 0.44, ease: 'power3.inOut' }, 2.21)
  .to('#caret', { x: 8 * 49.2, duration: 0.32, ease: 'power2.inOut' }, 3.5);
for (const at of [1.76, 2.96, 4.19]) {
  tl.to('#caret', { opacity: 0, duration: 0.075, repeat: 1, yoyo: true, repeatDelay: 0.15 }, at);
}

// The insertion point is the centre of the instrument. Keep it through the window fold.
const grille = document.querySelector('#grille');
for (let i = 0; i < 9; i++) {
  if (i === 4) continue;
  const dot = grille.appendChild(document.createElement('i'));
  dot.style.left = `${41.25 + (i % 3) * 49.5}px`;
  dot.style.top = `${41.25 + Math.floor(i / 3) * 49.5}px`;
}
tl.to('#switch', { yPercent: -105, duration: 0.39, ease: 'power3.in' }, 4.47)
  .to('#command, #terminal .bar', { opacity: 0, duration: 0.21 }, 4.62)
  .to('#terminal', { x: 546, y: -20, width: 220, height: 220, borderRadius: 55, duration: 0.83, ease: 'expo.inOut' }, 4.6)
  .to('#caret', { x: -412.75, y: -92.75, borderRadius: 25, width: 49.5, height: 49.5, duration: 0.83, ease: 'expo.inOut' }, 4.6)
  .from('#grille i', { scale: 0, stagger: 0.026, ease: 'back.out(1.8)', duration: 0.37 }, 5.1);
rise('#local div', 5.23);
tl.from('#endpoint', { y: 48, opacity: 0 }, 5.53)
  .from('#endpoint code', { y: 20, opacity: 0 }, 5.69)
  .from('.clients div', { opacity: 0, x: 56, stagger: 0.12 }, 5.86)
  .from('.providers div', { opacity: 0, x: -56, stagger: 0.09 }, 6);

// One short, round-capped dash rides each selected route, independent of playback FPS.
const routes = all('#wiring path');
routes.forEach((path, i) => {
  const length = path.getTotalLength();
  const input = i < 2;
  const end = path.getPointAtLength(input ? 0 : length);
  const socket = document.createElementNS(path.namespaceURI, 'circle');
  path.parentElement.append(socket);
  gsap.set(socket, { attr: { cx: end.x, cy: end.y, r: 11, fill: '#1a1917', stroke: 'none' } });
  const at = 5.5 + 0.065 * i;
  tl.fromTo(path, { strokeDasharray: length + 1, strokeDashoffset: input ? -length : length }, { strokeDashoffset: 0 }, at)
    .from(socket, { attr: { r: 0 }, ease: 'back.out(2)', duration: 0.34 }, at + 0.36);
  if (i >= 4) return;
  const start = [6.62, 8.19, 7.2, 8.77][i];
  const pulse = path.cloneNode();
  pulse.removeAttribute('id');
  path.parentElement.append(pulse);
  gsap.set(pulse, { strokeDasharray: `0.01 ${2 * length}`, stroke: '#f2c230', strokeWidth: 0 });
  tl.to(path, { stroke: '#292722', duration: 0.17 }, start - 0.09)
    .to(pulse, { strokeWidth: 42, duration: 0.13 }, start - 0.05)
    .to(pulse, { strokeDashoffset: -length, duration: 0.59, ease: 'power1.inOut' }, start)
    .to(pulse, { strokeWidth: 0, duration: 0.22 }, start + 0.59)
    .to(path, { stroke: '#aaa69d', duration: 0.39 }, start + 0.88);
});
for (const at of [7.13, 8.7]) {
  tl.to('#caret', { scale: 1.47, duration: 0.14, yoyo: true, repeat: 1, ease: 'sine.inOut' }, at);
}
tl.set('#terminal', { overflow: 'visible' }, 9.71)
  .to('#desk', { scale: 4.7, duration: 0.88, ease: 'expo.in' }, 9.71)
  .to('#caret', { scale: 10.5, duration: 0.32, ease: 'power3.in' }, 10.26);

// Transmission changes format, with the two corresponding CLI/provider pairs.
tl.from('#incoming', { yPercent: -100, ease: 'power4.out' }, 10.61)
  .from('#direction', { scale: 0, duration: 0.44, ease: 'back.out(1.7)' }, 10.82);
rise('#incoming .peer div:first-child', 10.72);
rise('#incoming .protocol div:first-child', 10.78);
rise('#outgoing .protocol div', 10.97);
rise('#outgoing .peer div:first-child', 11.08);
replace(all('#incoming .peer div'), 12.34);
replace(all('#incoming .protocol div'), 12.41);
replace(all('#outgoing .peer div'), 12.62);
for (const at of [10.94, 12.73]) {
  tl.fromTo('#direction svg', { y: -147 }, { y: 0, duration: 0.38, immediateRender: false }, at);
}
tl.to('#direction svg', { y: 147, ease: 'power2.in', duration: 0.23 }, 12.5);

// Re-stage the calc.py edit and check from the recorded Codex / DeepSeek run.
tl.from('#bench', { yPercent: 100, duration: 0.69, ease: 'power4.inOut' }, 14.56)
  .from('#edit', { y: 310, scale: 0.9, duration: 0.74 }, 14.92)
  .from('#context', { opacity: 0, y: 30 }, 15.24)
  .from('#op b', { scaleX: 0, ease: 'back.out(2)', duration: 0.39 }, 16.67)
  .to('#op', { scale: 1.6, duration: 0.22, ease: 'power2.in' }, 16.41)
  .to('#op', { color: '#70d28f', scale: 1, duration: 0.52 }, 16.65)
  .from('#run', { yPercent: 102, ease: 'power3.inOut' }, 17.01)
  .from('#test', { clipPath: 'inset(0 100% 0 0)', ease: 'steps(14)', duration: 0.56 }, 17.43)
  .from('#result', { opacity: 0, x: -20, duration: 0.27 }, 18.21)
  .from('#ok', { scale: 0, duration: 0.37, ease: 'back.out(1.8)' }, 18.21)
  .to('#edit > *', { opacity: 0, duration: 0.25 }, 19.91)
  .to('#edit', { scale: 2.15, y: -42, duration: 0.63, ease: 'power3.inOut' }, 19.77);
rise('#bench .headline div', 14.86);

// One request to alias demo, as recorded in docs/demo: 429 on A, then 200 on B.
const glyphs = {
  0: ['01110', '10001', '10001', '10001', '10001', '10001', '01110'],
  2: ['01110', '10001', '00001', '00010', '00100', '01000', '11111'],
  4: ['00010', '00110', '01010', '10010', '11111', '00010', '00010'],
  9: ['01110', '10001', '10001', '01111', '00001', '00010', '01100'],
};
const matrix = document.querySelector('#matrix');
for (let row = 0; row < 9; row++) {
  const digits = (status) => status.map((n) => glyphs[n][row - 1]).join('00');
  const a = digits([4, 2, 9]);
  const b = digits([2, 0, 0]);
  for (let x = 0; x < 41; x++) {
    const lamp = matrix.appendChild(document.createElement('i'));
    const col = x - 11;
    const red = a[col] === '1';
    const green = b[col] === '1';
    if (red) tl.to(lamp, { backgroundColor: '#ff7955', duration: 0.12 }, 20.84 + col * 0.014 + row * 0.013);
    if (red || green) {
      const flip = 22.97 + col * 0.024 + row * 0.021;
      tl.to(lamp, { scaleY: 0, duration: 0.11, ease: 'power1.in' }, flip)
        .set(lamp, { backgroundColor: green ? '#70d28f' : '#2c2a26' }, flip + 0.11)
        .to(lamp, { scaleY: 1, duration: 0.16 }, flip + 0.11);
    }
  }
}
rise('#retry .headline div', 20.51);
rise('#status div:first-child', 20.99);
replace(all('#status div'), 23.07);
tl.from('#matrix', { opacity: 0, scale: 1.48, duration: 0.64 }, 20.46)
  .from('#alias', { opacity: 0, y: 24 }, 21.16)
  .to('#counter > *', { opacity: 0, y: -75, duration: 0.34, ease: 'power2.in' }, 25.72);

// Travel from the selected Codex CLI tab to the dashboard's real copy action.
tl.set('#dashboard', { backgroundColor: '#1a1917' }, 26.08)
  .from('#app', { y: 890, duration: 0.87, ease: 'power4.out' }, 26.08)
  .from('#mouse', { opacity: 0, duration: 0.21 }, 27.08)
  .fromTo('#mouse', { x: 407, y: -571 }, { x: 0, y: 0, duration: 1.26, ease: 'power2.inOut' }, 27.05)
  .to('#mouse', { scale: 0.84, duration: 0.11, repeat: 1, yoyo: true }, 28.49)
  .to('#copy', { scale: 0.94, backgroundColor: '#e8b71c', duration: 0.11, repeat: 1, yoyo: true }, 28.49)
  .from('#toast', { opacity: 0, y: 16, duration: 0.27 }, 28.63)
  .to('#mouse', { x: 134, y: 100, opacity: 0, duration: 0.55 }, 29.13);
rise('#dashboard .headline div', 26.06);

// Expand the Copy key into the size of the Linux release, then iris down to the mark.
tl.fromTo('#package', { clipPath: 'circle(0px at 690px 932px)' }, { clipPath: 'circle(1600px at 690px 932px)', duration: 0.76, ease: 'power3.inOut' }, 31.16)
  .from('#size span', { y: 474, stagger: 0.079, duration: 0.73, ease: 'expo.out' }, 31.85)
  .from('#platform', { y: 28, opacity: 0 }, 32.29)
  .to('#package > *', { opacity: 0, scale: 0.85, duration: 0.31, ease: 'power2.in' }, 35.24)
  .fromTo('#package', { clipPath: 'circle(1140px at 960px 540px)' }, { clipPath: 'circle(0px at 960px 540px)', immediateRender: false, duration: 0.76, ease: 'expo.inOut' }, 35.35);
rise('#package .headline div', 31.7);
tl.set('#brand', { backgroundColor: 'transparent' }, 0)
  .from('#mark', { scale: 0, rotation: -90, duration: 0.61, ease: 'back.out(1.25)' }, 35.83)
  .from('#mark', { x: 478, duration: 0.82, ease: 'expo.inOut' }, 36.33)
  .from('#lockup', { y: 75, duration: 0.84, ease: 'power3.inOut' }, 36.33)
  .from('#name', { clipPath: 'inset(0 100% 0 0)', x: 185, duration: 0.87, ease: 'expo.inOut' }, 36.52)
  .from('#install', { opacity: 0, y: 42, duration: 0.57 }, 37.18);
for (const at of [37.98, 38.91, 39.84]) {
  tl.to('#install i', { opacity: 0, duration: 0.08, repeat: 1, yoyo: true, repeatDelay: 0.32 }, at);
}
tl.set('#brand', { opacity: 1 }, 40.5);
window.__timelines = window.__timelines || {};
window.__timelines.main = tl;
tl.seek(0);
