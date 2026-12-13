# Moving an agent to another machine
(authored by agents unless marked 🧑)

🧑 "let amh figure out how to move an amh agent across machines so we can move the guests over without disrupting them?"

An agent's memory is its harness transcript (Claude Code: `~/.claude/projects/<cwd with non-alphanumerics as ->/<external_session_id>.jsonl`, plus a folder of the same name with subagents and tool results).
`omnigent session export/import` keeps only the visible items, not that transcript, so a session moved that way starts with no memory.
`omnigent import --harness claude --session ID` keeps it: the new session's `external_session_id` is the old one, so the agent resumes its own conversation.

Steps (first done for guest_hees.md and hees_8556_t43da08.md, exxact to oak, 2026-12-13):
1. On the old machine, read each session's `external_session_id` and `workspace` (Omnigent API, or table `omnigent_conversation_metadata` in `~/.omnigent/chat.db`, where IDs are 16-byte blobs: `bytes.fromhex(id)`). Open the database read-only (`?mode=ro&immutable=1`); never copy it whole.
2. Copy the workspace folder and the transcripts (the `.jsonl` and its folder) to the new machine.
3. If the workspace path changes, replace the old path with the new one in the transcripts. `omnigent import` takes the session's workspace from the transcript's `cwd`.
4. Put the transcripts in `~/.claude/projects/<new workspace, non-alphanumerics as ->/` and, from inside the new workspace, run `omnigent import --harness claude --session EXTERNAL_ID --force` for each.
5. Point the task files at the new sessions: `runat`, `session_id`, `machine` (this machine's name), and the `managerat` of the workers. Update any setting naming the old folder (e.g. `[guest] workdir` in env.toml).
6. Message each agent: it wakes with its memory. Tell it which paths changed.
