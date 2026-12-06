// Rows (what the app is doing) and columns (what the human does) of the interruption matrix.
// A row is a setup script plus an `anchor`: the first timeline line matching it marks when the state starts; the human acts `at` ms after that.
const HEAD = 'topics alpha|beta|gamma\ncurrent alpha\n';
const U = 'unread alpha=3 beta=2 gamma=0\n';
export const ROWS = [
  {id: 'idle', label: 'idle (nothing to read, nothing playing)', head: HEAD + 'unread alpha=0 beta=0 gamma=0\n', setup: '', anchor: /START/, at: 2000},
  {id: 'earcon', label: 'earcon (Ready, after the start word)', head: HEAD + U, setup: '1000 kw ATTENTION', anchor: /SOUND\s+earcon Ready/, at: 100},
  {id: 'announce', label: 'spoken "Now on beta"', head: HEAD + U, setup: '1000 kw POTATO\n1300 say 1500 switch to beta', anchor: /SOUND\s+says "Now on beta"/, at: 300},
  {id: 'help', label: 'spoken prompt: help', head: HEAD + U, setup: '1000 kw POTATO\n1300 say 800 help', anchor: /SOUND\s+says "(?!Now on)/, at: 300},
  {id: 'unrecognized', label: 'prompt: unrecognized command', head: HEAD + U, setup: '1000 kw POTATO\n1300 say 800 flibbertigibbet', anchor: /SOUND\s+(says|earcon Empty)/, at: 100, note: 'the unrecognized text is only shown, never spoken'},
  {id: 'which', label: 'spoken prompt: "Which agent?"', head: HEAD + U, setup: '1000 kw POTATO\n1300 say 800 switch to', anchor: /SOUND\s+says "Which/, at: 600},
  {id: 'reading', label: 'reading a message', head: HEAD + U, setup: '', anchor: /READ\s+starts/, at: 1500},
  {id: 'urgent', label: 'urgent notice (beeps, then the thread name)', head: HEAD + 'unread alpha=0 beta=0 gamma=0\n', setup: '1000 urgent beta', anchor: /SOUND\s+urgent/, at: 300},
  {id: 'loading', label: 'loading a cold thread (0.9 s; the waiting sound itself is shell-side)', head: HEAD + U + 'cold beta\n', setup: '1000 click beta', anchor: /SHOW\s+thread beta/, at: 300},
  {id: 'pulse', label: 'keep-alive pulse (input session open)', head: HEAD + 'unread alpha=0 beta=0 gamma=0\n', setup: '1000 kw ATTENTION', anchor: /SOUND\s+earcon PulseInput/, at: 100},
  {id: 'resumed', label: 'spoken "Playing." (after the resume command)', head: HEAD + U, setup: '1000 kw POTATO\n1300 say 800 pause\n5000 kw POTATO\n5300 say 800 play', anchor: /SOUND\s+says "Playing/, at: 300},
  {id: 'sent', label: 'send confirmation (Done earcon after the end word)', head: HEAD + 'unread alpha=0 beta=0 gamma=0\n', setup: '1000 kw ATTENTION\n1500 say 2000 buy milk\n4000 kw TOMATO', anchor: /SOUND\s+earcon Done/, at: 100},
];
export const COLS = [
  {id: 'talk', label: 'talks, no keyword', ev: t => `${t} say 1500 I just remembered I need milk`},
  {id: 'start', label: 'start word', ev: t => `${t} kw ATTENTION`},
  {id: 'command', label: 'command word', ev: t => `${t} kw POTATO`},
  {id: 'end', label: 'end word', ev: t => `${t} kw TOMATO`},
  {id: 'cancel', label: 'cancel word', ev: t => `${t} kw TORNADO`},
  {id: 'tap', label: 'taps pause/play', ev: t => `${t} tap pause`},
  {id: 'message', label: 'new message arrives', ev: t => `${t} message`},
];
