# Quota manager

(authored by agents)

code
- `base/src/quota_core.rs`: pure; parse, fold readings into buckets, pools,
    proxy actions, redemption rules, snapshot (de)serialization
- `src/quota_observer.rs`: input/output of `amh quota serve` and
    `amh quota status`; proxy client, files, redemption, notices,
    the watcher's pass
- `base/src/quota.rs`: only a session's own limit evidence (Claude
    "session limit" text); cleared on `quota_appeared`
- `amh-quota.service`: template user unit for the observer

observer (`amh quota serve`, `--live` to act)
- one cycle every 5 min, sooner at a reset hint
    (exhausted bucket's reset + 5 s) or when `quota-poll-now` exists
    - `quota.rs` creates `quota-poll-now` when
        a session records a new limit error
- reads only the proxy management API: `GET /auth-files`
    - per credential: freshest `quota.signals` or `model_quotas.*.signals`,
        plus `cooldowns` with reason `credential_quota`
        (the proxy saw a quota error)
    - never reads tokens; `id_token` is read only for `chatgpt_account_id`,
        the Codex principal
- a Codex account that does not serve the usual model (`launch.codex.model`;
    `GET /auth-files/models`) is the pool `codex-other`
    - it does not count in the pace, pause or fallback of `codex`, and
        it goes first for the models it serves
    - to use it: `amh task start ...
        --model gpt-6.2-sol`; such workers are not paused for `codex` while
        it has quota
- shadow mode (default): computes actions, logs `shadow: would ...`
    once per change, changes nothing
- live mode: sole writer of proxy `priority` (soonest weekly reset first,
    exhausted at 0) and of `disabled` only for `quota.deny`;
    never disables an exhausted credential, since a pool with
    every credential disabled has no provider; redeems
- files in the state folder
    - `quota-snapshot.json`: atomic, read by amh; older than
        15 min means a dead observer, so every pool is unknown
    - `quota-events.jsonl`: samples and events; rotated at 8 MB to `.1`
    - `quota-redeem.journal`: write-ahead log of redemptions
    - `quota-notices.json`, `amh-quota-appeared.txt`: amh side
- the watcher's minute pass (`quota_observer::watcher_pass`)
    clears Claude's session limit evidence on `quota_appeared` and
    tells about a dead observer
- priority pausing (`src/quota_pause.rs`, main machine, in
    the watcher's pass)
    - the main manager is told of the first pause in 24 h, and once when
        a pause lasts 3 h; other switches are only in the log and in
        `amh quota status`
    - burn comes from the proxy's token log (`base/src/quota_tokens.rs`):
        the account shows whole percents only, a tick every hour or two when
        burn is low; the ticks of the last 48 h teach how many tokens (input 1,
        cache read 0.1, cache write 1.25, output 5) make 1 %, and the tokens of
        the last hour then give the burn now
        - a silent log is no burn as long as the collector shows that
            it runs (table `up` of the usage store: since when, until when
            it lost nothing); an idle account gets no fresh reading, so
            waiting for one would hold everybody for good
        - no use of the log when the collector has not shown itself for
            20 min (without `up`: when the log is silent that long), when
            it has a hole, saw under 3 % of ticks, or
            shows two credentials with one email: then burn is fitted to
            the percentages (`quota_pace`), one change per hour
    - ceiling:
        the most a provider can burn without running dry before a refill
    - more wait: burn minus its uncertainty is above the ceiling, in
        the last hour and since the last change (up to 6 h); in proportion to
        the excess, at most once an hour
    - fewer wait: burn of the last hour, and of the last 20 min,
        plus its uncertainty is under the ceiling; 3 workers every 20 min,
        highest priority first; for Claude 5 every 10 min while
        the last hour is under 0.6 of the ceiling
        - only workers with something to do count: a turn or
            background command, a ready item, or an undelivered message;
            the others in between are let back for free
        - one let back is reminded of its ready items at once,
            whatever `remind.*_idle_s` says; if
            it has not worked within 3 min (no turn, no background command),
            the next one gets its place
    - the main manager is told once when workers wait while burn of
        the last hour stays under half of the ceiling for 30 min more, or
        is unknown for 1 h
    - order: `amh task priorities` (unread urgent, numbers lower first,
        unset last)
    - never wait: managers, guests, `hold.never`, `launch.priority_tasks`,
        held agents, other machines' tasks
    - waiting: `omnigent::send` refuses all but the human's messages and
        those that quote them (`decide::quotes_human`: `Human (verbatim):`,
        `amh forward`), with which also earlier queued ones to that agent go;
        others are retried, and the sender is told: at once on this machine,
        after 10 min on another, no reminders or revival;
        a turn already running goes on
    - `quota-pause.json` in the state folder; older than 15 min
        (dead watcher or observer) pauses nobody
    - the main manager is told when a pause starts and ends;
        `amh quota status` shows it; `quota.priority_pause = "false"`
        turns it off
- a session's own limit pause: `docs/internals/session-quota-pauses.md`
- notices once per key via `quota-notices.json`, to `quota.notify_task`
    (default: the main manager)
    - observer dead, proxy unreadable twice, actuator failed twice,
        uncertain or rejected redemption

settings (dotted keys, `env.toml` or `config.toml`)
- `quota.proxy_key_file` (required for the observer), `quota.proxy_url`
- `quota.deny`: comma list of auth file names never to use;
    a new credential is used at once
- `quota.redeem`: `"true"`
    - Claude: only for the weekly limit: weekly reading at least 99 %, or
        at least 90 % with a proxy cooldown that ends with the weekly window
        (a burst between two readings)
    - an account reset in this cycle is not published as exhausted
- `quota.notify_task`
- `quota.apikeys`: comma list naming the proxy's `claude-api-key` entries in
    config order (the management API shows no names)
- `quota.apikey.<name>.monthly_usd`: monthly limit in USD;
    wins over `monthly_tokens`; used, pace, used-up check and
    late priority are all in USD
    - spend per request from the usage store columns `model`,
        `input_uncached`, `cache_read`, `cache_write`, `output`
        (includes reasoning) and `raw` (`tokens.cache_creation_1h_tokens`,
        `speed`)
    - prices: `PRICES` in `quota_apikey.rs` (official pricing page, dated);
        cache write 1.25x (5m) / 2x (1h) input; fast 2x;
        haiku-5-5 prompts over 100K tokens 5x
    - a model missing from `PRICES` counts as 0 but is printed as `UNPRICED`;
        add it to the table
    - the store has no batch, web-search or long-context-tier flags for
        other models, so those are not priced
- `quota.apikey.<name>.monthly_tokens`: monthly limit in `total` tokens of
    the proxy usage store; no source exposes it, so unset means unknown
- `quota.usage_db` (default: `stats.usage_db`, else
    `~/.local/state/proxy-usage/requests.sqlite`)
    - days of the month without any request in the store are named in
        the status: spend is then a lower bound

api keys (`quota_apikey`)
- usage: sum of `total` (or USD, see `monthly_usd`) per `auth_index`
    (in each row's `raw`) of the usage store since the UTC month start;
    burn over the last 6 h
- reset: next UTC month start; need = quota left / hours left
- priority: keys are queued for use by when they reset,
    like the subscriptions: a usable key last request not refused)
    is ranked among the Claude subscriptions by its reset time
    (the UTC month end); any other key is held at -1; set via
    `PATCH claude-api-key` by index
- a key refused for lack of credit is also closed to `claude-*`
    (`excluded-models`), so that agents do not fail on
    it once the subscriptions are out.
    After the 6 h hold amh opens it again, but only while
    a subscription is available: one request then finds out whether
    there is credit
    - `amh quota status` says NO CREDIT until a request works,
        also after the hold and in a new month
    - `monthly_usd` is our own setting:
        Anthropic's prepaid credit does not come back at the month's end
- `proxy_actions` never touches them; only this step writes their priority

tests: `cargo test quota`
- pure tables and random-input properties in `quota_core`; fake proxy on
    a real socket for full cycles, crash, timeout, shadow, new credential in
    `quota_observer`
