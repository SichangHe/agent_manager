# Voice service protocol
(authored by agents unless marked 🧑)

- the voice services stand apart, so that the Neovim Zulip plugin can use them too
- one service (`relay.mjs`) turns audio into text and text into audio for any client of the human's Zulip account
  - clients: web client `../v2/`, `amh.nvim` (Lua, plain `curl` is enough)
  - why Zulip is the transport: the phone cannot reach the server directly; Zulip is reachable from everywhere
- workers it calls on loopback: `audio-service.py` (Kokoro TTS :8770, Whisper STT :8771), user units `zulip-voice-audio`, `zulip-voice-stt`
- service unit: `zulip-voice-relay` (bot identity, outbound only; no listening port)

transport
- private channel `voice-relay`; human subscription muted, all notifications off (clients verify and repair on start)
- request: stream message from the human to topic == `op`, content = JSON with `"voice":1`, `"id"`, `"op"`
  - `id`: unique string `[a-zA-Z0-9_-]{8,100}`; same id is never processed twice
  - messages from anyone else, other topics, or other channels are ignored
- result: stream message from the bot to topic `tts`/`stt`/`ping`, content = JSON `{"voice":1,"id":<request id>,"op":"result","of":<op>,...}`
  - find it by event queue, or `GET messages` narrow channel+topic, match `id`
  - `error` (string) present when processing failed; retry with a new id
  - `timings`: `{queueMs, workMs, eventLagMs}` inside the service, for debugging latency; a `tts` result also has `synthMs`, the rendering part of `workMs`
- results and uploads are deleted after `ack`, or after 15 minutes

ops
- `stt`: `{"op":"stt","id":..,"uri":"/user_uploads/...","attachment":"[audio](/user_uploads/...)"}`
  - first upload the audio with `POST /api/v1/user_uploads`, pass the returned `uri`
  - `attachment` (same uri as a markdown link) is required: Zulip only grants the service access to an upload that a message links
  - optional `prompt` (at most 200 chars): Whisper `initial_prompt`, biases recognition toward words in it; voice-control clients send `Pause. Pause. Over.` so "pause" is not heard as "pulse" and "over" as "oh"
  - optional `noise: true` (web app, when its noisy-room detector fires; at most 5 s of noise only): the clip is saved to `keep/noise/` in the state dir and not transcribed; result `text: ""`, `noise: true`
  - optional `background: true`: nobody waits for this clip (parts of a dictation heard again as one). It has its own queue here, is not kept, and the recognizer lets every other clip go first (`wstt transcribe --background`); `text` is empty where the installed wstt cannot do that
  - the human's clips (not guests') are kept 7 days in `keep/clips/` (mode 600) for noise-suppression work; `keep/noise/` likewise
  - optional `kws: true`: also run keyword spotting for "pause"/"over"/"switch to"; result `kws` is the list of keywords heard (`null` when the server has it disabled: `"kws": true` in the server's `settings.json`)
  - audio: WAV, MP4/AAC or WebM; at most 12 MiB and 120 s; English
  - result: `text` (empty = no speech), `noSpeechProb` (0..1, high = probably not speech), `avgLogprob` (negative; below about -1 = unsure); clients should distrust short transcripts of noisy clips with `noSpeechProb` above 0.6
- `tts`: `{"op":"tts","id":..,"text":"One sentence."}`
  - at most 10000 chars; one sentence or chunk (<= 1800 chars) per request keeps latency low
  - result: `audioURL` (signed temporary URL, valid about 60 s; play it directly in a media element), `uri`, `durationMs`, `text`
  - mint a fresh URL while the upload exists: `GET /api/v1/<uri without leading slash>` returns `{"url":..}`
- `send`: `{"op":"send","id":<send id>,"topic":"agent","items":[{"text":".."}|{"uri":"/user_uploads/.."}],"attachment":"[audio](uri) ..."}`
  - the service joins the items in order (uploaded clips are transcribed first), removes a trailing end word, and posts the message to the agent channel topic as the human (needs the human key on the server)
  - the id is the idempotency key: resending the same id returns the stored result and never posts twice; result `ok` fields `messageId`, `text`, or `empty: true`
- `ack`: `{"op":"ack","id":..,"ids":[request ids]}` deletes those results and uploads now (`ids` optional, defaults to `id`)
- `log`: `{"op":"log","id":..,"label":"..","text":"<=9500 chars"}` appends client debug text to `client.log` in the service state dir
  - long logs: send several requests in order, labelled `part i/n` (the service appends each; a request holds at most 9500 chars)
  - optional `"audio":"/user_uploads/..."`: the client's recent voice (a tar of segments `HHMMSS.mmmZ.<ext>` and `timeline.txt`), unpacked into `recent/<time>_<id>/` beside `client.log` with `all.m4a` joined by ffmpeg; the log entry names the directory; the newest 10 per user are kept, none past 14 days
  - rotates at 1 MiB to `client.log.1` (disk use under 2 MiB); result `{"of":"log","bytes":n}` is tiny and cleaned like other results
  - clients should delete their own request message after the result (the web client does)
- `ping`: `{"op":"ping","id":..,"t":<client ms>}`
  - the human's answer also has `priorities`, `closed` (names of closed threads) and, when `amh-state` has `more`, `closedMore`: message ids
    - each is a message of this channel, `{"closed_more":[names]}`, never edited: the client reads it once and adds its names to `closed`
    - why ids: the answer is 1 message, of at most 10000 characters, like `amh-state` itself
  - result: `t` echoed, `relayMs`, `uptimeS`, `workers` (`stt`,`tts` = `ok`/`down`), `queue`, `active`
- `keywords`: `{"op":"keywords","id":..}`
  - result `keywords`: the agent-control keywords, the output of `amh keywords --json` on the relay host (rows `id`, `does`, `does_zh`, `spellings`, `message` none/optional/required), cached 10 minutes; `error` when amh could not run
  - the human only: a guest's result is always `keywords: []`

pre-rendered speech for agent messages
- when the bot posts in the task channel, the service renders each speakable chunk of it as a `tts` request with `"proactive":true`
  - id `proactive_<messageId>_<chunkIdx>`, extra result fields `messageId`, `sentence` (= chunkIdx)
  - chunking and `speechText` cleaning: `text.mjs` (`speechPieces`); clients import the same file so text matches exactly
  - proactive results are shared: `ack` never deletes them; they expire after 15 minutes
  - a client that connects late reads them with `GET messages` on topic `tts`

limits and ordering
- STT: 2 at once; TTS: 3 at once; explicit requests run before proactive ones
- `"ahead":true` on a `tts` request: look-ahead of what plays now, made after every request that is waited for; with `"warm":true` too: speech that may be played later (other threads, prompts), made after that look-ahead, text by text
- `"prompt":true` on a `tts` request: a name or short prompt; the silence at its end is cut to 0.12 s
- at most 200 live items; the oldest proactive ones are evicted first
- Zulip HTTP 429 is waited out, not failed
- state: `requests.json` in `VOICE_RELAY_STATE` (ids seen, upload and result message ids for cleanup)

nvim sketch
- STT: `curl -F file=@clip.wav .../user_uploads` then `curl -d type=stream -d to=<relay id> -d topic=stt -d content='{"voice":1,"id":"nv_1234567","op":"stt","uri":"..."}'`, then poll `GET messages` on topic `stt` for that id
- TTS: same with topic `tts`; download `audioURL` and play with any player

guests (other people using the same service)
- guests use the same Zulip organization (each has a private channel `guest-<id>`)
- each guest is a separate tenant: own Zulip identity and key, own private agent channel `guest-<id>`, own private relay channel `voice-relay-guest-<id>`
  - the identity is a guest-role bot `guest-<id> (voice)` (the guest has no Zulip account); posts made with `send` or by the web app appear as that bot
  - Zulip enforces the first wall: a guest-role account reads and posts only in channels it is subscribed to (exactly its two); the bot is owned by an administrator account that is in no channel, because Zulip lets a bot post wherever its owner is subscribed
  - the relay enforces the second: the tenant comes from the relay channel a request arrived in (never from the request); results, `ack`, ids, logs, `send` target, uploads (fetched with the guest's own key), `ping` content are all per tenant; `proactive` requests from a guest are dropped; each guest has at most 20 requests in flight, and runs after the human's explicit requests
  - at start and every 10 minutes the relay audits each guest (role 600, subscribed to nothing but its two channels, not owned by the human) and stops serving one that fails
- key file per guest: `~/.config/zulip-voice/guests/<channel>.zuliprc` (mode 600, outside git): `[api]` for the web app login, `[voice]` for the relay; created by `service/provision-guest.mjs guest-<id>`
- web app login: paste the file's `[api]` section like the human's zuliprc; the app finds the two channels by name
