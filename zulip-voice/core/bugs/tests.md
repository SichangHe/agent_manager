# Bugs: tests that failed though the code was right
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## `loadingSoundAfterStraySpeech` heard speech after the test had silenced the microphone (WebKit, once)
- the page's log showed loud speech without end, so the core rightly held the reading
- probable cause, read in the code, not seen: the stand-in microphone came back at full volume whenever the page opened it again
- fix: in `v2/test/harness.mjs` a microphone opened again keeps the volume the test last set

## Web scenarios never started reading in Chromium on macOS (found by an agent)
- symptom: web scenarios `pauseSuspendsEverythingUntilCommandResume`, `dailyUrgentWhileReading` timed out waiting for playing on a Mac, every run (Linux CI green)
- cause: headless Chromium on macOS has no microphone permission, so `getUserMedia` never settles (on Linux it rejects at once). With the recorder's AudioContext open while it is pending, Chromium keeps every `<audio>` at HAVE_METADATA (no `canplay`); a bare page with an AudioContext and a pending getUserMedia does the same. Test environment, not app logic
- fix: the harness gives Chromium without `fakeMic` a host without a microphone (getUserMedia rejects with NotFoundError), as CI has
- kept fixed by: the two scenarios (5/5 each on a Mac); the full Chromium suite passes
- open: in real Chrome on a Mac, reading may wait while the microphone permission prompt is unanswered (the recorder opens its AudioContext before asking); not changed (the order serves iOS's gesture rule)

## nvim tests/pause_after_start.lua died of SIGPIPE at exit (found by an agent)
- symptom: `tests/all.sh` on a Mac: "FAILED: tests/pause_after_start.lua (exit 141)" with no output, most runs; every check had passed
- cause: `os.exit` right after `player.stop()` killed the fake player; exiting before its exit was handled died of SIGPIPE. Test bug
- fix: the test waits a moment after the stop before exiting
- kept fixed by: nvim `tests/exit_after_stop.lua` (in `tests/all.sh`): 10 child nvims read, stop and exit at once, each must exit 0 (death by signal counted). It found that the same exit with the plugin's real exit hook is safe: the hook is now `require("zulip").leave`, which ends the speech engine first; without it, 10 of 10 died of SIGPIPE

## nvim e2e urgent scenarios depended on the host's laptop lid (found by an agent)
- symptom: nvim e2e `urgent_while_reading`, `urgent_while_dictating` failed on every run on a Mac (no notice beep, the thread never named); Linux CI green
- cause: the plugin skips urgent notices when the lid is closed (`notify.lid_closed`, `ioreg AppleClamshellState`); that Mac runs with its lid closed, so the test world inherited the host's lid. Test bug, not a plugin bug
- fix: the lid probe is the option `notify.lid_cmd`; the e2e world sets it to `tests/e2e/fake/lid` (open unless `E2E_LID_CLOSED`)
- kept fixed by: the two scenarios now run against the fake lid on every host

## nvim e2e relay_*_local_voice read the timeline before the prompt played (found by an agent)
- symptom: `relay_hung_local_voice`, `relay_refused_local_voice`: "the prompt plays within 2 s of the command: never", most runs on a Mac
- cause: the check looked for the prompt's `play_start` the moment "Now on beta" was made by wtts; the play starts ~40 ms later. The next step ("pause") then cut the prompt. Test race
- fix: the scenario waits (within the same 2 s budget) for the prompt's `play_start`
- kept fixed by: the scenarios themselves (5/5 each on a Mac)
