# Deploying the web app

`v2/deploy.sh [--local-tests] [message]` is the only way to publish. First read "before you deploy" in [the traps](../pitfalls.md).

- Test gate: GitHub Actions workflow `web-tests` (`.github/workflows/web-tests.yml`) runs `unit.mjs` and `scenarios.mjs` in Chromium, WebKit and Firefox for every push touching `zulip-voice/**`. The repo is public, so this costs no minutes.
- Default deploy: push the commit, then run `deploy.sh`. It looks up the run of the exact commit (`gh run list --commit <sha>`), waits while it runs, refuses unless the jobs `unit` and `scenarios (chromium|webkit|firefox)` all succeeded. Then it builds locally and publishes; `live-check.mjs` stays local.
- `--local-tests` runs the unit tests and scenarios here (old behavior, heavy; use when offline or the commit is unpushed).
- Not pushed, or no run (the commit touched nothing under `zulip-voice/`): `gh workflow run web-tests --ref main`.
- The tests use only a fake Zulip, STT, TTS and microphones; the workflow has no secrets, and logs are public. Keep it so: never read `~/.config`, a zuliprc or a real server in `unit.mjs`, `scenarios.mjs` or what they import (`test/lib.mjs` does and is not part of the gate). Failure logs are uploaded as artifacts, so scenarios must print only fake data.
- KWS models are fetched from the public k2-fsa release by `research-kws/fetch-models.sh`, pinned by sha256.
