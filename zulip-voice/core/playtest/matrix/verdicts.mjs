// Verdicts checked by hand against the timelines of matrix.json (2026-12-05, core d17a69e). They override the small model's (judgments.json);
// every model "wrong" is either confirmed here with the timeline facts or downgraded. Cells not listed keep the model's verdict (unchecked "right"/"debatable").
// [verdict, reason]. Regenerate the matrix, then re-check the cells whose timeline changed (diff matrix.txt).
export const VERDICTS = {
  // a question ("Which agent?") swallows everything for 20 s
  'which/talk': ['wrong', 'speech and the question answer are dropped: nothing happens until a Cancel earcon at +19400, reading resumes at +19700; the prompt also ran 820 ms over the speech'],
  'which/start': ['wrong', 'start word cuts the question but opens no session (no Ready earcon); 19.4 s of silence, then Cancel and reading resumes at +19700'],
  'which/command': ['wrong', 'command word cuts the question but opens no session (no Command earcon); 19.4 s of silence, then Cancel'],
  'which/end': ['wrong', 'end word is ignored and the question keeps running; 19.4 s later Cancel, reading resumes at +19700'],
  // a 13.6 s spoken help is hard to interrupt
  'help/command': ['wrong', 'command word during the 13.6 s help neither cuts it nor gets an earcon; nothing for 13.6 s'],
  'help/end': ['wrong', 'end word does not cut the help; a Done earcon only arrives at +13600 when the help ends, for a reply that was never started'],
  'help/talk': ['wrong', 'speech runs 1500 ms over the help, which is not cut; at +13600 the app answers "That was not a command: I just remembered I need milk" (3.6 s) and the thought is lost'],
  'help/tap': ['wrong', 'tap on pause leaves the help playing to +13600 and reading resumes at +23750 as if no tap happened'],
  'help/start': ['debatable', 'start word cuts the help at 0 but opens no dictation (no Ready earcon): modes never switch mid-session by rule, but the human gets no sign'],
  'help/message': ['right', 'nothing lost: reading resumes at +23750 with 4 unread chunks'],
  // speech while a prompt plays
  'unrecognized/talk': ['wrong', 'Empty earcon and "Say help for commands." run 1500 ms over the speech, then "That was not a command: I just remembered I need milk" is spoken back; the thought is lost'],
  'unrecognized/tap': ['wrong', 'tap on pause is lost: "Say help" plays, the session times out at +7900 and reading resumes at +8200'],
  'unrecognized/end': ['debatable', 'end word with nothing to end earns "Say help for commands." and a Done earcon, then reading resumes at +2220'],
  // the pause tap is lost while the app is busy with its own sound or session
  'earcon/tap': ['wrong', 'tap on pause during an open reply session is lost: reading resumes by itself at +8200 when the session times out'],
  'announce/tap': ['wrong', 'tap on pause does not stop "Now on beta" (760 ms left) and reading starts at +760'],
  'resumed/tap': ['wrong', 'tap on pause after "Playing." starts: reading resumes at +580 regardless'],
  'loading/tap': ['right', 'the core alone would start reading at +600 (tap lost), but the browser shell holds correctly: reading paused at +14 ms and stayed paused'],
  // speech over sounds and reading
  'resumed/talk': ['wrong', 'reading starts at +580 while the human is still speaking (until +1500): 920 ms of reading over the speech, after "Playing." ran 580 ms over it; the thought is dropped'],
  'announce/talk': ['wrong', '"Now on beta" is not cut: 760 ms over the speech; the thought is dropped ("ignored") at +1500 and reading starts the same instant'],
  'urgent/talk': ['wrong', 'urgent beeps and name keep playing 1500 ms over the speech (never cut); the thought is dropped at +1500'],
  'reading/talk': ['debatable', 'reading plays on 1500 ms over the speech and the thought is dropped; no keyword, so the app cannot know it is addressed to it'],
  'idle/talk': ['debatable', 'the thought is dropped ("ignored"): no keyword, nothing playing'],
  'loading/talk': ['debatable', 'the thought is dropped; reading starts at +1500 as the speech ends'],
  'earcon/talk': ['debatable', 'the sentence is kept as a draft, but with no end word the reply is sent only after 20 s of pulses (+21500)'],
  // contradictory or swallowed cues
  'earcon/end': ['wrong', 'end word right after the start word: Done earcon at +200 ("sent"), Cancel at +1500 ("discarded"), nothing sent'],
  'pulse/end': ['wrong', 'end word on an empty reply: Done at +200 then Cancel at +1500, nothing sent'],
  'sent/talk': ['wrong', 'speech begun 100 ms after the end word is appended to the reply: sent at +3000 as "buy milk I just remembered I need milk"'],
  'sent/start': ['wrong', 'start word after the end word is swallowed: no Ready earcon, no session; the reply goes at +1400'],
  'sent/command': ['wrong', 'command word after the end word is swallowed: no Command earcon, no session; the reply goes at +1400'],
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
