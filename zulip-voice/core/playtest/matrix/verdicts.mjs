// Verdicts checked by hand against the timelines of matrix.json (2026-12-05, core d17a69e). They override the small model's (judgments.json);
// every model "wrong" is either confirmed here with the timeline facts or downgraded. Cells not listed keep the model's verdict (unchecked "right"/"debatable").
// [verdict, reason]. Regenerate the matrix, then re-check the cells whose timeline changed (diff matrix.txt).
export const VERDICTS = {
  // a question ("Which agent?") swallows everything for 20 s
  'which/talk': ['debatable', '2026-12-05 fixed in part: speech now cuts the question at once; the unanswered question still holds reading for 20 s (Cancel at +19400, reading +19700)'],
  'which/start': ['right', '2026-12-05 fixed: the start word cuts the question and opens input (Ready earcon)'],
  'which/command': ['right', '2026-12-05 fixed: the command word cuts the question and opens command mode'],
  'which/end': ['right', '2026-12-05 fixed: the end word drops the open question (Cancel) and reading resumes at +300'],
  // a 13.6 s spoken help is hard to interrupt
  'help/command': ['right', '2026-12-05 fixed: the command word cuts the help at once; the command window stays open'],
  'help/end': ['right', '2026-12-05 fixed: the end word cuts the help and ends the command session'],
  'help/talk': ['right', '2026-12-05 fixed: speech cuts the help and becomes the start of a reply (Ready earcon, Draft), which is what the prompt said'],
  'help/tap': ['right', '2026-12-05 fixed: the tap is a hold that outlives the help: reading does not resume by itself'],
  'help/start': ['debatable', 'start word cuts the help at 0 but opens no dictation (no Ready earcon): modes never switch mid-session by rule, but the human gets no sign'],
  'help/message': ['right', 'nothing lost: reading resumes at +23750 with 4 unread chunks'],
  // speech while a prompt plays
  'unrecognized/talk': ['right', '2026-12-05 fixed: speech cuts the prompt and becomes a draft reply'],
  'unrecognized/tap': ['right', '2026-12-05 fixed: the pause tap holds reading past the session'],
  'unrecognized/end': ['debatable', 'end word with nothing to end earns "Say help for commands." and a Done earcon, then reading resumes at +2220'],
  // the pause tap is lost while the app is busy with its own sound or session
  'earcon/tap': ['right', '2026-12-05 fixed: the pause tap holds reading past the session'],
  'announce/tap': ['right', '2026-12-05 fixed: reading does not start after the announce'],
  'resumed/tap': ['right', '2026-12-05 fixed: reading does not resume after the tap'],
  'loading/tap': ['right', 'the core alone would start reading at +600 (tap lost), but the browser shell holds correctly: reading paused at +14 ms and stayed paused'],
  // speech over sounds and reading
  'resumed/talk': ['right', '2026-12-05 fixed: "Playing." is cut by the speech and reading waits until the human stops (+1500)'],
  'announce/talk': ['right', '2026-12-05 fixed: the announce is cut by the speech; reading starts when the speech ends'],
  'urgent/talk': ['debatable', '2026-12-05: bare speech does not cut an urgent notice (a noisy room would cut it for ever; a control word does, and the notice then plays again when the human is quiet); the thought is dropped at +1500'],
  'reading/talk': ['debatable', 'reading plays on 1500 ms over the speech and the thought is dropped; no keyword, so the app cannot know it is addressed to it'],
  'idle/talk': ['debatable', 'the thought is dropped ("ignored"): no keyword, nothing playing'],
  'loading/talk': ['debatable', 'the thought is dropped; reading starts at +1500 as the speech ends'],
  'earcon/talk': ['debatable', 'the sentence is kept as a draft, but with no end word the reply is sent only after 20 s of pulses (+21500)'],
  // contradictory or swallowed cues
  'earcon/end': ['right', '2026-12-05 fixed: Cancel only'],
  'pulse/end': ['right', '2026-12-05 fixed: Cancel only'],
  'sent/talk': ['right', '2026-12-05 fixed: speech that began after the end word is not appended; the reply "buy milk" goes at +1400'],
  'sent/start': ['right', '2026-12-05 fixed: the reply goes at once and the start word opens a new session (Ready)'],
  'sent/command': ['right', '2026-12-05 fixed: the reply goes at once and the command word opens command mode'],
  // not wrong after all
  'announce/end': ['debatable', 'end word with nothing to end: "Now on beta" keeps playing (760 ms), reading starts at +760'],
  'resumed/end': ['debatable', 'end word with nothing to end: "Playing." finishes, reading resumes at +580'],
  'announce/cancel': ['debatable', 'cancel word cuts "Now on beta" and reading starts at once with no acknowledgment'],
  'reading/end': ['right', 'nothing to send: reading goes on, as it should'],
  'reading/cancel': ['right', 'nothing to cancel: reading goes on'],
  'urgent/end': ['right', 'nothing to end: the urgent notice finishes'],
  'pulse/message': ['right', 'the message waits for the session to end (Empty at +2900), then reads at +3200'],
  'pulse/tap': ['right', 'nothing is playing to pause'],
  'pulse/start': ['debatable', 'start word inside an open session cuts the pulse and is otherwise ignored; session ends at its old time'],
  'pulse/command': ['debatable', 'command word inside an open input session is ignored by rule (modes never switch); no sign'],
  'idle/command': ['debatable', 'a command session with nothing said ends with a Done earcon, which sounds like success'],
  'announce/command': ['debatable', 'cut and Command earcon at 0 are right; the 8 s session ends with a Done earcon although nothing was said'],
  'resumed/command': ['debatable', 'cut and Command earcon at 0 are right; the 8 s session ends with a Done earcon although nothing was said'],
  'loading/command': ['debatable', 'reading starts only when the 8 s session ends (+8300); it ends with a Done earcon although nothing was said'],
  'reading/command': ['debatable', 'pauses at 0 and resumes at +8300; the empty session ends with a Done earcon'],
};
