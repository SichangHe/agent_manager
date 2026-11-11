stats (`src/stats.rs`): how many agents ran over time, cheaply
- 🧑 "stats in the future on how many agents had been running in the past and have some viz etc. Do efficiently"

files, all in `AMH_STATE_DIR/stats/`
- `min-DAY.csv`: one row per minute, appended by the watcher
- `hour-DAY.csv`: hourly rollup of a finished day, or a backfilled day
- `stats.html`: last 14 days, hourly; redrawn by the watcher every 15 min
- retention (`maintain`, on the first sample of each day)
    - minute files rolled up once their day ends; deleted after 14 days
    - hour files deleted after 366 days
- row: `t,load1,active,busy,sessions,starts,fails,closes,tool,model,account,manager,quota`
    - breakdowns are `key:value|key:value`; `,|:` in keys become `_`
    - empty `load1/busy/sessions` = unknown (backfilled rows)
    - hourly: counters summed, gauges averaged per sample, quota max

meanings
- active: tasks with status running, long_running or blocked
- busy: active whose Omnigent session is `running`
- sessions: active whose session is not `missing`
- starts/fails: `task start`, `agent replace`, `manager rotate` with exit 0 / nonzero
    - `detached` lines skipped; the detached child logs the exit
- closes: `task close` exit 0
- model: of the task's last start in the action log, else `default`
- manager: the manager task's name, else 8 chars of its session id
- quota: per principal, max `used_pct` over its windows, from `quota-snapshot.json`

sampling (`Sampler`, in watcher `scan_agents`, once a minute)
- reuses the scan's statuses (`omnigent::begin_scan`), so no extra Omnigent calls
    - listing all sessions takes ~12 s, so the total session count is not sampled
- follows `amh-actions.log` from a byte offset; restarts from 0 if it shrank
- logs `stats: 60 samples took N ms in all` hourly to the watcher log

backfill (`Sampler::open`, at watcher start)
- one pass over the whole action log, plus `agent record changed` events from `amh-events.jsonl` and the `events` table
- replayed per minute: start → active; close or non-active status → inactive
- writes hour files only for days before the first minute file that lack one; idempotent
- quota from `quota-events.jsonl` samples, per hour max
- caveat: before events began (2026-10-12) a task finished without `task close` stays active

views
- `amh stats --days N`: sparklines and top keys; over 2 days uses hourly points
- `--html PATH`: same page as the watcher's; inline SVG, no external files
