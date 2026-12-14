---
name: voice-doctor
description: Diagnose and fix a user's zulip-voice problems (web app or nvim_zulip): find their logs and audio, replay the failure, add a test, fix it in the core.
---
# Voice doctor
(authored by agents unless marked 🧑)

🧑 2026-12-14: "Any user of this thing would want to have a setup that includes a dedicated agent. They would know to get the log that we've been using, and be able to diagnose these."

## Where things are
- Logs: the user presses the log button (web) or `:ZulipVoiceLog` / "send log" (Neovim). Both upload to the user's relay, which appends to `~/.local/state/zulip-voice/relay/client.log` on the relay machine. Sections start `=== <UTC time> <source> part N/M`; Neovim parts may arrive out of order (sort by line time). Read from the bottom.
- Relay's own log: `relay.log` next to it (STT/TTS timings: `stt id=... work=...ms`, `tts id=... queued=...`).
- Speech clips the web app sent for transcription: `keep/clips/` (7 days, mu-law WAV); clips the app judged as noise: `keep/noise/`.
- Neovim runs speech locally on the user's Mac (`wstt` speech-to-text and keyword spotter, `wtts` speech); the log line `speech: local: wtts (via=none ...)` says so. Nothing but the log leaves that machine.
- Recent-voice rolling recording (when enabled) is uploaded with the log.

## How to work
1. Find the user's complaint time in the log; read 2 minutes before it.
2. Classify: logic (wrong action, eaten input, overlapping sound) or hearing (missed/false keyword, bad transcript).
3. Logic bugs: replay the events in a core test (`zulip-voice/core/tests`, `core/BUGS.md` entry); no audio needed, safe to commit.
4. Hearing bugs: replay the audio through the spotter offline: `wstt record --input FILE --no-clipboard` prints `kws: WORD t=S`. Pad ~0.3 s after a clip that ends at the word, or the streaming spotter never decides. Only publish clips without private content.
5. Fix in `zulip-voice/core` (both apps share it); the web app and nvim_zulip only render core actions.
6. Check system load first (`uptime`): a busy machine starves local speech and looks like every bug at once.
7. Deploy: web `zulip-voice/v2/deploy.sh` (see v2/DEPLOY.md); Neovim picks up the core library release on plugin update.
