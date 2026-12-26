"""Folders of what the AI has seen in apps (linuxai/seen.py): kept, asked about, and kept small."""

import base64
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from linuxai import decide, tools
from linuxai.config import Config
from linuxai.memory import Memory
from linuxai.seen import DAY, Seen, folder_for
from linuxai.tools import Toolbox, is_own_path

convert = shutil.which("magick") or shutil.which("convert")
pictures = pytest.mark.skipif(not convert, reason="needs ImageMagick")


def jpeg(size="1600x1200", what="plasma:red-blue"):
    return subprocess.run([convert, "-size", size, what, "jpeg:-"], capture_output=True, check=True).stdout


class Clock:
    t = 1_800_000_000.0

    def __call__(self):
        return self.t


@pytest.fixture()
def kept(tmp_path):
    clock = Clock()
    s = Seen(tmp_path / "seen", clock=clock, read=lambda b: "words of " + b[:8].decode(errors="replace"))
    return s, clock


def test_each_kind_of_app_has_its_folder():
    assert folder_for("org.mozilla.Thunderbird") == folder_for("", "https://mail.google.com/mail/u/0") == "email"
    assert folder_for("libreoffice-calc") == folder_for("", "https://docs.google.com/spreadsheets/d/1") == "spreadsheet"
    assert folder_for("", "https://example.com/?next=https://mail.google.com/") == "browser"
    assert folder_for("", "https://example.com/mail.google.com/") == folder_for("", "about:tab") == "browser"
    assert folder_for("com.example.Load Board") == "load-board" and folder_for() == "screen" and folder_for("../..") == "screen"


def test_the_same_picture_is_kept_once_and_words_are_read_when_needed(kept):
    s, clock = kept
    a = s.keep("email", b"AAAA", title="Inbox")
    clock.t += 60
    assert s.keep("email", b"AAAA") == a and len(s.items("email")) == 1
    clock.t += 60
    s.keep("email", b"BBBB", url="https://x.test/reset?key=SECRET#k")
    new, old = s.items("email")
    assert new["words"] is None and s.words(new) == "words of BBBB" and s.items("email")[0]["words"] == "words of BBBB"
    assert new["url"] == "https://x.test/reset" and old["title"] == "Inbox"
    assert (s.root / f"{a}.jpg").stat().st_mode & 0o077 == 0
    with pytest.raises(ValueError):
        s.items("../../etc")


@pictures
def test_old_pictures_shrink_then_go_and_their_words_stay(kept):
    s, clock = kept
    big = jpeg()
    s.read = lambda b: "the words"
    s.keep("email", big)
    clock.t += 8 * DAY
    assert s.tidy()["shrunk"] == 1 and s.tidy()["shrunk"] == 0
    i = s.items("email")[0]
    assert 0 < len(s.picture(i)) < len(big) / 2 and i["words"] == "the words"
    clock.t += 30 * DAY
    assert s.tidy()["pictures"] == 1
    i = s.items("email")[0]
    assert s.picture(i) == b"" and s.words(i) == "the words"
    clock.t += 180 * DAY
    assert s.tidy()["gone"] == 1 and s.items("email") == []


def test_a_full_folder_loses_its_oldest_pictures_first(kept):
    s, clock = kept
    s.most = 5000
    for n in range(4):
        clock.t += 1
        s.keep("email", bytes([65 + n]) * 1500)
    s.keep("browser", b"Z" * 1500)
    new_to_old = s.items("email")
    assert s.size("email") <= 5000 and s.picture(new_to_old[0]) and not s.picture(new_to_old[-1])
    assert len(new_to_old) == 4 and s.words(new_to_old[-1]).startswith("words of A")
    assert s.picture(s.items("browser")[0])
    s.most = 10
    s.tidy()
    assert s.items("email") == []


def test_off_keeps_nothing_and_clear_empties_one(kept, monkeypatch):
    s, _ = kept
    s.keep("email", b"A"), s.keep("browser", words="page")
    assert s.clear("email") == 1 and [f["folder"] for f in s.folders()] == ["browser"]
    monkeypatch.setenv("LINUXAI_SEEN", "off")
    off = Seen(s.root)
    assert off.keep("email", b"A") is None and not (s.root / "email").exists()


class FakeScreen:
    path = "/"

    def request(self, op, **kw):
        return {"ok": True, "data": base64.b64encode(b"SHOT").decode(), "origin": [0, 0], "app": "thunderbird", "title": "Re: rate"}


class FakeCore:
    shared = ["system"]

    def request(self, op, **kw):
        return {"ok": True, "shared": self.shared}


@pytest.fixture()
def tb(tmp_path, monkeypatch):
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "home"))
    cfg = Config()
    cfg.mode = "auto"
    t = Toolbox(cfg, Memory(cfg), asker=lambda q, o: "no")
    t.screen, t.core, t.seen.read = FakeScreen(), FakeCore(), lambda b: "The rate is $1,850"
    return t


def test_a_screenshot_can_be_asked_about_later(tb, monkeypatch):
    asked = []

    def small(uses, text, questions, picture=b""):
        asked.append((uses, text, questions[0], picture))
        return decide.Decisions(uses, {"asked": {"choice": "yes", "p": 0.9}}, 0.1)
    monkeypatch.setattr(tools.decide, "decide", small)
    monkeypatch.setattr(tools, "fit_picture", lambda b: b"fit:" + b)
    tb.t_screen("shot", app="thunderbird")
    tb.outside_seen = False
    assert "email: 1 kept" in tb.t_seen("list") and tb.outside_seen
    assert "$1,850" in tb.t_seen("read", folder="email", find="rate") and "aren't in it" in tb.t_seen("read", folder="email", find="zzz")
    assert "quick decisions are off" in tb.t_seen("ask", folder="email", question="Over $1,800?") and not asked
    tb.decider = lambda: "local:qwen3-4b"
    assert "yes (90% sure)" in tb.t_seen("ask", folder="email", question="Over $1,800?")
    assert asked[-1][3] == b"" and "$1,850" in asked[-1][1]
    # A hosted service reads a folder only once the human shares that one.
    tb.decider = lambda: "jev"
    assert "hasn't shared" in tb.t_seen("ask", folder="email", question="Over $1,800?") and len(asked) == 1
    tb.core.shared = ["seen/browser"]
    assert "hasn't shared" in tb.t_seen("ask", folder="email", question="Over $1,800?") and len(asked) == 1
    tb.core.shared = ["seen/email"]
    assert "words and picture" in tb.t_seen("ask", folder="email", question="Over $1,800?") and asked[-1][3] == b"fit:SHOT"
    monkeypatch.setenv("LINUXAI_SEEN_PICTURES", "off")
    tb.t_seen("ask", folder="email", question="Over $1,800?")
    assert asked[-1][3] == b""


def test_a_file_can_be_asked_about_but_not_a_kept_screen_by_its_path(tb, tmp_path, monkeypatch):
    monkeypatch.setattr(tools.decide, "decide", lambda uses, text, q, picture=b"": decide.Decisions(uses, {"asked": {"choice": "no" if "7 loads" in text else "yes", "p": 0.8}}, 0.1))
    f = tmp_path / "week.txt"
    f.write_text("7 loads")
    tb.decider = lambda: "local:x"
    assert tb.t_seen("ask", path=str(f), question="More than 9 loads?").startswith("no")
    tb.t_screen("shot", app="thunderbird")
    kept = next((tb.seen.root / "email").glob("*.json"))
    tb.decider, tb.core.shared = (lambda: "jev"), ["seen/files"]
    assert "give its id" in tb.t_seen("ask", path=str(kept), question="?")


def test_what_was_seen_is_outside_however_its_opened(tb):
    home = Path(tb.config.home)
    assert is_own_path(home / "notes.md", (home,)) and is_own_path(home, (home,))
    tb.t_screen("shot", app="thunderbird")
    kept = next((tb.seen.root / "email").glob("*.json"))
    assert not is_own_path(kept, (home,)) and not is_own_path(home, (home,)) and is_own_path(home / "notes.md", (home,))
    tb.outside_seen = False
    tb.t_read_file(str(kept))
    assert tb.outside_seen


def test_a_picture_goes_to_the_services_in_the_shape_they_take(monkeypatch):
    sent = []

    def post(url, body, timeout, key=None, direct=False, more=None):
        sent.append((body, more))
        return {"answers": {"asked": {"type": "noul", "noul": 0.8}}} if "typesafe" in url else {"answers": [{"type": "predicate", "name": "asked", "probability": 0.8}]}
    monkeypatch.setattr(decide, "_post", post)
    monkeypatch.setenv("TYPESAFE_API_KEY", "k"), monkeypatch.setenv("OPENAI_API_KEY", "k")
    q = [decide.Question("asked", "Paid?")]
    decide.decide("jev", "words", q, picture=b"JPG")
    body, more = sent[-1]
    (ref, asset), = body["assets"].items()
    assert body["state"] == {"text": "words", "picture": ref} and more == {"TypeSafe-Danger-Zone-Images": "true"}
    assert asset == {"type": "image", "format": "jpg", "data_base64": base64.b64encode(b"JPG").decode()}
    decide.decide("jev", "words", q)
    assert sent[-1][0]["state"] == "words" and "assets" not in sent[-1][0] and sent[-1][1] is None
    decide.decide("openai", "words", q, picture=b"JPG")
    assert [p["type"] for p in sent[-1][0]["input"][0]["content"]] == ["input_text", "input_image"]
    with pytest.raises(ValueError):
        decide.decide("local:x", "words", q, picture=b"JPG")


@pictures
def test_a_kept_picture_is_made_the_size_they_take():
    for size in ("3000x1000", "200x100", "1200x900"):
        out = tools.fit_picture(jpeg(size))
        w, h = map(int, subprocess.run([*tools._imagemagick("identify"), "-format", "%w %h", "-"], input=out, capture_output=True, check=True).stdout.split())
        assert 280 <= w <= 1568 and 280 <= h <= 1568
    assert tools.fit_picture(b"") == b"" and tools.fit_picture(b"not a picture") == b""
