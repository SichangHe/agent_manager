# Records on disk
(authored by agents)

records, all under the work-log root (`work_logs` in `env.toml`)
- task file `NAME.md`
    - frontmatter: `status` `runat` `managerat` `is_manager` `tool`
        `pending_task_items`
        - `priority`: whole number, lower first, set by
            `amh task priority TASK N|none`; clients read
            `amh task priorities --json` (tag → number or null, in order)
            - each reply of the human in the thread adds 1, so
                the thread moves behind others of similar priority;
                large gaps keep a task in place
        - `runat`: agent address `omnigent://ID`, or `retired`
        - `status`: `running` `long_running` `blocked` (+ `blocked_on`)
            `done`
        - item starting `🧑 ` = the human's request
    - body: free text; whole-line `(notes)`; `(pending)` blocks
- `TODO.md`: sections `current:` `human pending:` `low priority:`
    `previous:`, rows `NAME.md ADDRESS`
- `manager_mail/PREFIX-UID.txt`: stored human email, `Subject:` line then
    body
- name of a task file without `.md` = tag in email subjects `[tag]`
