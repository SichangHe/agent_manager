/** Loads a deployed or local build in Chromium and WebKit; exits 1 on any page error or when the sign-in screen does not render.
 * Usage: node test/live-check.mjs [URL]   (default: the live site). Used by deploy.sh before and after publishing. */
// PLAYWRIGHT_MODULE names a Playwright install; else any `playwright` package Node can resolve, so the check runs on any machine.
const pw = (await import(process.env.PLAYWRIGHT_MODULE || 'playwright')).default;
const LIMIT_MIN = Number(process.env.LIVE_CHECK_LIMIT_MIN || 6);
const url = process.argv[2] || 'https://sichangheagentvoicechat.github.io/';
let bad = false;
// a browser can hang for hours without an error (Playwright's WebKit on macOS 14): then the check fails, and names the way around
let now = 'no browser';
setTimeout(() => { console.log(`${now}: FAIL\n  hung for ${LIMIT_MIN} minutes; LIVE_CHECK_BROWSERS=chromium,firefox leaves WebKit out`); process.exit(1); }, LIMIT_MIN * 60_000).unref();
// LIVE_CHECK_BROWSERS=chromium,firefox skips one that hangs on a machine (Playwright WebKit hung for hours on a Mac with macOS 14); CI still runs all three
const names = (process.env.LIVE_CHECK_BROWSERS || 'chromium,webkit,firefox').split(',');
for (const b of names.map(n => pw[n])) {
  now = b.name();
  const br = await b.launch({timeout: 60000}); const p = await br.newPage();
  p.setDefaultTimeout(60000);
  const errs = [];
  p.on('pageerror', e => errs.push('page error: ' + e.message));
  p.on('requestfailed', r => errs.push('request failed: ' + r.url()));
  p.on('response', r => { if (r.status() >= 400) errs.push(`HTTP ${r.status()}: ${r.url()}`); });
  await p.goto(url, {waitUntil: 'networkidle', timeout: 60000}).catch(e => errs.push('load: ' + e.message));
  await p.waitForTimeout(2000);
  const text = (await p.evaluate(() => document.body.innerText).catch(() => '')).replace(/\s+/g, ' ');
  if (!/Connect|连接/.test(text)) errs.push('sign-in screen not rendered; text: ' + text.slice(0, 120));
  console.log(`${b.name()}: ${errs.length ? 'FAIL\n  ' + errs.join('\n  ') : 'ok'}`);
  bad ||= errs.length > 0;
  await br.close();
}
process.exit(bad ? 1 : 0);
