"""Artifacts: what the AI makes for you to look at, kept with every version, shown as a card in the conversation."""

from __future__ import annotations

import json

import pytest

from linuxai import artifacts, files, talk, ui
from linuxai.config import Config
from linuxai.memory import Memory
from linuxai.tools import Toolbox

PAGE = "<!doctype html><h1>Fuel by month</h1><script>document.title='ok'</script>"


@pytest.fixture()
def home(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "lx"))
    monkeypatch.delenv("LINUXAI_ARTIFACTS_DIR", raising=False)
    (tmp_path / "home").mkdir()
    return tmp_path / "home"


@pytest.fixture()
def convo():
    c = talk.Conversation()
    ui.set_backend(c)
    yield c
    ui.set_backend(None)


def _toolbox(mind=None):
    cfg = Config()
    cfg.mode = "ask"
    # Nobody answers: if the tool asked, the test would hang or be refused, so getting a result shows it didn't ask.
    tb = Toolbox(cfg, Memory(cfg), asker=lambda q, o: pytest.fail(f"asked: {q}"))
    tb.mind = mind
    return tb


def test_versions_are_kept_side_by_side_and_never_written_over(home):
    a = artifacts.make("Fuel by month", "html", PAGE, note="January and February")
    assert a["id"] == "fuel-by-month" and a["version"] == 1
    folder = home / "Artifacts" / "fuel-by-month"
    assert (folder / "v1.html").read_text() == PAGE
    b = artifacts.update("fuel-by-month", PAGE.replace("Fuel", "Fuel and tolls"), note="Added tolls")
    assert b["version"] == 2 and b["versions"] == 2
    assert (folder / "v1.html").read_text() == PAGE, "the first version stays as it was"
    assert "tolls" in (folder / "v2.html").read_text()
    assert artifacts.read("fuel-by-month")["version"] == 2
    old = artifacts.read("fuel-by-month", 1)
    assert old["content"] == PAGE and [n["note"] for n in old["notes"]] == ["January and February", "Added tolls"]
    # Another with the same title is its own artifact, not a version of this one.
    assert artifacts.make("Fuel by month", "svg", "<svg/>")["id"] == "fuel-by-month-2"
    assert next(x["id"] for x in artifacts.listing()) == "fuel-by-month-2"
    assert artifacts.which(folder / "v2.html") == ("fuel-by-month", 2)
    assert artifacts.which(home / "Documents" / "v2.html") is None


def test_each_version_is_labelled_as_made_by_the_ai(home):
    a = artifacts.make("Route plan", "markdown", "# Route\n- Campbell NY\n- Lakeland FL", note="first draft")
    lab = files.labels(a["path"])
    if not lab:
        pytest.skip("this file system doesn't keep labels")
    assert lab["made_by"] == "ai" and lab["about"] == "Route plan"


@pytest.mark.parametrize("aid", ["../etc", "fuel/../../x", "", "A", ".hidden", "x" * 80])
def test_only_artifacts_can_be_read(home, aid):
    artifacts.make("Fuel by month", "html", PAGE)
    with pytest.raises(artifacts.ArtifactError):
        artifacts.read(aid)


def test_what_isnt_an_artifact_is_refused(home):
    with pytest.raises(artifacts.ArtifactError):
        artifacts.make("", "html", PAGE)
    with pytest.raises(artifacts.ArtifactError):
        artifacts.make("x", "exe", PAGE)
    with pytest.raises(artifacts.ArtifactError):
        artifacts.make("x", "html", "   ")
    with pytest.raises(artifacts.ArtifactError):
        artifacts.make("x", "html", "a" * (artifacts.MAX_BYTES + 1))
    a = artifacts.make("x", "html", PAGE)
    with pytest.raises(artifacts.ArtifactError):
        artifacts.read(a["id"], 7)


def test_the_tool_makes_one_without_asking_and_it_shows_in_the_conversation(home, convo):
    tb = _toolbox()
    out, err = tb.execute("artifact", {"op": "make", "title": "Fuel by month", "kind": "html", "content": PAGE,
                                       "note": "January and February"})
    assert not err, out
    assert "fuel-by-month" in out and "beside the conversation" in out
    card = [e for e in convo.entries if e["role"] == "artifact"]
    assert len(card) == 1 and card[0]["artifact"] == {"id": "fuel-by-month", "title": "Fuel by month", "kind": "html",
                                                       "version": 1, "note": "January and February"}
    out, err = tb.execute("artifact", {"op": "update", "id": "fuel-by-month", "content": PAGE + "<p>March</p>", "note": "Added March"})
    assert not err, out
    cards = [e["artifact"]["version"] for e in convo.entries if e["role"] == "artifact"]
    assert cards == [1, 2], "each version gets its own card"
    out, _ = tb.execute("artifact", {"op": "read", "id": "fuel-by-month", "version": 1})
    assert PAGE in out and "<p>March</p>" not in out
    out, _ = tb.execute("artifact", {"op": "list"})
    assert "fuel-by-month  html  v2  Fuel by month" in out
    out, err = tb.execute("artifact", {"op": "update", "id": "nope", "content": PAGE})
    assert err and "no artifact" in out


def test_the_workspace_reads_an_artifact_through_the_conversation(home, convo):
    artifacts.make("Fuel by month", "html", PAGE)
    r = talk.handle(convo, {"op": "artifact", "id": "fuel-by-month"})
    assert r["ok"] and r["content"] == PAGE and r["kind"] == "html" and r["version"] == 1
    assert not talk.handle(convo, {"op": "artifact", "id": "../../etc/passwd"})["ok"]
    # Opening the file from your files opens it as what it is.
    opened = talk.open_file(str(home / "Artifacts" / "fuel-by-month" / "v1.html"))
    assert opened["artifact"] == {"id": "fuel-by-month", "version": 1}
    json.dumps(r)  # goes over the socket as one line of JSON


def test_behind_the_scenes_there_are_no_artifacts(home):
    names = {t["name"] for t in _toolbox(mind=object()).tools()}
    assert "artifact" not in names
    assert "artifact" in {t["name"] for t in _toolbox().tools()}


def test_in_the_terminal_an_artifact_is_named_with_where_it_is(home, capsys):
    ui.set_backend(None)
    out, err = _toolbox().execute("artifact", {"op": "make", "title": "Plan", "kind": "markdown", "content": "# Plan"})
    assert not err, out
    assert "Plan" in capsys.readouterr().out
