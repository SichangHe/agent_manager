"""Run with the path of a test amh binary. All sessions, messages and task files are synthetic."""

import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace

import omnigent_stub as stub


def exercise(binary, root, fault):
    started = threading.Event()
    scanned = threading.Event()
    release = threading.Event()
    stamp = int(time.time()) - 4000

    class Handler(stub.Handler):
        def answer(self, code, body):
            if fault in ("accepted", "accepted-replace") and body.get("queued") and not started.is_set():
                started.set()
                release.wait(10)
                return
            if "updated_at" in body:
                body.update(model_override="test", reasoning_effort="high", workspace=str(root),
                            updated_at=stamp if body.get("id") == "old" else int(time.time()), last_total_tokens=151000)
            return super().answer(code, body)

        def serve_v1(self, state, method, path, body):
            if fault in ("late-close", "late-replace") and path.endswith("/old") and not scanned.is_set():
                scanned.set()
                release.wait(10)
            if fault == "race" and path == "/v1/sessions" and method == "POST" and not started.is_set():
                started.set()
                release.wait(10)
            if path.endswith("/events") and body.get("type") == "message" and not started.is_set() and not fault.startswith("accepted"):
                started.set()
                if fault in ("reject", "close", "replace"):
                    return self.answer(200, {"queued": False})
                if fault not in ("restart", "late-close", "late-replace"):
                    release.wait(10)
                if fault == "kill":
                    return
            return super().serve_v1(state, method, path, body)

    server = stub.Server(("127.0.0.1", 0), Handler)
    server.state = stub.State(SimpleNamespace(fail_rate=0, latency_ms=0, history_delay_s=0.5 if fault == "accepted" else 0))
    server.state.sessions["old"] = dict(created_at=stamp, items=[], harness="claude-native")
    threading.Thread(target=server.serve_forever, daemon=True).start()
    logs, state = root / "logs", root / "state"
    logs.mkdir()
    state.mkdir()
    (state / "env.toml").write_text(f'work_logs = "{logs}"\nrenew.idle_min = 50\nrenew.agents = "*"\n'
                                    f'instructions.worker = "echo stub"\nomnigent.url = "http://127.0.0.1:{server.server_address[1]}"\n')
    (logs / "job.md").write_text("---\nstatus: running\ntool: claude\nrunat: omnigent://old\npending_task_items: []\n---\n")
    if fault == "guest":
        with (state / "env.toml").open("a") as config:
            config.write('guest.agent = "job.md"\n')
    if fault == "codex":
        server.state.sessions["old"]["harness"] = "codex-native"
        (logs / "job.md").write_text("---\nstatus: running\ntool: codex\ncodex_asked: true\nrunat: omnigent://old\npending_task_items: []\n---\n")
    (root / "sh").symlink_to("/bin/sh")
    env = dict(HOME=str(root), PATH=str(root), AMH_STATE_DIR=str(state), AMH_CFG_DIR=str(root / "config"),
               AMH_CLIENT="0", LD_PRELOAD=os.getenv("LD_PRELOAD", ""))

    def run(*args):
        return subprocess.Popen([binary, *args], env=env, cwd=root)

    def send(text):
        return run("tell", "agent", "job.md", text, "--from", "stub")

    try:
        assert run("task", "role", "job", "worker").wait(timeout=10) == 0
        with sqlite3.connect(state / "amh.sqlite3") as db:
            if fault != "unasked":
                db.execute("INSERT OR REPLACE INTO records VALUES (?,?)", ("renew:omnigent://old", f"written {stamp}"))
        if fault == "restart":
            env.update(AMH_DAEMON="1", AMHD_CRASH="after-send:1")
            daemon = run("daemon")
            try:
                for _ in range(100):
                    if db.execute("SELECT 1 FROM sqlite_master WHERE name = 'outbox'").fetchone():
                        break
                    time.sleep(0.05)
                db.execute("INSERT INTO outbox (id,channel,recipient,body,source) VALUES ('1','agent','omnigent://old','FIRST','stub')")
                db.commit()
                assert daemon.wait(timeout=15) != 0
                assert len(server.state.messages) == 1
                del env["AMHD_CRASH"]
                daemon = run("daemon")
                for _ in range(150):
                    if db.execute("SELECT state FROM outbox WHERE id='1'").fetchone() == ("delivered",):
                        break
                    time.sleep(0.05)
                else:
                    raise AssertionError("outbox did not recover")
                assert len(server.state.messages) == 1, len(server.state.messages)
            finally:
                daemon.kill()
                daemon.wait()
            return
        if fault in ("late-close", "late-replace"):
            slow = run("task", "close", "job", "--no-email") if fault == "late-close" else run("agent", "replace", "job", "SECOND", "--tool", "claude")
            assert scanned.wait(5)
            assert send("FIRST").wait(timeout=8) == 0
            release.set()
            assert slow.wait(timeout=8) != 0
            assert len(server.state.messages) == 1
            return
        first = send("FIRST")
        if fault in ("guest", "codex"):
            release.set()
            assert first.wait(timeout=10) == 0
            assert [m["session"] for m in server.state.messages] == ["old"]
            return
        assert started.wait(5)
        if fault == "unasked":
            release.set()
            assert first.wait(timeout=10) == 0
            sent = server.state.messages
            assert len(sent) == 1 and sent[0]["session"] != "old"
            assert all(words in sent[0]["text"] for words in ("may lack the newest", "with session old", "FIRST"))
            return
        if fault == "race":
            assert run("agent", "replace", "job", "SECOND", "--tool", "claude").wait(timeout=8) != 0
            release.set()
            assert first.wait(timeout=8) == 0
            assert sum("FIRST" in m["text"] for m in server.state.messages) == 1
            assert all(m["session"] != "old" for m in server.state.messages)
            return
        if fault in ("kill", "accepted", "accepted-replace"):
            first.kill()
            first.wait(timeout=5)
        if fault == "accepted-replace":
            release.set()
            assert run("agent", "replace", "job", "SECOND", "--tool", "claude").wait(timeout=10) == 0
            assert sum("FIRST" in m["text"] for m in server.state.messages) == 1
            return
        if fault in ("reject", "close", "replace"):
            assert first.wait(timeout=5) == 0
        if fault == "close":
            assert run("task", "close", "job", "--no-email").wait(timeout=5) != 0
            assert db.execute("SELECT count(*) FROM records WHERE name GLOB 'first:*'").fetchone() == (1,)
            return
        if fault == "replace":
            assert run("agent", "replace", "job", "SECOND", "--tool", "claude").wait(timeout=10) == 0
            assert len(server.state.messages) == 1
            body = server.state.messages[0]["text"]
            assert body.count("FIRST") == 1 and "SECOND" in body
            assert db.execute("SELECT count(*) FROM records WHERE name GLOB 'first:*'").fetchone() == (0,)
            return
        second = send("SECOND")
        if fault == "delay":
            time.sleep(0.5)
        release.set()
        assert second.wait(timeout=10) == 0
        if fault == "delay":
            assert first.wait(timeout=10) == 0
        messages = server.state.messages
        assert len({m["session"] for m in messages}) == 1 and messages[0]["session"] != "old"
        order = [("FIRST" in m["text"], "SECOND" in m["text"]) for m in messages]
        assert order == [(True, False), (False, True)], (fault, order)
    finally:
        release.set()
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    for case in ["restart", "reject", "delay", "kill", "close", "replace", "race", "guest", "codex",
                 "late-close", "late-replace", "accepted", "accepted-replace", "unasked"]:
        with tempfile.TemporaryDirectory() as folder:
            exercise(Path(sys.argv[1]).resolve(), Path(folder), case)
