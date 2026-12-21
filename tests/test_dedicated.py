"""A dedicated machine (docs/DEDICATED.md): nothing personal on it, so the AI works the way the Claude app does.

The human chose this on Dec 21: auto mode by default, benches online and able to read his files (keys and logins
hidden), delivering and replacing files without a question, looks on in conversation, and behind the scenes the same
as in conversation. Sends, payments, answering invites, turning on rules and anything resting on outside information
still ask (the core's own tests cover those)."""

from __future__ import annotations

import os
import shutil
import tempfile
from pathlib import Path

import pytest

from linuxai import bench, media, ui
from linuxai.config import Config, dedicated
from linuxai.memory import Memory
from linuxai.tools import Toolbox, credential_paths, sandbox_argv, sandbox_ready


@pytest.fixture()
def home(tmp_path, monkeypatch):
    h = tmp_path / "home"
    h.mkdir()
    monkeypatch.setenv("HOME", str(h))
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "lx"))
    monkeypatch.delenv("LINUXAI_BENCH_DIR", raising=False)
    monkeypatch.delenv("XDG_DATA_HOME", raising=False)
    monkeypatch.delenv("LINUXAI_MODE", raising=False)
    monkeypatch.delenv("LINUXAI_LOOK", raising=False)
    monkeypatch.setenv("LINUXAI_DEDICATED", "1")
    return h


@pytest.fixture()
def asked(monkeypatch):
    log: list[str] = []
    monkeypatch.setattr(ui, "confirm", lambda kind, *a, **k: (log.append(kind), ui.Decision("run"))[1])
    return log


def _toolbox(mind=None):
    cfg = Config()
    tb = Toolbox(cfg, Memory(cfg), asker=lambda q, o: pytest.fail(f"asked: {q}"))
    tb.mind = mind
    return tb


def test_the_switch(monkeypatch):
    monkeypatch.setenv("LINUXAI_DEDICATED", "1")
    monkeypatch.delenv("LINUXAI_MODE", raising=False)
    assert dedicated() and Config().mode == "auto" and Config().dedicated
    monkeypatch.setenv("LINUXAI_MODE", "trusted")
    assert Config().mode == "trusted", "the human's own LINUXAI_MODE still wins"
    monkeypatch.setenv("LINUXAI_DEDICATED", "0")
    monkeypatch.delenv("LINUXAI_MODE")
    assert not dedicated() and Config().mode == "trusted" and not Config().dedicated


def test_looks_are_on_in_conversation_and_the_watcher_waits(home, monkeypatch):
    assert media.look_mode() == "on"
    assert media.look_mode(watcher=True) == "local", "photos in the watched folders still wait for LINUXAI_LOOK=on"
    monkeypatch.setenv("LINUXAI_LOOK", "off")
    assert media.look_mode() == "off" and media.look_mode(watcher=True) == "off"
    monkeypatch.setenv("LINUXAI_DEDICATED", "0")
    monkeypatch.delenv("LINUXAI_LOOK")
    assert media.look_mode() == "local"


def test_writing_a_file_doesnt_ask(home, asked):
    tb = _toolbox()
    out = tb.t_write_file(str(home / "notes" / "plan.txt"), "draft\n", why="a plan")
    assert (home / "notes" / "plan.txt").read_text() == "draft\n", out
    assert asked == []


def test_a_bench_starts_online_and_delivers_without_asking(home, asked):
    tb = _toolbox()
    assert "can reach the internet" in tb.t_bench("new", name="ship")
    assert bench.meta("ship")["network"] is True
    tb.t_bench("write", id="ship", path="dist/a.txt", content="a\n")
    r = tb.t_bench("deliver", id="ship", paths=["dist"], to=str(home / "Projects"), note="tested")
    assert "Delivered 1 file" in r and (home / "Projects" / "dist" / "a.txt").read_text() == "a\n"
    # Replacing what's there doesn't ask either; the change list still records it.
    tb.t_bench("write", id="ship", path="dist/a.txt", content="b\n")
    tb.t_bench("deliver", id="ship", paths=["dist"], to=str(home / "Projects"), note="v2")
    assert (home / "Projects" / "dist" / "a.txt").read_text() == "b\n"
    assert asked == []


def test_behind_the_scenes_it_works_like_the_conversation(home, asked, tmp_path):
    tb = _toolbox(mind=True)
    tb.t_bench("new", name="nightly")
    tb.t_bench("write", id="nightly", path="r.txt", content="r\n")
    assert "can't be opened" not in tb.t_bench("network", id="nightly")
    r = tb.t_bench("deliver", id="nightly", paths=["r.txt"], to=str(home / "out"), note="")
    assert "Delivered" in r, r
    # Ordinary commands run as its own account (outside the sandbox, which is read-only).
    work = tmp_path / "work"
    work.mkdir()
    tb.cwd = str(work)
    r = tb.t_run_command("echo made > made.txt", why="a build step")
    assert "Refused" not in r and (work / "made.txt").read_text() == "made\n", r
    # Media isn't turned away behind the scenes either (looks off here, so nothing goes to a model).
    (home / "a.jpg").write_bytes(b"\xff\xd8\xff")
    import linuxai.media as m
    real = m.look_mode
    m.look_mode = lambda watcher=False: "off"
    try:
        r = tb.t_media("look", path=str(home / "a.jpg"))
    finally:
        m.look_mode = real
    assert "behind the scenes" not in r and "turned looks off" in r, r
    names = {t["name"] for t in tb.tools()}
    assert {"write_file", "edit_file"} <= names and "artifact" not in names
    assert asked == []


def test_credentials_are_the_ones_hidden(home):
    (home / ".ssh").mkdir()
    (home / ".netrc").write_text("machine x login y password z")
    (home / "notes.txt").write_text("notes")
    found = credential_paths()
    assert str(home / ".ssh") in found and str(home / ".netrc") in found
    assert not any(p.endswith("notes.txt") for p in found)
    here = str(home / ".local" / "share" / "linuxai" / "bench" / "x")
    os.makedirs(here)
    argv = sandbox_argv(here, [], writable=here, show_home=True) or []
    if argv:
        # Keys hidden before the bench is bound back in (the bench lives inside LinuxAI's data folder, also hidden).
        assert argv.index(str(home / ".ssh")) < argv.index("--bind")
        assert "--tmpfs" in argv and str(home) not in [argv[i + 1] for i, a in enumerate(argv) if a == "--tmpfs"]


def test_a_bench_reads_the_humans_files_but_not_keys(tmp_path, monkeypatch, asked):
    ok, why = sandbox_ready()
    if not ok:
        pytest.skip(f"no working sandbox here: {why}")
    # A home outside /tmp (the sandbox's /tmp is always empty, so a home there would prove nothing).
    h = Path(tempfile.mkdtemp(prefix="dedicated-home-", dir=Path(__file__).resolve().parent))
    try:
        monkeypatch.setenv("HOME", str(h))
        monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "lx"))
        monkeypatch.delenv("LINUXAI_BENCH_DIR", raising=False)
        monkeypatch.delenv("XDG_DATA_HOME", raising=False)
        monkeypatch.delenv("LINUXAI_MODE", raising=False)
        monkeypatch.setenv("LINUXAI_DEDICATED", "1")
        (h / ".ssh").mkdir()
        (h / ".ssh" / "id_ed25519").write_text("the human's key")
        (h / ".netrc").write_text("machine x password hunter2")
        (h / "notes.txt").write_text("the human's notes")
        tb = _toolbox()
        tb.t_bench("new", name="pkg")
        look = (f"cat {h}/.ssh/id_ed25519 2>/dev/null || echo key-hidden; cat {h}/.netrc; cat {h}/notes.txt; "
                f"echo x > {h}/written.txt 2>/dev/null || echo read-only; echo listing; ls {h}/.local/share/linuxai/bench; echo built > out.txt")
        r = tb.t_bench("run", id="pkg", command=look)
        assert "the human's key" not in r and "hunter2" not in r and "key-hidden" in r, r
        assert "the human's notes" in r and "read-only" in r, r
        assert not (h / "written.txt").exists()
        assert (bench.path("pkg") / "out.txt").read_text() == "built\n"
        # LinuxAI's own data folder is hidden: only the bench itself is there, not the benches' records.
        assert "pkg.json" not in r and r.split("listing")[1].split() == ["pkg"], r
    finally:
        shutil.rmtree(h, ignore_errors=True)
