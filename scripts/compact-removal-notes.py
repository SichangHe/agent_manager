#!/usr/bin/env python3
"""Keep each '(removed open item: ...)' note once in one task's body, in amh's SQLite state.

Repairs a task file that union merges grew before amh c7bc089 (human.md reached 6 MB, over the commit limit).
Usage: python3 -I compact-removal-notes.py [TASK.md] [STATE_DIR]   (defaults: human.md, ~/.local/state/amh)
Makes a backup of the database first, changes only the task's body (its frontmatter, so its open items, stays), and prints the sizes.
The watcher writes the smaller file at its next export; no restart is needed.
"""
import os, re, sqlite3, sys, time

name = sys.argv[1] if len(sys.argv) > 1 else "human.md"
state = os.path.expanduser(sys.argv[2] if len(sys.argv) > 2 else "~/.local/state/amh")
path = os.path.join(state, "amh.sqlite3")
backup = f"{path}.bak-compact-{int(time.time())}"
src = sqlite3.connect(path, timeout=60)
dst = sqlite3.connect(backup)
src.backup(dst)
dst.close()
src.isolation_level = None
src.execute("BEGIN IMMEDIATE")
row = src.execute("SELECT text FROM tasks WHERE name = ?", (name,)).fetchone()
if row is None:
    sys.exit(f"no task {name} in {path}")
stored = row[0]
has_old = src.execute("SELECT name FROM sqlite_master WHERE name = 'task_old_body'").fetchone()
old = "".join(r[0] for r in src.execute("SELECT text FROM task_old_body WHERE name = ? ORDER BY seq", (name,))) if has_old else ""
end = stored.index("\n---\n", 3) + 5
front = "".join(l for l in stored[:end].splitlines(True) if not l.startswith("older_body_bytes: "))
body = old + stored[end:]
mark = "(removed open item: "
first = body.find(mark)
if first < 0:
    src.execute("ROLLBACK")
    sys.exit("no removal notes; nothing to do")
out, seen, rest = body[:first], set(), body[first:]
starts = [m.start() for m in re.finditer(re.escape(mark), rest)]
for i, at in enumerate(starts):
    entry = rest[at:(starts[i + 1] if i + 1 < len(starts) else len(rest))].strip()
    if entry not in seen:
        seen.add(entry)
        out += entry + "\n\n"
src.execute("UPDATE tasks SET text = ? WHERE name = ?", (front + out, name))
if has_old:
    src.execute("DELETE FROM task_old_body WHERE name = ?", (name,))
src.execute("COMMIT")
print(f"{name}: {len(stored) + len(old)} -> {len(front) + len(out)} bytes, {len(seen)} distinct notes; backup {backup}")
