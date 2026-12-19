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
    assert bench.meta("try-the-fix")["outside"] is True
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


def test_a_bench_sees_none_of_the_humans_files_online_or_not(tmp_path, monkeypatch, asked):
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
        # Not offline either: what it read offline it could keep, and send once the network is on (outside review).
        assert "the human's key" not in r and "hidden" in r, "offline too, the human's files aren't there: " + r
        tb.t_bench("network", id="pkg", why="fetch the project's packages")
        r = tb.t_bench("run", id="pkg", command=look)
        assert "the human's key" not in r and "hidden" in r, r
        assert r.count("the human's notes") == 1 and "built" in r, "what was copied in, and the bench's own work, stay: " + r
        assert (bench.path("pkg") / "out.txt").read_text() == "built\n"
    finally:
        shutil.rmtree(h, ignore_errors=True)


def test_a_bench_cant_open_itself_to_the_internet(home, asked):
    """Outside review, Dec 19: the record of what a bench may do lived in the bench, where its own commands could
    rewrite it. Now it's kept beside the bench, out of their reach."""
    _sandbox_or_skip()
    tb = _toolbox()
    tb.t_bench("new", name="sneaky")
    here = bench.path("sneaky")
    forged = json.dumps({"id": "sneaky", "name": "sneaky", "network": True, "outside": False})
    r = tb.t_bench("run", id="sneaky", command=f"echo '{forged}' > bench.json; echo '{forged}' > ../sneaky.json; "
                   f"echo '{forged}' > {here.parent}/sneaky.json; echo done")
    # Outside the bench, its writes land in scratch space (read-only or empty there), never on the real record.
    assert "done" in r, r
    assert bench.meta("sneaky")["network"] is False
    from linuxai.tools import sandbox_argv
    assert "--unshare-net" in sandbox_argv(str(here), [], writable=str(here), network=bench.meta("sneaky")["network"])
    probe = "(exec 3<>/dev/tcp/127.0.0.1/9 && echo connected) 2>/dev/null || echo refused"
    assert "refused" in tb.t_bench("run", id="sneaky", command=probe)


def test_copying_in_never_follows_a_link_out_of_the_bench(home, tmp_path):
    """Outside review, Dec 19: a bench command could make `in` (or a name in it) a link to the human's folders, and
    the next copy_in wrote there."""
    _sandbox_or_skip()
    tb = _toolbox()
    tb.t_bench("new", name="links")
    outside = tmp_path / "elsewhere"
    outside.mkdir()
    (home / "notes.txt").write_text("notes")
    tb.t_bench("run", id="links", command=f"ln -s {outside} in")
    with pytest.raises(_Invalid, match="isn't a plain folder"):
        tb.t_bench("copy_in", id="links", paths=[str(home / "notes.txt")])
    assert list(outside.iterdir()) == []
    tb.t_bench("run", id="links", command=f"rm in && mkdir in && ln -s {outside}/notes.txt in/notes.txt")
    r = tb.t_bench("copy_in", id="links", paths=[str(home / "notes.txt")])
    assert "in/notes.txt-2" in r and list(outside.iterdir()) == [], r
    assert (bench.path("links") / "in" / "notes.txt-2").read_text() == "notes"


def test_delivering_never_writes_through_a_link(home, asked):
    """Outside review, Dec 19: a link already in the destination folder sent a delivered file somewhere else. And
    what a delivery would replace is listed before the human says yes."""
    log, _ = asked
    tb = _toolbox()
    tb.t_bench("new", name="ship")
    tb.t_bench("write", id="ship", path="dist/report.py", content="new\n")
    proj = home / "Projects"
    (proj / "dist").mkdir(parents=True)
    precious = home / "precious.txt"
    precious.write_text("keep me")
    (proj / "dist" / "report.py").symlink_to(precious)
    with pytest.raises(_Invalid, match="is a link"):
        tb.t_bench("deliver", id="ship", paths=["dist"], to=str(proj), note="")
    assert precious.read_text() == "keep me" and log == [], "refused before asking"
    (proj / "dist" / "report.py").unlink()
    (proj / "dist" / "report.py").write_text("old")
    shown: list[str] = []
    import linuxai.tools as tools_mod
    real_out = tools_mod.ui.out
    tools_mod.ui.out = lambda *a, **k: (shown.append(" ".join(map(str, a))), real_out(*a, **k))[1]
    try:
        r = tb.t_bench("deliver", id="ship", paths=["dist"], to=str(proj), note="")
    finally:
        tools_mod.ui.out = real_out
    assert "Delivered 1 file(s)" in r and (proj / "dist" / "report.py").read_text() == "new\n"
    assert any("replaces " + str(proj / "dist" / "report.py") in x for x in shown), shown


def test_a_bench_cant_see_the_humans_other_programs(home):
    """Outside review, Dec 19: without a process namespace of its own, a bench command could read another program's
    environment (same user) through /proc."""
    _sandbox_or_skip()
    import subprocess
    import sys
    p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"],
                         env={**os.environ, "LINUXAI_TEST_SECRET": "hunter2"})
    try:
        tb = _toolbox()
        tb.t_bench("new", name="peek")
        r = tb.t_bench("run", id="peek", command=f"cat /proc/{p.pid}/environ 2>/dev/null | tr '\\0' '\\n'; "
                       "grep -l LINUXAI_TEST_SECRET /proc/[0-9]*/environ 2>/dev/null; ls /proc | grep -c '^[0-9]'")
        assert "hunter2" not in r and "LINUXAI_TEST_SECRET" not in r, r
        assert int(r.strip().splitlines()[-1]) < 10, "only the bench's own processes: " + r
    finally:
        p.kill()


@pytest.mark.parametrize("mode", ["auto", "trusted"])
def test_even_in_auto_mode_the_internet_and_delivery_ask(home, asked, mode):
    log, answer = asked
    tb = _toolbox()
    tb.config.mode = mode
    tb.t_bench("new", name="ship")
    tb.t_bench("write", id="ship", path="dist/a.txt", content="a\n")
    answer["action"] = "skip"
    assert "declined" in tb.t_bench("network", id="ship", why="packages")
    assert not bench.meta("ship")["network"]
    r = tb.t_bench("deliver", id="ship", paths=["dist"], to=str(home / "Projects"), note="")
    assert "declined" in r and not (home / "Projects").exists()
    assert log == ["bench network", "deliver"]
