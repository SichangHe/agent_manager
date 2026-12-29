# Codex to Claude fallback

(authored by agents)

- retry hard on 429, as retries do succeed at times; when that
    takes too many tries and progress is much too slow, switch to Claude, and
    switch back later
- off unless `fallback.codex_to_claude = "true"` in `config.toml`/`env.toml`
- evidence: a Codex session with `status` failed and `last_task_error` from
    Codex giving up
    - `{code: rate_limit_exceeded, message: "exceeded retry limit,
        last status: 429 Too Many Requests"}` or `{code: codex_turn_error,
        message: "Selected model is at capacity..."}`
        (`fallback::capacity_429`)
    - seen in Omnigent's `chat.db` labels and `GET /v1/sessions/ID` of
        harness `codex-native`; the proxy's "Codex is at capacity" arrives as
        the first form after Codex's own retries
    - also `{code: codex_turn_error, message:
        "stream disconnected before completion:
        stream closed before response.completed"}`, counted alike
    - the same code appears for Claude 429s, so
        the harness must be `codex-native`
- the watcher minute pass (`fallback::watch`, called in `Scanner::nudge`)
    over agents in problem `Error`
    - failures are counted per task file, so
        they add up across the fresh sessions each restart makes
    - failure 1 and 2 of an agent inside 10 min: restart it on the same tool,
        model and effort (`agents::replace` with no `to`), once per failure
        - a message to a failed `codex-native` session starts no turn, so
            a "retry" message would not resume it (`omnigent::updated_at`
            dedups; a session without a readable `updated_at` is skipped)
    - failures are counted as 429s and stream drops separately;
        both count toward a swap
    - every fresh failure of an agent that stays (swap held back by a probe,
        the cap, backoff, a refusal, or too few failures) is restarted on
        Codex the same way (`Health::restart`, pure)
        - at most 3 restart attempts per task per hour, failed ones included,
            counted apart from swaps;
            at the cap the manager is told once an hour and
            the task is left failed
        - a failed restart is retried at most 3 times, 15 min apart,
            per (task, failure time); when
            the attempts run out the manager is told once and
            the task is left failed
        - a failed Claude swap or a swap in backoff owns that failure:
            no Codex restart follows in the scan
        - just before any replace the session is fetched again;
            it must still be failed with the same `updated_at`, else
            the replace is skipped and logged
        - a notice never goes to the failed agent itself (the main manager):
            it is logged as not sent, and
            the watcher's problem notice already emails the human
        - managers and tasks of unrecorded role are never restarted;
            the main manager is told once
        - the task is reloaded first; if its address changed since
            the failed session was checked, the restart (and a swap) is skipped
        - a restart keeps `model_pinned` and the session's tool, model and
            effort
    - brakes before a swap (`Health::swap`)
        - normal path: the agent has 3 failures in 10 min and a probe that
            failed less than 5 min ago; with
            3 failures piling up amh probes at once (at most every 5 min), so
            a proxy restart that Codex survives swaps nobody
        - override: 6 or more failures of one agent in
            30 min swap it even while probes succeed: retries that
            take this long are not worth waiting for
        - both paths: at most 3 swap attempts per hour over all agents,
            failed attempts included; when the cap blocks one,
            the manager is told (once an hour)
        - a failed swap is retried at most 3 times, 15 min apart, per (agent,
            failure time); the 10 min window usually ends first, so
            a retry needs a new failure;
            a failed swap tells the manager at once (once per task and
            failure time, with the error) and no restart follows; when
            the attempts run out the manager is told once more
        - failures are keyed by the session's `updated_at`;
            a session whose `updated_at`
            moves without a new failure can count twice
    - a swap is `agents::replace` with Claude (`launch.claude` model),
        same task file, original request plus open items
- never swapped (`fallback::refusal`); the manager is told once,
    the agent is left alone
    - managers or an unrecorded role
    - tasks without `model_pinned: false` in the task file: `start_task`
        writes `true` when `--model` or `--effort` is given, else `false`;
        a task started before the marker has none and is refused
        (the agent still gets retry messages)
    - sessions whose `model_override` is not the current `launch.codex.model`
    - remaining gaps: account requirements are not visible to amh
        (the proxy picks accounts)
- switch back: while unhealthy, `start_task` without `--tool`, `--model` and
    `--effort` starts workers on Claude (`fallback::default_tool`);
    explicit `--tool codex` is honored
    - every 15 min one probe: `POST /v1/responses` through the proxy,
        16 output tokens, 20 s timeout
    - only HTTP 429, 5xx and timeouts mean Codex is down; other replies (401,
        403, 404) and unreachable proxies are config errors
    - a failed probe marks Codex unhealthy; 2 successes in
        a row mark it healthy; failures and refusals recorded are kept
    - a probe that cannot run (missing key file, unreachable proxy,
        4xx other than 429) is a config error: logged,
        the main manager told once, Codex not judged
    - a corrupt health file counts as unhealthy (the CLI only reads it;
        the watcher moves it aside to `.corrupt` and logs) with no known probe,
        so nothing is swapped until a probe succeeds
    - running agents are never switched mid-turn
- state: `amh-codex-health.json` in the state folder
- settings in `env.toml`: `fallback.proxy_key_file`
    (the proxy's client key file, read per probe, never logged),
    `fallback.proxy_url` (default `http://127.0.0.1:18318`)
