"""The AI's own workbench: it builds and tries things there without asking, and only the finished result reaches you."""

from __future__ import annotations

import json
import os
import socket

import pytest

from linuxai import bench, files, ui
from linuxai.config import Config
from linuxai.memory import Memory
from linuxai.tools import Toolbox, _Invalid, sandbox_ready


@pytest.fixture()
def home(tmp_path, monkeypatch):
    h = tmp_path / "home"
    h.mkdir()
    monkeypatch.setenv("HOME", str(h))
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "lx"))
    monkeypatch.delenv("LINUXAI_BENCH_DIR", raising=False)
    monkeypatch.delenv("XDG_DATA_HOME", raising=False)
    return h


@pytest.fixture()
def asked(monkeypatch):
    """What the human was asked, and what they answer (run unless a test says otherwise)."""
    log: list[str] = []
    answer = {"action": "run"}
    monkeypatch.setattr(ui, "confirm", lambda kind, *a, **k: (log.append(kind), ui.Decision(answer["action"]))[1])
    return log, answer


def _toolbox(mind=None):
    cfg = Config()
    cfg.mode = "ask"
    tb = Toolbox(cfg, Memory(cfg), asker=lambda q, o: pytest.fail(f"asked: {q}"))
    tb.mind = mind
    return tb


def _sandbox_or_skip():
    ok, why = sandbox_ready()
    if not ok:
        pytest.skip(f"no working sandbox here: {why}")


def test_a_bench_is_a_private_folder_of_its_own(home):
    b = bench.new("Fuel report script", "for the monthly fuel numbers")
    assert b["id"] == "fuel-report-script"
    folder = home / ".local" / "share" / "linuxai" / "bench" / "fuel-report-script"
    assert b["path"] == str(folder) and folder.is_dir()
    assert oct(folder.stat().st_mode & 0o777) == "0o700" and oct(folder.parent.stat().st_mode & 0o777) == "0o700"
    assert bench.new("Fuel report script")["id"] == "fuel-report-script-2"
    bench.write(b["id"], "src/report.py", "print('ok')\n")
    assert bench.read(b["id"], "src/report.py") == "print('ok')\n"
    assert bench.tree(b["id"]) == [("src/report.py", 12)]
    assert {m["id"] for m in bench.listing()} == {"fuel-report-script", "fuel-report-script-2"}
    bench.drop(b["id"])
    assert not folder.exists()


@pytest.mark.parametrize("bad", ["../outside.txt", "/etc/passwd", "src/../../x", "bench.json"])
def test_nothing_is_written_outside_its_bench(home, bad):
    b = bench.new("x")
    with pytest.raises(bench.BenchError):
        bench.write(b["id"], bad, "nope")


def test_a_link_out_of_the_bench_is_refused(home):
    b = bench.new("x")
    (home / "mine.txt").write_text("the human's")
    os.symlink(home / "mine.txt", os.path.join(b["path"], "link.txt"))
    with pytest.raises(bench.BenchError):
        bench.write(b["id"], "link.txt", "changed")
    with pytest.raises(bench.BenchError):
        bench.read(b["id"], "link.txt")
    assert (home / "mine.txt").read_text() == "the human's"


@pytest.mark.parametrize("bad", ["", "../x", "X", "a/b"])
def test_refused_ids(home, bad):
    with pytest.raises(bench.BenchError):
        bench.path(bad)


def test_writing_reading_and_copying_in_never_ask(home):
    tb = _toolbox()
    (home / "project").mkdir()
    (home / "project" / "main.py").write_text("print(1)\n")
    (home / ".config" / "linuxai").mkdir(parents=True)
    (home / ".config" / "linuxai" / "env").write_text("ANTHROPIC_API_KEY=sk-test-not-real\n")
    r = tb.t_bench("new", name="Try the fix", why="their script crashes")
    assert "try-the-fix" in r
    assert "Wrote" in tb.t_bench("write", id="try-the-fix", path="notes.md", content="plan")
    assert tb.t_bench("read", id="try-the-fix", path="notes.md") == "plan"
    r = tb.t_bench("copy_in", id="try-the-fix", paths=[str(home / "project")])
    assert "in/project" in r and (home / "project" / "main.py").read_text() == "print(1)\n"
    assert "in/project/main.py" in tb.t_bench("files", id="try-the-fix")
    assert tb.outside_seen, "the human's files may have come from anyone"
    assert json.loads((bench.path("try-the-fix") / "bench.json").read_text())["outside"] is True
    # Its keys never go in, on their own or inside a folder.
    with pytest.raises(_Invalid):
        tb.t_bench("copy_in", id="try-the-fix", paths=[str(home / ".config" / "linuxai")])
    r = tb.t_bench("copy_in", id="try-the-fix", paths=[str(home)])
    assert "Left out" in r
    assert not list((bench.path("try-the-fix") / "in").rglob("env"))


def test_its_commands_change_only_the_bench(home, tmp_path, monkeypatch):
    _sandbox_or_skip()
    tb = _toolbox()
    (home / "mine.txt").write_text("the human's")
    secrets = tmp_path / "xdg"
    secrets.mkdir()
    (secrets / "core.sock").write_text("")
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(secrets))
    tb.t_bench("new", name="build")
    tb.t_bench("write", id="build", path="hello.sh", content="echo built > out.txt\n")
    r = tb.t_bench("run", id="build", command="bash hello.sh && cat out.txt && echo $HOME && pwd")
    here = str(bench.path("build").resolve())
    assert "exit code: 0" in r and "built" in r and r.count(here) == 2, r
    assert (bench.path("build") / "out.txt").read_text() == "built\n"
    r = tb.t_bench("run", id="build", command=f"echo x > {home}/mine.txt; echo y > /etc/linuxai-x; echo z > /usr/linuxai-x; ls {secrets}; "
                   "(getent hosts example.com || echo no-network)")
    assert r.count("Read-only file system") == 2, r
    assert "core.sock" not in r and "no-network" in r, r
    assert (home / "mine.txt").read_text() == "the human's"


def test_a_long_run_is_stopped(home):
    _sandbox_or_skip()
    tb = _toolbox()
    tb.t_bench("new", name="slow")
    r = tb.t_bench("run", id="slow", command="echo started; sleep 30", timeout=2)
    assert "started" in r and "stopped after 2s" in r, r


def test_the_internet_is_the_humans_call(home, asked):
    log, answer = asked
    tb = _toolbox()
    tb.t_bench("new", name="deps")
    answer["action"] = "skip"
    assert "declined" in tb.t_bench("network", id="deps", why="fetch the project's packages")
    assert not bench.meta("deps")["network"]
    answer["action"] = "run"
    assert "can reach the internet now" in tb.t_bench("network", id="deps", why="fetch the project's packages")
    assert bench.meta("deps")["network"] and log == ["bench network", "bench network"]
    assert "already" in tb.t_bench("network", id="deps")
    assert not bench.new("other")["network"], "only that bench"


def test_the_internet_reaches_a_bench_only_when_opened(home, asked):
    _sandbox_or_skip()
    srv = socket.socket()
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    port = srv.getsockname()[1]
    tb = _toolbox()
    tb.t_bench("new", name="net")
    probe = f"(exec 3<>/dev/tcp/127.0.0.1/{port} && echo connected) 2>/dev/null || echo refused"
    assert "refused" in tb.t_bench("run", id="net", command=probe)
    tb.t_bench("network", id="net", why="test")
    assert "connected" in tb.t_bench("run", id="net", command=probe)
    srv.close()


def test_delivering_asks_and_labels_what_it_brings(home, asked):
    log, answer = asked
    tb = _toolbox()
    tb.t_bench("new", name="report")
    tb.t_bench("write", id="report", path="dist/report.py", content="print('fuel')\n")
    tb.t_bench("write", id="report", path="dist/README.md", content="how to run it\n")
    answer["action"] = "skip"
    r = tb.t_bench("deliver", id="report", paths=["dist"], to=str(home / "Projects"), note="tested on November")
    assert "declined" in r and not (home / "Projects").exists()
    answer["action"] = "run"
    r = tb.t_bench("deliver", id="report", paths=["dist"], to=str(home / "Projects"), note="tested on November")
    assert "Delivered 2 file(s)" in r and log == ["deliver", "deliver"]
    out = home / "Projects" / "dist" / "report.py"
    assert out.read_text() == "print('fuel')\n"
    lab = files.labels(out)
    if lab:  # file systems without labels are fine
        assert lab.get("made_by") == "ai" and "November" in lab.get("why", "")
    # Only into the human's own folders, only from the bench.
    with pytest.raises(_Invalid):
        tb.t_bench("deliver", id="report", paths=["dist"], to="/etc", note="")
    with pytest.raises(_Invalid):
        tb.t_bench("deliver", id="report", paths=["../.."], to=str(home), note="")


def test_behind_the_scenes_it_builds_but_nothing_leaves(home, asked):
    log, _ = asked
    tb = _toolbox(mind=True)
    assert any(t["name"] == "bench" for t in tb.tools())
    tb.t_bench("new", name="quiet")
    tb.t_bench("write", id="quiet", path="a.txt", content="a")
    assert "can't be opened" in tb.t_bench("network", id="quiet")
    assert "nothing leaves" in tb.t_bench("deliver", id="quiet", paths=["a.txt"], to=str(home), note="")
    assert log == [] and not (home / "a.txt").exists()


def test_a_bench_open_to_the_internet_sees_none_of_the_humans_files(tmp_path, monkeypatch, asked):
    """Once a bench can reach the internet, anything it can read could leave: so the human's home isn't there."""
    _sandbox_or_skip()
    import shutil
    import tempfile
    from pathlib import Path
    # A home outside /tmp (the sandbox's /tmp is always empty, so a home there would prove nothing).
    h = Path(tempfile.mkdtemp(prefix="bench-home-", dir=Path(__file__).resolve().parent))
    try:
        monkeypatch.setenv("HOME", str(h))
        monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "lx"))
        monkeypatch.delenv("LINUXAI_BENCH_DIR", raising=False)
        monkeypatch.delenv("XDG_DATA_HOME", raising=False)
        (h / ".ssh").mkdir()
        (h / ".ssh" / "id_ed25519").write_text("the human's key")
        (h / "notes.txt").write_text("the human's notes")
        tb = _toolbox()
        tb.t_bench("new", name="pkg")
        tb.t_bench("copy_in", id="pkg", paths=[str(h / "notes.txt")])
        look = f"cat {h}/.ssh/id_ed25519 {h}/notes.txt 2>/dev/null || echo hidden; cat in/notes.txt; echo built > out.txt; cat out.txt"
        r = tb.t_bench("run", id="pkg", command=look)
        assert "the human's key" in r, "offline, the bench may read (not change) the human's files: " + r
        tb.t_bench("network", id="pkg", why="fetch the project's packages")
        r = tb.t_bench("run", id="pkg", command=look)
        assert "the human's key" not in r and "hidden" in r, r
        assert r.count("the human's notes") == 1 and "built" in r, "what was copied in, and the bench's own work, stay: " + r
        assert (bench.path("pkg") / "out.txt").read_text() == "built\n"
    finally:
        shutil.rmtree(h, ignore_errors=True)
