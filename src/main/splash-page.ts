/**
 * The launch window's page, built as one string: nothing to read from disk, no script, so it can show
 * at once. The theme is part of the page (no light flash in dark mode). Progress is set from the main
 * process with progressScript().
 */

const COLORS = {
  light: { bg: '#fafaf8', text: '#18201b', muted: '#5f6b63', track: '#e6e8e4', accent: '#15803d' },
  dark: { bg: '#0e110f', text: '#e7ece8', muted: '#8e9a92', track: '#262c28', accent: '#3fcf8e' }
} as const

/** The Finora F of the brand kit (assets/brand/mark-dark.svg, mark-light.svg): paths and colours as supplied. */
const F_BODY = 'M216 800 L256 416 C268 302 356 225 465 225 H804 C780 324 738 376 654 376 H514 C414 376 350 450 332 550 L327 648 C367 605 420 583 482 583 L458 694 C441 762 397 800 337 800 Z'
const F_ACCENT = 'M327 648 C335 518 402 438 494 438 H760 C730 530 686 583 615 583 H455 C399 583 354 609 327 648 Z'
const MARK = { light: { body: '#063B32', accent: '#39966A' }, dark: { body: '#F8F4E8', accent: '#94D5A5' } } as const

/** The first bar position and text, before the main process sends the first update. */
const FIRST_PERCENT = 6
const FIRST_TEXT = 'Starting…'

export function splashHtml(dark: boolean): string {
  const c = COLORS[dark ? 'dark' : 'light']
  const m = MARK[dark ? 'dark' : 'light']
  return `<!doctype html>
<html lang="en" class="${dark ? 'dark' : 'light'}" style="background:${c.bg}">
<head>
<meta charset="UTF-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<meta name="color-scheme" content="${dark ? 'dark' : 'light'}">
<title>Kasboek</title>
<style>
:root { --bg: ${c.bg}; --text: ${c.text}; --muted: ${c.muted}; --track: ${c.track}; --accent: ${c.accent}; color-scheme: ${dark ? 'dark' : 'light'}; }
html, body { margin: 0; height: 100%; background: var(--bg); color: var(--text); font-family: 'Segoe UI', system-ui, -apple-system, sans-serif; -webkit-user-select: none; user-select: none; cursor: default; }
body { display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 18px; -webkit-app-region: drag; }
.logo { display: flex; align-items: center; gap: 12px; }
.name { font-family: Georgia, 'Times New Roman', serif; font-size: 28px; font-weight: 600; letter-spacing: -0.01em; }
svg { animation: breathe 2.4s ease-in-out infinite; }
@keyframes breathe { 0%, 100% { opacity: 1; } 50% { opacity: 0.55; } }
.bar { position: relative; width: 240px; height: 6px; border-radius: 6px; background: var(--track); overflow: hidden; }
.fill { position: absolute; inset: 0 auto 0 0; width: ${FIRST_PERCENT}%; border-radius: 6px; background: var(--accent); transition: width 0.35s ease; }
.shine { position: absolute; inset: 0; background: linear-gradient(90deg, transparent, rgba(255,255,255,0.45), transparent); width: 40%; animation: shine 1.3s ease-in-out infinite; }
@keyframes shine { from { transform: translateX(-100%); } to { transform: translateX(260%); } }
.step { font-size: 13px; color: var(--muted); min-height: 18px; }
@media (prefers-reduced-motion: reduce) { svg, .shine { animation: none !important; } .fill { transition: none; } }
</style>
</head>
<body>
<div class="logo" aria-hidden="true">
<svg width="36" height="35" viewBox="216 225 588 575"><path fill="${m.body}" d="${F_BODY}" /><path fill="${m.accent}" d="${F_ACCENT}" /></svg>
<span class="name">Kasboek</span>
</div>
<div class="bar" role="progressbar" aria-label="Loading Kasboek" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${FIRST_PERCENT}">
<div class="fill" id="fill"><div class="shine"></div></div>
</div>
<div class="step" id="step">${FIRST_TEXT}</div>
</body>
</html>`
}

/** The address that loads the page. */
export function splashUrl(dark: boolean): string {
  return 'data:text/html;charset=utf-8,' + encodeURIComponent(splashHtml(dark))
}

/** Sets the bar and the text in the loaded page. Runs through executeJavaScript, so the page needs no script of its own. */
export function progressScript(fraction: number, text: string): string {
  const pct = Math.max(FIRST_PERCENT, Math.min(100, Math.round(fraction * 100)))
  return `(function () {
  var fill = document.getElementById('fill'), step = document.getElementById('step'), bar = document.querySelector('.bar');
  if (fill) fill.style.width = '${pct}%';
  if (bar) bar.setAttribute('aria-valuenow', '${pct}');
  if (step) step.textContent = ${JSON.stringify(text)};
})()`
}

/** Resolves when the page has produced two frames, i.e. the person can really see it. */
export const PAINTED_SCRIPT = 'new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))'
