"""The conversation in the Workspace: the same Agent and Toolbox, shown as a chat beside your files."""

from __future__ import annotations

import os
import stat
import threading
import time

import pytest

from linuxai import files, talk, ui
from linuxai.config import Config
from linuxai.core_client import Core
from linuxai.memory import Memory
from linuxai.tools import Toolbox


@pytest.fixture()
def convo():
    c = talk.Conversation()
    ui.set_backend(c)
    yield c
    ui.set_backend(None)


def _until(pred, timeout=5.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if pred():
            return True
        time.sleep(0.02)
    return False


def _open(c: talk.Conversation, role: str) -> dict | None:
    return next((e for e in reversed(c.entries) if e["role"] == role and e["id"] in c.waiting and not c.waiting[e["id"]]), None)


class ScriptedAgent:
    """Stands in for the Agent: talks, shows its work and asks, through ui like the real one."""

    def __init__(self):
        self.got = []

    def turn(self, text):
        ui.say("\nLet me look.")
        ui.out(ui.dim("→ ls ~/Pictures"))
        d = ui.confirm("command", "", editable="ls ~/Pictures", suggest_prefix="ls")
        self.got.append(("confirm", d.action, d.text, d.always))
        if d.action == "run":
            ui.out("  IMG_2041.jpg")
            self.got.append(("asked", ui.ask(ui.magenta("  your answer> "))))
        ui.say(" Done.")


def _run(c, agent):
    t = threading.Thread(target=c.run, args=(agent,), daemon=True)
    t.start()
    return t


def test_a_turn_shows_words_work_and_a_step_to_decide(convo):
    agent = ScriptedAgent()
    _run(convo, agent)
    r = convo.hear("show my pictures")
    assert r == {"ok": True, "queued": True}
    assert _until(lambda: _open(convo, "confirm"))
    card = _open(convo, "confirm")
    assert card["kind"] == "command" and card["editable"] == "ls ~/Pictures" and card["prefix"] == "ls"
    assert "→ ls ~/Pictures" in card["text"], "the step it's asking about is what it just showed"
    roles = [e["role"] for e in convo.entries]
    assert roles[:3] == ["human", "ai", "work"]
    assert convo.entries[1]["text"] == "Let me look.", "the AI's words, without the terminal's line break"
    assert "\x1b[" not in convo.entries[2]["text"], "no terminal colors"
    assert convo.history()["busy"] is True

    # You edit the command and run it.
    assert convo.decide(card["id"], "run", "ls -la ~/Pictures")["ok"]
    assert _until(lambda: _open(convo, "question"))
    assert agent.got[0] == ("confirm", "run", "ls -la ~/Pictures", "")
    assert card["decided"] == "ran"
    # What you type while it's asking you is your answer.
    qid = _open(convo, "question")["id"]
    assert convo.hear("the red truck")["answered"] == qid
    assert _until(lambda: not convo.busy)
    assert agent.got[1] == ("asked", "the red truck")
    assert convo.entries[-1]["role"] == "ai" and convo.entries[-1]["text"] == " Done."


def test_history_waits_for_changes_and_returns_only_whats_new(convo):
    convo.say("hello")
    rev = convo.history()["rev"]
    assert convo.history(since=rev)["entries"] == []
    threading.Timer(0.2, lambda: convo.say(" there")).start()
    t0 = time.monotonic()
    r = convo.history(since=rev, wait=5)
    assert time.monotonic() - t0 < 3
    assert [e["text"] for e in r["entries"]] == ["hello there"]
    # A page that knew a later revision (the service restarted) gets everything.
    assert len(convo.history(since=rev + 999)["entries"]) == 1


def test_typing_at_a_step_tells_it_what_to_do_instead_and_skip_says_why(convo):
    agent = ScriptedAgent()
    _run(convo, agent)
    convo.hear("show my pictures")
    assert _until(lambda: _open(convo, "confirm"))
    convo.hear("no, look in Downloads")
    assert _until(lambda: agent.got)
    assert agent.got[0] == ("confirm", "redirect", "no, look in Downloads", "")
    convo.hear("again")
    assert _until(lambda: _open(convo, "confirm"))
    card = _open(convo, "confirm")
    convo.decide(card["id"], "always")
    assert _until(lambda: len(agent.got) >= 2)
    assert agent.got[1] == ("confirm", "run", "", "ls"), "always allow: the prefix it suggested"
    assert _until(lambda: _open(convo, "question"))
    convo.stop()
    assert _until(lambda: not convo.busy)


def test_decide_only_answers_whats_waiting(convo):
    convo.say("hi")
    assert convo.decide(convo.entries[-1]["id"], "run")["ok"] is False
    assert convo.decide(999, "run")["ok"] is False
    assert convo.hear("   ")["ok"] is False


def test_stop_ends_a_turn_that_is_waiting_or_working(convo):
    agent = ScriptedAgent()
    _run(convo, agent)
    convo.hear("show my pictures")
    assert _until(lambda: _open(convo, "confirm"))
    card = _open(convo, "confirm")
    assert convo.stop()["stopped"] is True
    assert _until(lambda: not convo.busy)
    assert card["decided"] == "stopped" and not agent.got, "the step never ran"
    assert "stopped" in convo.entries[-1]["text"] or "interrupted" in convo.entries[-1]["text"]

    class Busy:
        def turn(self, text):
            while True:  # a long step in Python
                time.sleep(0.01)

    c2 = talk.Conversation()
    _run(c2, Busy())
    c2.hear("count forever")
    assert _until(lambda: c2.busy)
    c2.stop()
    assert _until(lambda: not c2.busy), "Stop interrupts the turn"
    assert "stopped" in c2.entries[-1]["text"]


def test_the_toolbox_asks_in_the_conversation(convo, tmp_path, monkeypatch):
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "lx"))
    cfg = Config()
    cfg.mode = "ask"
    out = {}

    def turn():  # the Toolbox lives in the turn's thread, as in the service
        tb = Toolbox(cfg, Memory(cfg), asker=convo.question)
        out["a"] = tb.t_ask_human("Which truck?", ["Red", "Blue"])

    th = threading.Thread(target=turn, daemon=True)
    th.start()
    assert _until(lambda: _open(convo, "question"))
    q = _open(convo, "question")
    assert q["text"] == "Which truck?" and q["options"] == ["Red", "Blue"]
    convo.decide(q["id"], "answer", "2")
    th.join(5)
    assert out["a"] == "The human answered: Blue"
    assert q["answered"] == "Blue"


def test_the_socket_is_yours_alone_and_answers_requests(convo, tmp_path):
    path = str(tmp_path / "talk.sock")
    server = talk.serve(convo, path)
    try:
        assert stat.S_IMODE(os.stat(path).st_mode) == 0o600
        c = Core(path=path, timeout=10)
        assert c.request("say", text="hello")["queued"] is True
        h = c.request("history", since=0)
        assert h["entries"][0]["role"] == "human" and h["entries"][0]["text"] == "hello"
        assert c.request("shell", cmd="true")["ok"] is False
    finally:
        server.shutdown()
        server.server_close()


def test_files_view_lists_and_opens_only_your_files(tmp_path, monkeypatch):
    home = tmp_path / "home"
    (home / "Documents").mkdir(parents=True)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.delenv("LINUXAI_FILES_ROOTS", raising=False)
    old = home / "Documents" / "old.txt"
    old.write_text("old notes")
    os.utime(old, (1_000_000, 1_000_000))
    doc = home / "Documents" / "March expenses.docx"
    doc.write_bytes(files.markdown_to_docx("# March expenses\n\n- Fuel: $612.40\n"))
    (home / "Documents" / "blob.bin").write_bytes(b"\0\1\2" * 100)
    (home / ".hidden").write_text("not listed")

    listed = talk.list_files()["files"]
    names = [os.path.basename(f["path"]) for f in listed]
    assert names[-1] == "old.txt", "newest first"
    assert ".hidden" not in names

    r = talk.open_file(str(doc))
    assert r["ok"] and r["kind"] == "document"
    assert "# March expenses" in r["text"] and "Fuel: $612.40" in r["text"]
    assert talk.open_file(str(old))["text"] == "old notes"
    assert talk.open_file(str(home / "Documents" / "blob.bin"))["kind"] == "other"
    outside = tmp_path / "secret.txt"
    outside.write_text("no")
    assert talk.open_file(str(outside))["ok"] is False
    assert talk.open_file(str(home / "Documents" / ".." / ".." / "secret.txt"))["ok"] is False
    assert talk.open_file(str(home / "missing.txt"))["ok"] is False
    if files.label(doc, about="Truck expenses for March") == "":
        hits = talk.list_files("truck march")["files"]
        assert hits and hits[0]["path"] == str(doc) and hits[0]["labels"]["about"] == "Truck expenses for March"
