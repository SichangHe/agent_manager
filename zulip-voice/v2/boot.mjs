/**
 * The stable page shell. It never reloads the page to update the app: it loads the new app modules into the running page and hands over to them,
 * so the microphone and audio permissions (which iOS Safari re-asks after a reload, and only inside a tap) survive. See `design.md`, "Live update".
 * Keep this file tiny and stable: a running page keeps the boot it started with, so a change here only reaches pages that reload.
 * - `kept`: live resources that outlive an app version (microphone stream and context, unlocked `<audio>` elements, loaded keyword scripts).
 * - scope: every timer, animation frame and event listener registered while a version runs is recorded and removed when it stops, so nothing runs twice.
 * - an app module exports `start({kept, handoff, host})` -> `{stop() -> handoff, idle() -> bool}`.
 */
const real = {...Object.fromEntries(['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval', 'requestAnimationFrame', 'cancelAnimationFrame'].map(n => [n, globalThis[n].bind(globalThis)])), add: EventTarget.prototype.addEventListener, remove: EventTarget.prototype.removeEventListener};
const newScope = () => ({timers: new Set(), intervals: new Set(), frames: new Set(), listeners: []});
let scope = newScope();
const capture = options => typeof options === 'object' ? !!options?.capture : !!options;

globalThis.setTimeout = (fn, ms, ...args) => { const s = scope, id = real.setTimeout(typeof fn === 'function' ? (...a) => { s.timers.delete(id); return fn(...a); } : fn, ms, ...args); s.timers.add(id); return id; };
globalThis.setInterval = (fn, ms, ...args) => { const id = real.setInterval(fn, ms, ...args); scope.timers.add(id); scope.intervals.add(id); return id; };
globalThis.clearTimeout = globalThis.clearInterval = id => { real.clearTimeout(id); scope.timers.delete(id); scope.intervals.delete(id); };
globalThis.requestAnimationFrame = fn => { const s = scope, id = real.requestAnimationFrame(t => { s.frames.delete(id); fn(t); }); s.frames.add(id); return id; };
globalThis.cancelAnimationFrame = id => { real.cancelAnimationFrame(id); scope.frames.delete(id); };
EventTarget.prototype.addEventListener = function (type, fn, options) {
  if (fn && !options?.once) scope.listeners.push([this, type, fn, options]);   // a once-listener removes itself
  return real.add.call(this, type, fn, options);
};
EventTarget.prototype.removeEventListener = function (type, fn, options) {
  const i = scope.listeners.findLastIndex(l => l[0] === this && l[1] === type && l[2] === fn && capture(l[3]) === capture(options));
  if (i >= 0) scope.listeners.splice(i, 1);
  return real.remove.call(this, type, fn, options);
};
function dispose(s) {
  for (const id of s.timers) real.clearTimeout(id);   // clears intervals too
  for (const id of s.frames) real.cancelAnimationFrame(id);
  for (const [target, type, fn, options] of s.listeners) real.remove.call(target, type, fn, options);
  s.timers.clear(); s.intervals.clear(); s.frames.clear(); s.listeners.length = 0;
}

const kept = {};
const tag = () => document.querySelector('script[data-app]');
const abs = rel => new URL(rel, document.baseURI).href;
let mod = null, app = null, busy = false, failedUrl = '', running = {app: abs(tag().dataset.app), css: document.querySelector('link[rel=stylesheet]')};
const host = {swap, stats: () => ({timers: scope.timers.size, intervals: scope.intervals.size, frames: scope.frames.size, listeners: scope.listeners.length}), kept};
globalThis.__boot = host;

/** Nodes the app owns; the `<audio>` elements and scripts belong to `kept` and the page. */
const appNodes = () => [...document.body.children].filter(n => !['AUDIO', 'SCRIPT'].includes(n.tagName));

/** Loads the newest build next to the running one without touching it; `{ok: false}` leaves everything as it was. */
async function prepare() {
  const html = await (await fetch('index.html?t=' + Date.now(), {cache: 'no-store'})).text();
  const doc = new DOMParser().parseFromString(html, 'text/html'), t = doc.querySelector('script[data-app]');
  if (!t) return {ok: false, error: 'new index.html has no app'};
  const url = abs(t.dataset.app);
  if (url === running.app) return {ok: false, error: 'already the newest'};
  if (url === failedUrl) return {ok: false, error: 'this build failed to start before'};
  if (kept.kwsBase && abs(t.dataset.kws) !== kept.kwsBase) return {ok: false, error: 'keyword assets changed: needs a reload'};   // their scripts cannot load twice in one page
  const next = await import(url);
  const css = doc.querySelector('link[rel=stylesheet]'), link = document.createElement('link');
  Object.assign(link, {rel: 'stylesheet', href: abs(css.getAttribute('href'))});
  await new Promise((resolve, reject) => { link.onload = resolve; link.onerror = () => reject(Error('stylesheet failed')); document.head.append(link); }).catch(e => { link.remove(); throw e; });
  const nodes = [...doc.body.children].filter(n => !['AUDIO', 'SCRIPT'].includes(n.tagName)).map(n => document.importNode(n, true));
  return {ok: true, url, next, link, nodes};
}

/** Swaps to the newest build when the running app is idle. Never throws: `{ok: true}` (the caller's version is gone), `{ok: false, busy}` or `{ok: false, error}` (still running). */
async function swap() {
  if (busy) return {ok: false, error: 'swap in progress'};
  busy = true;
  try {
    const p = await prepare().catch(error => ({ok: false, retry: true, error: String(error?.message ?? error)}));   // a fetch or import that failed (offline, a deploy in progress) is tried again; the others are final
    if (!p.ok) return p;
    if (!app.idle()) { p.link.remove(); return {ok: false, busy: true}; }
    const old = {mod, app, scope, nodes: appNodes(), css: running.css, url: running.app};
    const handoff = old.app.stop();
    dispose(old.scope);
    for (const n of old.nodes) n.remove();
    document.body.prepend(...p.nodes); old.css.remove();
    try {
      await run(p.next, handoff);
      running = {app: p.url, css: p.link};
      return {ok: true};
    } catch (error) {
      console.error('app swap failed, restoring the running version', error);
      failedUrl = p.url; handoff.restored = 'new version failed to start: ' + String(error?.message ?? error);   // the restored version reports it: the caller of `swap` is gone
      dispose(scope);
      for (const n of appNodes()) n.remove();
      document.body.prepend(...old.nodes); p.link.remove(); document.head.append(old.css);
      try { await run(old.mod, handoff); return {ok: false, error: handoff.restored}; }
      catch (again) { console.error('restoring failed, reloading', again); location.reload(); return {ok: false, error: 'reloading'}; }
    }
  } finally { busy = false; }
}

async function run(next, handoff) {
  scope = newScope();
  app = await next.start({kept, handoff, host});
  mod = next;
}

await run(await import(abs(tag().dataset.app)), null);
