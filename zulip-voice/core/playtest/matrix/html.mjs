#!/usr/bin/env node
// Builds the self-contained HTML page: node html.mjs OUT_DIR PAGE.html [browser.json ...] [--sessions sessions.json]
// OUT_DIR holds matrix.json and final.json (gen.mjs, judge.mjs, final.mjs). Browser files come from v2/test/interruptions.mjs, sessions from v2/test/sessions.mjs.
import {readFileSync, writeFileSync} from 'node:fs';
import {FINDINGS, SESSION_TEXT, TOP} from './page-text.mjs';

const args = process.argv.slice(2), out = args[0], page = args[1];
const si = args.indexOf('--sessions'), sessions = si > 0 ? JSON.parse(readFileSync(args[si + 1], 'utf8')) : {};
const browserFiles = args.slice(2, si > 0 ? si : undefined);
const m = JSON.parse(readFileSync(`${out}/matrix.json`, 'utf8')), fin = JSON.parse(readFileSync(`${out}/final.json`, 'utf8'));
const browser = {}; for (const f of browserFiles) { const j = JSON.parse(readFileSync(f, 'utf8')); for (const [k, v] of Object.entries(j)) if (!v.error) browser[k] = {...v, by: f.includes('firefox') || f.includes('_ff') ? 'firefox' : 'chromium'}; }
const esc = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
const sec = ms => (ms / 1000).toFixed(ms % 1000 ? 2 : 1).replace(/\.?0+$/, '') + ' s';
const off = dt => (dt >= 0 ? '+' : '') + dt;

/** The short ordered timeline of a core cell. */
function short(k) {
  const L = [], seenPulse = new Set();
  for (const i of k.during) L.push(['before', `${i.text} ${i.endsMs === null ? '(running)' : i.how === 'cut' ? '(cut at ' + off(i.endsMs) + ')' : i.how === 'paused' ? '(paused at ' + off(i.endsMs) + ')' : '(ends ' + off(i.endsMs) + ')'}`]);
  for (const e of k.events) {
    if (e.who === 'END' || (e.who === 'SOUND' && e.text === 'ended') || /^(next chunk|asks the shell)/.test(e.text) || e.who === 'CORE' || e.who === 'log') continue;
    if (e.who === 'HUMAN' && e.dt === 0) continue;
    let t = e.text.replace(/^earcon /, 'beep ').replace(/says "Reading: play.*/, 'says the long help (13.6 s)').replace(/^says "/, 'says "').replace(/ unread chunk\(s\) left \((core Play|shell autoplay)\)/, ' unread left');
    if (/PulseInput|PulseCommand/.test(e.text)) { if (seenPulse.has(e.text)) continue; seenPulse.add(e.text); t = 'keep-alive pulse (every 5 s)'; }
    if (e.who === 'READ' && /^finished/.test(e.text)) t = 'reading finishes';
    L.push([off(e.dt), `${e.who === 'STOP' ? 'CUT: the sound playing' : e.who === 'READ' || e.who === 'SOUND' ? t : e.who + ' ' + t}`]);
  }
  if (k.lost.length && !L.some(l => l[1] === 'x')) L.push(['lost', k.lost.slice(0, 2).join(' | ')]);
  return L.slice(0, 9);
}
const tokens = (list, kind) => {
  const t = [];
  for (const e of list) {
    let x = null;
    if (kind === 'core') {
      if (e.dt < 0 || e.dt > 8600) continue;
      if (e.who === 'SOUND' && /^earcon/.test(e.text)) x = e.text.toLowerCase();
      else if (e.who === 'SOUND' && /^says "Now on/.test(e.text)) x = 'announce';
      else if (e.who === 'SOUND' && /^says/.test(e.text)) x = 'prompt';
      else if (e.who === 'SOUND' && /^urgent/.test(e.text)) x = 'urgent';
      else if (e.who === 'STOP') x = 'cut';
      else if (e.who === 'READ' && /^paused/.test(e.text)) x = 'pause';
      else if (e.who === 'READ' && /^(starts|resumes)/.test(e.text)) x = 'play';
    } else {
      if (e.dt < 0 || e.dt > 8600) continue;
      if (/^earcon \[/.test(e.what)) continue;
      if (/^earcon/.test(e.what)) x = e.what.toLowerCase().replace('pulseinput', 'pulseinput');
      else if (/^say "Now on/.test(e.what)) x = 'announce';
      else if (/^say "/.test(e.what)) x = 'prompt';
      else if (/^CUT/.test(e.what)) x = 'cut';
      else if (e.what === 'reading: paused') x = 'pause';
      else if (e.what === 'reading: playing' || e.what === 'reading: loading') x = 'play';
    }
    if (x && t[t.length - 1] !== x) t.push(x);
  }
  return t;
};
const has = (k, c) => c.some(x => k[0] === x);

const ROWAT = {};
for (const r of m.rows) ROWAT[r.id] = r.T - r.anchorT;
const counts = {right: 0, wrong: 0, debatable: 0};
for (const f of Object.values(fin)) counts[f.verdict]++;
const cellHtml = (r, c) => {
  const key = `${r.id}/${c.id}`, k = m.cells[key], f = fin[key];
  const lines = short(k).map(([a, b]) => `<li><b>${esc(a)}</b> ${esc(b)}</li>`).join('');
  const b = browser[key];
  return `<td class="v-${f.verdict}" data-label="${esc(c.label)}"><div class="cap"><span class="dot"></span>${esc(c.label)} <em>${f.verdict}</em>${b ? ' <span class="chk" title="checked in the browser">browser</span>' : ''}</div><ol>${lines}</ol><p class="why">${esc(f.reason)}</p></td>`;
};
const table = `<table><thead><tr><th>the app is</th>${m.cols.map(c => `<th>${esc(c.label)}</th>`).join('')}</tr></thead><tbody>${m.rows.map(r => `<tr><th scope="row">${esc(r.label)}<small>human acts ${sec(ROWAT[r.id] ?? 0)} into it</small></th>${m.cols.map(c => cellHtml(r, c)).join('')}</tr>`).join('')}</tbody></table>`;

const topHtml = TOP.map(t => { const k = m.cells[t.cell]; const b = browser[t.cell]; return `<section class="card v-wrong"><h3>${esc(t.title)} <code>${esc(t.cell)}</code></h3><p>${esc(t.what)}</p><ol>${short(k).map(([a, b]) => `<li><b>${esc(a)}</b> ${esc(b)}</li>`).join('')}</ol>${t.browser ? `<p class="br"><b>Browser:</b> ${esc(t.browser)}</p>` : ''}</section>`; }).join('');

// shell check: same cell, core vs browser
const rowsB = Object.keys(browser).sort().map(key => {
  const k = m.cells[key]; if (!k) return '';
  const ct = tokens(k.events, 'core'), bt = tokens(browser[key].events, 'browser');
  const norm = a => a.filter(x => !/^earcon (pulse|done|empty)$/.test(x) || true);
  const same = JSON.stringify(ct) === JSON.stringify(bt);
  return `<tr class="${same ? 'same' : 'diff'}"><td><code>${key}</code> <small>${browser[key].by}</small></td><td>${same ? 'same' : 'differs'}</td><td>${esc(ct.join(' → ') || 'nothing')}</td><td>${esc(bt.join(' → ') || 'nothing')}</td></tr>`;
}).join('');
const nSame = Object.keys(browser).filter(key => m.cells[key] && JSON.stringify(tokens(m.cells[key].events, 'core')) === JSON.stringify(tokens(browser[key].events, 'browser'))).length;

const sessHtml = Object.entries(SESSION_TEXT).map(([name, s]) => {
  const d = sessions[name]; const ev = d?.events ?? [];
  const lines = ev.filter(e => !/^(thread|suspended|session closed|session open|waiting sound off)/.test(e.what)).map(e => `<li><b>${(e.t / 1000).toFixed(1)}</b> ${esc(e.what)}</li>`).join('');
  return `<section class="card"><h3>${esc(s.title)}</h3><p>${esc(s.story)}</p><ul class="find">${s.findings.map(f => `<li class="${f[0]}"><b>${f[0] === 'bad' ? 'Problem' : f[0] === 'ok' ? 'Fine' : 'Note'}.</b> ${esc(f[1])}</li>`).join('')}</ul><details><summary>timeline (seconds)</summary><ol class="tl">${lines}</ol></details></section>`;
}).join('');

const css = `:root{--bg:#fbfaf7;--fg:#1d1d1b;--mut:#6b6a63;--card:#fff;--line:#e2dfd6;--right:#e3f3e6;--rightb:#2f8f46;--wrong:#fbe3e1;--wrongb:#c43b31;--deb:#fff1d6;--debb:#b7791f;--code:#f1efe8}
@media (prefers-color-scheme:dark){:root:not([data-theme=light]){--bg:#161614;--fg:#ecebe6;--mut:#a09f96;--card:#1f1f1c;--line:#34332e;--right:#18301f;--rightb:#4cc16a;--wrong:#3a1c1a;--wrongb:#ff7b70;--deb:#35290f;--debb:#e3b04b;--code:#2a2925}}
:root[data-theme=dark]{--bg:#161614;--fg:#ecebe6;--mut:#a09f96;--card:#1f1f1c;--line:#34332e;--right:#18301f;--rightb:#4cc16a;--wrong:#3a1c1a;--wrongb:#ff7b70;--deb:#35290f;--debb:#e3b04b;--code:#2a2925}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--fg);font:16px/1.5 system-ui,-apple-system,Segoe UI,sans-serif}
main{max-width:1500px;margin:0 auto;padding:16px}h1{font-size:1.5rem;margin:.2em 0}h2{font-size:1.25rem;margin:2em 0 .5em;border-top:1px solid var(--line);padding-top:1em}h3{font-size:1rem;margin:.2em 0}
p,li{max-width:70ch}small,.mut{color:var(--mut)}code{background:var(--code);padding:1px 5px;border-radius:4px;font-size:.85em}
.pills span{display:inline-block;padding:2px 10px;border-radius:99px;margin:0 6px 6px 0;border:1px solid;font-weight:600}.p-right{background:var(--right);border-color:var(--rightb)}.p-wrong{background:var(--wrong);border-color:var(--wrongb)}.p-debatable{background:var(--deb);border-color:var(--debb)}
.card{background:var(--card);border:1px solid var(--line);border-left:5px solid var(--line);border-radius:8px;padding:10px 14px;margin:10px 0}.card.v-wrong{border-left-color:var(--wrongb)}
ol,ul{padding-left:1.1em;margin:.3em 0}ol li{margin:.1em 0;list-style:none;padding-left:0}ol li b{display:inline-block;min-width:3.4em;font-variant-numeric:tabular-nums;color:var(--mut);font-weight:600}
table{border-collapse:collapse;width:100%;font-size:.8rem}th,td{border:1px solid var(--line);vertical-align:top;padding:6px;text-align:left}thead th{position:sticky;top:0;background:var(--bg)}tbody th{min-width:9em;background:var(--bg)}tbody th small{display:block;font-weight:400}
td.v-right{background:var(--right)}td.v-wrong{background:var(--wrong)}td.v-debatable{background:var(--deb)}td .cap{display:none}td ol{padding:0;margin:0}td .why{margin:.4em 0 0;color:var(--mut);font-size:.75rem}
.br{color:var(--mut)}.find li{margin:.3em 0}.find li.bad b{color:var(--wrongb)}.find li.ok b{color:var(--rightb)}.find li.note b{color:var(--debb)}
.tl{font-size:.8rem}.chk{font-size:.65rem;border:1px solid var(--rightb);border-radius:4px;padding:0 4px}
table.sc td{font-size:.8rem}tr.diff td:nth-child(2){color:var(--debb);font-weight:700}tr.same td:nth-child(2){color:var(--rightb)}
.wide{overflow-x:auto}
@media (max-width:1000px){table,thead,tbody,tr,th,td{display:block;width:100%}thead{display:none}tbody tr{border:1px solid var(--line);border-radius:8px;margin:14px 0;overflow:hidden}tbody th{font-size:.95rem;position:static}td{border:0;border-top:1px solid var(--line)}td .cap{display:block;font-weight:600;margin-bottom:.2em}td .cap em{font-style:normal;margin-left:.4em;text-transform:uppercase;font-size:.7rem;color:var(--mut)}table.sc,table.sc tbody,table.sc tr,table.sc td{display:block}table.sc tr{border:1px solid var(--line);margin:8px 0;padding:4px 8px}table.sc td{border:0;padding:2px 0}}
@media (min-width:1001px){td .cap{display:none}}`;
const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Interruption Matrix</title><style>${css}</style></head><body><main>
<h1>What gets interrupted, and what does not</h1>
<p class="mut">Voice core ${esc(FINDINGS.core)}, ${esc(FINDINGS.date)}. ${m.rows.length} app states times ${m.cols.length} human actions = ${Object.keys(m.cells).length} cells. Each cell is the ordered timeline from the real core, with times in ms from the human's action. Standard used: the human's speech always wins immediately, nothing is lost, nothing talks over them.</p>
<div class="pills"><span class="p-right">${counts.right} right</span><span class="p-wrong">${counts.wrong} wrong</span><span class="p-debatable">${counts.debatable} debatable</span></div>
<p>${FINDINGS.how.map(esc).join(' ')}</p>
<h2>The worst cells</h2>${topHtml}
<h2>Playtests in the browser</h2><p class="mut">${esc(FINDINGS.sessionsNote)}</p>${sessHtml}
<h2>The full matrix</h2><p class="mut">Green: right. Red: wrong (checked by hand against the timeline). Yellow: debatable. A "before" line is what was playing when the human acted.</p><div class="wide">${table}</div>
<h2>Core versus browser</h2><p class="mut">${esc(FINDINGS.shell)} ${nSame} of ${Object.keys(browser).length} sampled cells show the same ordered events in the first 8.6 s.</p><table class="sc"><thead><tr><th>cell</th><th></th><th>core</th><th>browser</th></tr></thead><tbody>${rowsB}</tbody></table>
<h2>Questions for you</h2><ul>${FINDINGS.questions.map(q => `<li>${esc(q)}</li>`).join('')}</ul>
</main></body></html>`;
writeFileSync(page, html);
console.log(`${page}: ${html.length} bytes; right ${counts.right}, wrong ${counts.wrong}, debatable ${counts.debatable}; browser cells ${Object.keys(browser).length} (${nSame} same)`);
