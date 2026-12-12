/** Loads a deployed or local build in Chromium and WebKit; exits 1 on any page error or when the sign-in screen does not render.
 * Usage: node test/live-check.mjs [URL]   (default: the live site). Used by deploy.sh before and after publishing. */
// PLAYWRIGHT_MODULE names a Playwright install; else any `playwright` package Node can resolve, so the check runs off exxact too.
const pw = (await import(process.env.PLAYWRIGHT_MODULE || 'playwright')).default;
const url = process.argv[2] || 'https://sichangheagentvoicechat.github.io/';
let bad = false;
for (const b of [pw.chromium, pw.webkit, pw.firefox]) {
  const br = await b.launch(); const p = await br.newPage();
  const errs = [];
  p.on('pageerror', e => errs.push('page error: ' + e.message));
  p.on('requestfailed', r => errs.push('request failed: ' + r.url()));
  p.on('response', r => { if (r.status() >= 400) errs.push(`HTTP ${r.status()}: ${r.url()}`); });
  await p.goto(url, {waitUntil: 'networkidle'}).catch(e => errs.push('load: ' + e.message));
  await p.waitForTimeout(2000);
  const text = (await p.evaluate(() => document.body.innerText).catch(() => '')).replace(/\s+/g, ' ');
  if (!/Connect|连接/.test(text)) errs.push('sign-in screen not rendered; text: ' + text.slice(0, 120));
  console.log(`${b.name()}: ${errs.length ? 'FAIL\n  ' + errs.join('\n  ') : 'ok'}`);
  bad ||= errs.length > 0;
  await br.close();
}
process.exit(bad ? 1 : 0);
