/**
 * Files added to a message, by the paperclip or by dragging them in: uploaded with the viewer's own key, shown as previews above the box until the message is sent.
 * Asked by a guest, 2026-12-26 "尽快帮我设定对话时可以拖入多张照片的功能": their dragged folder had arrived as nothing but its path.
 * The text never waits for a file: files still uploading at the send follow in a message of their own.
 */
export const MAX_FILES = 30, MAX_BYTES = 50e6;   // `amh mail guest-files` gives an agent files up to 50 MB
const TRIES = 3, WAIT_FOR_VOICE_MS = 20000;
const PICTURE = /\.(png|jpe?g|gif|webp|bmp|heic|heif|avif|tiff?)$/i;
export const isPicture = f => f.type?.startsWith('image/') || PICTURE.test(f.name ?? '');
export const linkOf = f => `[${(f.name || 'file').replace(/[\[\]\n]/g, '')}](${f.uri})`;
/** A dragged folder or file that the browser hands over only as its place on the computer. */
export const isLocalPath = s => /^(file:\/\/|[a-z]:\\|\/(Users|home|Volumes)\/)[^\n]*$/i.test((s ?? '').trim());

/** The files of a drop: `{files, skipped}`; of a folder (and those in it) only the pictures. Call it inside the event: its data is gone afterwards. */
export function dropped(dt) {
  const got = [...dt.items ?? []].filter(i => i.kind === 'file').map(i => ({entry: i.webkitGetAsEntry?.(), file: i.getAsFile()}));
  const all = got.length ? got : [...dt.files ?? []].map(file => ({file}));
  return (async () => {
    const files = []; let skipped = 0;
    async function walk(dir) {
      const reader = dir.createReader();
      for (;;) {   // a reader gives at most 100 entries at a time
        const list = await new Promise(res => reader.readEntries(res, () => { skipped++; res([]); }));
        if (!list.length) return;
        for (const e of list) {
          if (e.isDirectory) { await walk(e); continue; }
          const f = await new Promise(res => e.file(res, () => res(null)));
          if (f && isPicture(f)) files.push(f); else if (!e.name.startsWith('.')) skipped++;
        }
      }
    }
    for (const {entry, file} of all) { if (entry?.isDirectory) await walk(entry); else if (file) files.push(file); else skipped++; }
    return {files, skipped};
  })();
}

/**
 * `ctx`: `{tray, current(), upload(file), post(topic, text), urlOf(uri), voiceBusy(), failed(), store, log, t, toast, onChange()}`.
 */
export function createPhotos(ctx) {
  const {t, toast, log, store} = ctx;
  const trays = new Map();   // topic -> its files in order: {name, picture, file?, uri?, state: 'waiting' | 'failed' | 'done', go}
  let running = false, stopped = false;
  const key = topic => 'voice2-files:' + topic;
  const of = topic => {
    if (!trays.has(topic)) trays.set(topic, store.get(key(topic), []).map(f => ({...f, state: f.uri ? 'done' : 'failed'})));   // from before a reload: uploaded, or cut off by it (then only the name is left)
    return trays.get(topic);
  };
  const save = topic => store.set(key(topic), of(topic).map(({name, picture, uri, go}) => ({name, picture, uri, go})));
  function changed(topic) { save(topic); if (topic === ctx.current()) render(); ctx.onChange(); }
  function drop(f) { if (f.preview) URL.revokeObjectURL(f.preview); }

  function render() {
    const topic = ctx.current(), list = topic ? of(topic).filter(f => !f.go || f.state !== 'done') : [];
    ctx.tray.hidden = !list.length;
    ctx.tray.replaceChildren(...list.map(f => {
      const box = document.createElement('div'); box.className = 'photo'; box.dataset.state = f.state; box.title = f.name;
      const name = document.createElement('span'); name.className = 'photo-name'; name.textContent = f.name; box.append(name);
      if (f.picture && (f.file || f.uri)) {
        const img = document.createElement('img'); img.alt = f.name; img.onerror = () => img.remove();   // a kind this browser cannot show (HEIC): its name stays
        if (f.file) img.src = f.preview ??= URL.createObjectURL(f.file); else ctx.urlOf(f.uri).then(r => { if (r.ok) img.src = r.url; });
        box.append(img);
      }
      if (f.state === 'failed' && f.file) { const again = document.createElement('button'); again.type = 'button'; again.className = 'photo-again'; again.textContent = '↻'; again.setAttribute('aria-label', t('photo.retry', {name: f.name})); again.onclick = () => { f.state = 'waiting'; changed(topic); run(); }; box.append(again); }
      const x = document.createElement('button'); x.type = 'button'; x.className = 'photo-x'; x.textContent = '×'; x.setAttribute('aria-label', t('photo.remove', {name: f.name}));
      x.onclick = () => { const l = of(topic); l.splice(l.indexOf(f), 1); drop(f); changed(topic); settle(topic); };
      box.append(x);
      return box;
    }));
  }
  /** Adds files to `topic` (the open conversation); what is refused is said. */
  function add(files, skipped = 0, topic = ctx.current()) {
    const said = [];
    if (!topic) return;
    const list = of(topic), big = files.filter(f => f.size > MAX_BYTES), empty = files.filter(f => !f.size), good = files.filter(f => f.size && f.size <= MAX_BYTES);
    const room = Math.max(0, MAX_FILES - list.length), taken = good.slice(0, room);
    for (const file of taken) list.push({name: (file.name || `photo-${Date.now()}`), picture: isPicture(file), file, state: 'waiting', go: false});
    if (big.length) said.push(t('photo.tooBig', {names: big.map(f => f.name).join(', '), mb: MAX_BYTES / 1e6}));
    if (empty.length) said.push(t('photo.empty', {names: empty.map(f => f.name).join(', ')}));
    if (good.length > room) said.push(t('photo.tooMany', {max: MAX_FILES, n: good.length - room}));
    if (skipped) said.push(t('photo.skipped', {n: skipped}));
    if (!files.length && !skipped) said.push(t('photo.none'));
    log('att', `${taken.length} file(s) added${said.length ? `; ${big.length} too big, ${empty.length} empty, ${good.length - taken.length} too many, ${skipped} skipped` : ''}`);
    if (said.length) toast(said.join(' '));
    changed(topic); run();
  }
  const next = () => { for (const [topic, list] of trays) { const f = list.find(f => f.state === 'waiting'); if (f) return {topic, f}; } return null; };
  /** One upload at a time, and none starts while speech is being transcribed (at most `WAIT_FOR_VOICE_MS` each): a spoken reply's clips go first. */
  async function run() {
    if (running) return;
    running = true;
    try {
      for (let job; !stopped && (job = next());) {
        const {topic, f} = job, has = () => !stopped && of(topic).includes(f);
        let r = {ok: false};
        for (let i = 0; i < TRIES && !r.ok && has(); i++) {
          if (i) await new Promise(res => setTimeout(res, 2000 * i));
          for (const t0 = Date.now(); has() && ctx.voiceBusy() && Date.now() - t0 < WAIT_FOR_VOICE_MS;) await new Promise(res => setTimeout(res, 250));
          if (has()) r = await ctx.upload(f.file);
        }
        if (!has()) continue;   // removed meanwhile, or the next version uploads it
        log('att', `upload ${f.file.size}B: ${r.ok ? 'ok' : r.error}`);
        if (r.ok) { f.uri = r.uri; f.state = 'done'; } else { f.state = 'failed'; ctx.failed(); toast(t('toast.uploadFailed', {name: f.name, error: r.error})); }
        changed(topic); settle(topic);
      }
    } finally { running = false; }
  }
  /** Posts the files whose message was sent before they were uploaded, together, once none of them is under way. One that failed stays in the tray and goes when its retry works. */
  function settle(topic) {
    const list = of(topic), go = list.filter(f => f.go), ready = go.filter(f => f.state === 'done');
    if (!ready.length || go.some(f => f.state === 'waiting')) return;
    trays.set(topic, list.filter(f => !ready.includes(f))); ready.forEach(drop);
    changed(topic);
    log('att', `${ready.length} file(s) follow their message`);
    ctx.post(topic, ready.map(linkOf).join('\n'));
  }
  return {
    add, render,
    any: topic => !!topic && of(topic).some(f => !f.go && (f.file || f.uri)),
    /** A typed message goes now: the links of the files that are ready, for its text; the others follow by themselves. */
    take(topic) {
      const list = of(topic), wait = list.filter(f => f.file && f.state !== 'done' && !f.go), ready = list.filter(f => f.state === 'done' && !f.go);
      for (const f of wait) { f.go = true; if (f.state === 'failed') f.state = 'waiting'; }
      trays.set(topic, list.filter(f => !ready.includes(f))); ready.forEach(drop);
      changed(topic); run();
      if (wait.length) toast(t('photo.follow', {n: wait.length}));
      return ready.map(linkOf);
    },
    /** A spoken reply went: its files follow in a message of their own, so they cannot hold it or change its words. */
    follow(topic) { const list = of(topic).filter(f => !f.go && (f.file || f.uri)); if (!list.length) return; for (const f of list) { f.go = true; if (f.state === 'failed') f.state = 'waiting'; } changed(topic); run(); settle(topic); },
    /** For the next version of the page (a live swap): files not uploaded yet are carried over and uploaded there. */
    stop() { stopped = true; return [...trays].map(([topic, list]) => [topic, list.map(({preview, ...f}) => f)]); },
    restore(saved) { for (const [topic, list] of saved ?? []) trays.set(topic, list); render(); ctx.onChange(); run();
      const topic = ctx.current(), lost = saved || !topic ? [] : of(topic).filter(f => !f.uri);
      if (lost.length) toast(t('photo.lost', {names: lost.map(f => f.name).join(', ')}));
      for (const topic of [...trays.keys()]) settle(topic); },
  };
}
