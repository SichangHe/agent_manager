import pw from '/ssd1/sichangheagent/pw157/node_modules/playwright/index.js'; const {webkit, chromium} = pw;
for (const b of [chromium, webkit]) {
  const br = await b.launch(); const p = await br.newPage();
  const errs = []; p.on('console', m => { if (m.type()==='error') errs.push(m.text()); }); p.on('pageerror', e => errs.push('PAGEERR '+e.message));
  await p.goto('https://sichangheagentvoicechat.github.io/', {waitUntil:'networkidle'}).catch(e=>errs.push('GOTO '+e.message));
  await p.waitForTimeout(3000);
  const txt = (await p.evaluate(() => document.body.innerText)).slice(0,200).replace(/\s+/g,' ');
  console.log(b.name(), '| text:', txt, '| errors:', errs.slice(0,5));
  await br.close();
}
