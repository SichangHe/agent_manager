/**
 * Runs the built page in a headless browser against a `fake-zulip.mjs`. No real Zulip, relay or microphone is involved.
 * The page believes its Zulip is `https://zulip.test`; the browser's requests to it are answered in-process by the fake (`context.route`),
 * so no certificate is needed and a fault can cut or hold a request exactly. Audio comes from this server: `/_audio/<ms>.wav` is `ms` of real silence,
 * played by the page's real `<audio>` elements.
 */
import {createServer} from 'node:http';
import {readFile} from 'node:fs/promises';
import {extname, resolve} from 'node:path';
import {IDS, deadLinks, parseValue} from './fake-zulip.mjs';

const pw = (await import(process.env.PLAYWRIGHT_MODULE || 'playwright')).default;
const SITE = 'https://zulip.test';
export const ACCOUNT = {site: SITE, email: 'human@test', key: 'fake-key', humanId: IDS.HUMAN, botId: IDS.BOT, streamId: IDS.AMH, relayStreamId: IDS.RELAY};
export const sleep = ms => new Promise(r => setTimeout(r, ms));
const TYPES = {'.html': 'text/html', '.mjs': 'text/javascript', '.js': 'text/javascript', '.css': 'text/css', '.wasm': 'application/wasm', '.txt': 'text/plain'};

/** `ms` of 8 kHz 8-bit mono silence as a WAV. */
function silentWav(ms) {
  const n = Math.round(ms * 8), head = Buffer.alloc(44);
  head.write('RIFF', 0); head.writeUInt32LE(36 + n, 4); head.write('WAVEfmt ', 8); head.writeUInt32LE(16, 16); head.writeUInt16LE(1, 20); head.writeUInt16LE(1, 22);
  head.writeUInt32LE(8000, 24); head.writeUInt32LE(8000, 28); head.writeUInt16LE(1, 32); head.writeUInt16LE(8, 34); head.write('data', 36); head.writeUInt32LE(n, 40);
  return Buffer.concat([head, Buffer.alloc(n, 0x80)]);
}

/** Serves the build directory `dist` and the silent clips (with Range support: media elements need it). */
export async function serve(dist) {
  const server = createServer(async (req, res) => {
    const path = req.url.split('?')[0].replace(/\/$/, '/index.html');
    const clip = /^\/_audio\/(\d+)\.wav$/.exec(path);
    try {
      const q = new URL(req.url, 'http://x').searchParams;
      if (clip && Number(q.get('n')) <= (deadLinks.get(q.get('world')) ?? 0)) res.writeHead(403).end();   // an expired link
      else if (clip) {
        const body = silentWav(Number(clip[1])), range = /bytes=(\d+)-(\d*)/.exec(req.headers.range ?? '');
        const [a, b] = range ? [Number(range[1]), Math.min(body.length - 1, range[2] ? Number(range[2]) : Infinity)] : [0, body.length - 1];
        res.writeHead(range ? 206 : 200, {'Content-Type': 'audio/wav', 'Accept-Ranges': 'bytes', 'Content-Length': b - a + 1, ...(range ? {'Content-Range': `bytes ${a}-${b}/${body.length}`} : {})}).end(body.subarray(a, b + 1));
      } else {
        if (server.pageMs && path === '/index.html') await sleep(server.pageMs);
        const body = await readFile(resolve(dist, '.' + path));   // before the headers: a missing file is a 404, not a crash of the whole test run
        res.writeHead(200, {'Content-Type': TYPES[extname(path)] ?? 'application/octet-stream', 'Cache-Control': 'no-store'}).end(body);
      }
    } catch { res.writeHead(404).end(); }
  });
  await new Promise(r => server.listen(0, '127.0.0.1', r));
  return {url: `http://127.0.0.1:${server.address().port}/`, slowPage: ms => { server.pageMs = ms; }, close: () => new Promise(r => server.close(r))};
}

const CORS = {'access-control-allow-origin': '*', 'access-control-allow-headers': 'authorization, content-type', 'access-control-allow-methods': 'GET, POST, DELETE', 'access-control-expose-headers': 'x-ratelimit-remaining, retry-after'};
async function answer(fake, route) {
  const req = route.request(), url = new URL(req.url());
  if (req.method() === 'OPTIONS') return route.fulfill({status: 204, headers: CORS});
  const fields = {}, add = (k, v) => { fields[k] = parseValue(k, v); };
  for (const [k, v] of url.searchParams) add(k, v);
  if (!(req.headers()['content-type'] ?? '').startsWith('multipart')) for (const [k, v] of new URLSearchParams(req.postData() ?? '')) add(k, v);   // an upload's fields do not matter
  const r = await fake.handle(req.method(), url.pathname.replace(/^\/api\/v1\//, ''), fields);
  if (r.abort) return route.abort('connectionfailed');
  await route.fulfill({status: r.status, headers: {...CORS, 'content-type': 'application/json', ...(r.status === 429 ? {'retry-after': String(r.body['retry-after'])} : {})}, body: JSON.stringify(r.body)});
}

/** Opens the page on `dist` (served by `srv`) as the human against `fake`. `prefs` seeds localStorage. Returns helpers; `close()` ends the browser. */
/** Firefox on the desktop: autoplay allowed, a fake microphone with no permission prompt. */
export const FIREFOX_PREFS = {'media.autoplay.default': 0, 'media.navigator.streams.fake': true, 'media.navigator.permission.disabled': true};

export async function openApp({srv, fake, prefs = {}, fakeMic = false, phone = false, trackTimers = false, installed = false, browserName = process.env.BROWSER || 'chromium'}) {
  // a tone counts as speech that never ends: a test says which of the two it wants
  if (![false, 'tone', 'silent'].includes(fakeMic)) throw Error(`fakeMic: 'tone' or 'silent', not ${fakeMic}`);
  fake.setOrigin?.(srv.url);
  const browser = await pw[browserName].launch({headless: true, args: browserName === 'chromium' ? ['--autoplay-policy=no-user-gesture-required'] : [], ...(browserName === 'firefox' ? {firefoxUserPrefs: FIREFOX_PREFS} : {})});
  const context = await browser.newContext({serviceWorkers: installed ? 'allow' : 'block',   // a page behind a service worker hides its requests from `route` below, which is the fake Zulip
    ...(browserName === 'webkit' ? pw.devices['iPhone 14'] : browserName === 'firefox' ? {viewport: phone ? {width: 390, height: 844} : {width: 1280, height: 800}} : {viewport: {width: 390, height: 844}})});
  await context.route(SITE + '/**', route => answer(fake, route).catch(() => {}));   // a page closed mid-request makes fulfil throw
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push('pageerror: ' + e.message));
  if (!fakeMic && browserName === 'firefox') await page.addInitScript(() => {   // Firefox's fake device beeps without end, which the page hears as speech: a stream of silence instead
    Object.defineProperty(MediaDevices.prototype, 'getUserMedia', {configurable: true, value: async () => { const c = new AudioContext(), d = c.createMediaStreamDestination(), o = c.createOscillator(), g = c.createGain(); g.gain.value = 0; o.connect(g).connect(d); o.start(); return d.stream; }});
  });
  // Chromium with no fake microphone: a host without one, as on CI (Linux: NotFoundError at once). On macOS headless Chromium has no microphone permission and
  // getUserMedia never settles; with the recorder's AudioContext open meanwhile, Chromium keeps every <audio> at HAVE_METADATA (no canplay), so reading never
  // started (seen on a Mac: pauseSuspendsEverythingUntilCommandResume, dailyUrgentWhileReading). Reproduced with a bare page: AudioContext + pending getUserMedia
  if (!fakeMic && browserName === 'chromium') await page.addInitScript(() => {
    Object.defineProperty(MediaDevices.prototype, 'getUserMedia', {configurable: true, value: async () => { throw new DOMException('Requested device not found', 'NotFoundError'); }});
  });
  if (fakeMic) await page.addInitScript(silent => {   // a live stream (no microphone here), a tone (heard as speech that never ends) unless `fakeMic === 'silent'`: after a dictation whether the page hears the tone depends on its noise-floor timing, which made the urgent scenario fail 1 in 6 in WebKit; `window.__gum` counts the permission requests. A microphone opened again is as loud as the test last made it: else one it had silenced talks again
    window.__gum = 0;
    Object.defineProperty(MediaDevices.prototype, 'getUserMedia', {configurable: true, value: async (constraints) => { window.__gum++; window.__gumConstraints = constraints; const c = new AudioContext(), d = c.createMediaStreamDestination(), o = c.createOscillator(), g = c.createGain(); g.gain.value = window.__micGain?.gain.value ?? (silent ? 0.0002 : 1); window.__micGain = g; o.connect(g).connect(d); o.start(); return d.stream; }});
  }, fakeMic === 'silent');
  if (trackTimers) await page.addInitScript(() => {   // every interval the page has really running, whoever set it: `window.__intervals.size`
    const live = window.__intervals = new Set(), set = window.setInterval.bind(window), clear = window.clearInterval.bind(window);
    window.setInterval = (...a) => { const id = set(...a); live.add(id); return id; };
    window.clearInterval = window.clearTimeout = id => { clear(id); live.delete(id); };   // either clears either kind
  });
  await page.addInitScript(({account, prefs}) => {
    if (localStorage.getItem('seeded')) return;
    localStorage.setItem('seeded', '1'); localStorage.setItem('zulip-voice-account', JSON.stringify(account));
    for (const [k, v] of Object.entries({'voice2-channels': [], 'voice2-kws': false, ...prefs})) localStorage.setItem(k, JSON.stringify(v));
  }, {account: ACCOUNT, prefs});
  await page.goto(srv.url);
  const app = {
    page, errors, close: () => browser.close(),
    /** Polls `fn(arg)` in the page until truthy; on timeout throws with `what` and the page's debug timeline tail. */
    async waitFor(what, fn, arg, timeoutMs = 15000) {
      const start = Date.now();
      for (;; await sleep(50)) {
        if (await page.evaluate(fn, arg)) return Date.now() - start;
        if (Date.now() - start > timeoutMs) throw Error(`timeout waiting for ${what}\n` + (await app.log()).split("\n").slice(-Number(process.env.LOG_TAIL || 25)).join('\n'));
      }
    },
    log: () => page.evaluate(() => window.__voice.log.text()),
    logCount: async re => [...(await app.log()).matchAll(new RegExp(re, 'g'))].length,
    waitLog: (re, timeoutMs) => app.waitFor(`log line /${re}/`, re => new RegExp(re).test(window.__voice.log.text()), String(re.source ?? re), timeoutMs),
    player: () => page.evaluate(() => window.__voice.player.snapshot()),
    /** What Enter does on a desktop keyboard (touch devices have no Enter-to-send). */
    submit: () => page.evaluate(() => document.getElementById('composer').requestSubmit()),
    /** The first tap: unlocks audio like a person's first touch. */
    unlock: () => page.locator('#feed').click(),
    unreadIds: () => page.evaluate(() => [...document.querySelectorAll('.msg.unread')].map(e => Number(e.dataset.id))),
    /** Thread names with their unread badge, in list order (the picker). */
    threads: async () => { await page.evaluate(() => document.getElementById('agent').click()); const list = await page.evaluate(() => [...document.querySelectorAll('#topics li')].map(li => ({name: li.querySelector('.name').textContent, unread: Number(li.querySelector('.badge')?.textContent ?? 0)}))); await page.keyboard.press('Escape'); return list; },
  };
  return app;
}
