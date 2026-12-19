/**
 * 🧑 2026-12-18 "there should be a panel in the web app that allows people to just choose those as options. Like buttons to click. and optionally attach a message":
 * the agent-control keywords (interrupt, status, replace, terminate, for_manager). The list is `amh keywords --json`, which the relay runs on its host
 * (`keywords` request, `service/protocol.md`); nothing here is hard-coded. A guest's relay answers an empty list, so a guest sees no panel and no help.
 * Pure helpers (message text) plus the DOM for the panel and the help section.
 */
const HAN = /\p{Script=Han}/u;

/** The spelling shown for `row`: the first English one, or in Chinese the first containing Han characters (English when there is none). */
export function spelling(row, lang = 'en') {
  const list = Array.isArray(row?.spellings) ? row.spellings : [];
  const en = list.find(s => !HAN.test(s)) ?? list[0] ?? '';
  return lang === 'zh' ? list.find(s => HAN.test(s)) ?? en : en;
}
export const does = (row, lang = 'en') => (lang === 'zh' && row.does_zh) || row.does || '';

/** The message a button sends: the spelling first; for replace, ` with TOOL MODEL EFFORT` (Chinese ` 用 ...`) on that line when any is given; then the text on a new line. */
export function compose(row, lang = 'en', {text = '', tool = '', model = '', effort = ''} = {}) {
  let first = spelling(row, lang);
  const pick = [tool, model, effort].map(s => String(s).trim()).filter(Boolean);
  if (row.id === 'replace' && pick.length) first += (lang === 'zh' ? ' 用 ' : ' with ') + pick.join(' ');
  const body = row.message === 'none' ? '' : String(text).trim();
  return body ? first + '\n' + body : first;
}
/** Whether `row` can be sent with `text` (a required message needs text). */
export const ready = (row, text = '') => row.message !== 'required' || !!String(text).trim();
/** Rows that look like `amh keywords --json` rows; anything else is dropped. */
export const valid = list => (Array.isArray(list) ? list : []).filter(r => r && typeof r.id === 'string' && Array.isArray(r.spellings) && r.spellings.length);

const el = (tag, props = {}, ...kids) => { const e = Object.assign(document.createElement(tag), props); e.append(...kids.filter(k => k != null)); return e; };

/**
 * Fills `box` (the panel sheet's body) with one button per keyword and the form for the chosen one.
 * `state`: {list, status: 'loading'|'ok'|'unavailable'}; `onSend(text)` sends into the current thread and returns false when there is none.
 */
export function renderPanel(box, {state, lang, t, onSend}) {
  box.replaceChildren();
  if (state.status !== 'ok') { box.append(el('p', {className: 'muted', textContent: t(state.status === 'loading' ? 'kw.loading' : 'kw.unavailable')})); return; }
  const form = el('div', {className: 'kw-form', hidden: true});
  const buttons = el('div', {className: 'kw-list'});
  let chosen = null;
  const fields = {};
  const input = (key, ph) => (fields[key] = el('input', {type: 'text', className: 'kw-in', placeholder: ph, autocapitalize: 'none', autocomplete: 'off', spellcheck: false, id: 'kw-' + key}));
  const text = fields.text = el('textarea', {className: 'kw-in', rows: 3, id: 'kw-text'});
  const preview = el('pre', {className: 'kw-preview', id: 'kw-preview'});
  const send = el('button', {type: 'button', className: 'wide accent', id: 'kw-send', textContent: t('kw.send')});
  const pickRow = el('div', {className: 'kw-pick'}, input('tool', t('kw.tool')), input('model', t('kw.model')), input('effort', t('kw.effort')));
  const values = () => ({text: text.value, tool: fields.tool.value, model: fields.model.value, effort: fields.effort.value});
  const update = () => { if (!chosen) return; preview.textContent = compose(chosen, lang, values()); send.disabled = !ready(chosen, text.value); };
  for (const f of Object.values(fields)) f.oninput = update;
  form.append(pickRow, text, preview, send);
  for (const row of state.list) {
    const b = el('button', {type: 'button', className: 'kw-btn'}, el('b', {textContent: spelling(row, lang)}), el('span', {className: 'muted', textContent: does(row, lang)}));
    b.dataset.kw = row.id;
    b.onclick = () => {
      chosen = row;
      for (const x of buttons.children) x.classList.toggle('on', x === b);
      form.hidden = false;
      pickRow.hidden = row.id !== 'replace';
      text.hidden = row.message === 'none';
      text.placeholder = t(row.message === 'required' ? 'kw.msgRequired' : 'kw.msgOptional');
      update();
    };
    buttons.append(b);
  }
  send.onclick = () => { if (chosen && ready(chosen, text.value) && onSend(compose(chosen, lang, values())) !== false) { for (const f of Object.values(fields)) f.value = ''; update(); } };
  box.append(el('p', {className: 'muted', textContent: t('kw.intro')}), buttons, form);
}

/** The help section (in Settings): every keyword with what it does, or nothing for a guest (empty list). */
export function renderHelp(box, {state, lang, t}) {
  box.replaceChildren();
  box.hidden = state.status === 'ok' && !state.list.length;
  if (box.hidden) return;
  box.append(el('h3', {textContent: t('kw.title')}));
  if (state.status !== 'ok') { box.append(el('p', {className: 'muted', textContent: t(state.status === 'loading' ? 'kw.loading' : 'kw.unavailable')})); return; }
  box.append(el('p', {className: 'muted', textContent: t('kw.helpIntro')}));
  const dl = el('dl', {className: 'keys'});
  for (const row of state.list) {
    const others = row.spellings.filter(s => s !== spelling(row, lang));
    dl.append(el('dt', {textContent: spelling(row, lang)}), el('dd', {textContent: does(row, lang) + (others.length ? ' ' + t('kw.also', {list: others.join(', ')}) : '')}));
  }
  box.append(dl);
}
