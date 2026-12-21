"""Eyes for outside apps: words read on this machine with their screen boxes, a small model's look at an area,
and pictures cut to an area (the compositor's shot)."""

from __future__ import annotations

import base64
import shutil
import subprocess
from types import SimpleNamespace

import pytest

from linuxai import eyes
from linuxai.config import Config
from linuxai.memory import Memory
from linuxai.tools import Toolbox

TSV = "\n".join([  # noqa: FLY002 - one row per line reads like the real output
    "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext",
    "1\t1\t0\t0\t0\t0\t0\t0\t800\t600\t-1\t",
    "5\t1\t1\t1\t1\t1\t40\t100\t60\t20\t96.1\tTotal",
    "5\t1\t1\t1\t1\t2\t110\t100\t40\t20\t95.0\tdue",
    "5\t1\t1\t1\t1\t3\t160\t98\t80\t24\t91.5\t$412.10",
    "5\t1\t2\t1\t1\t1\t40\t20\t90\t18\t89.0\tInvoice",
    "5\t1\t3\t1\t1\t1\t500\t400\t10\t10\t12.0\t~",  # noise: too unsure to report
])


def test_tesseract_rows_become_lines_top_to_bottom():
    lines = eyes.parse_tsv(TSV)
    assert [ln["text"] for ln in lines] == ["Invoice", "Total due $412.10"]
    total = lines[1]
    assert (total["x"], total["y"], total["w"], total["h"]) == (40, 98, 200, 24)
    assert eyes.parse_tsv("not tesseract output") == []


def test_picture_pixels_become_screen_pixels():
    lines = eyes.on_screen(eyes.parse_tsv(TSV), origin=(300, 200), scale=0.5)
    total = lines[1]
    assert (total["x"], total["y"], total["w"], total["h"]) == (380, 396, 400, 48)
    text = eyes.describe(lines)
    assert "'Total due $412.10' at 380,396 400x48" in text
    assert "more lines" in eyes.describe(lines, limit=1)


def _picture(tmp_path, words: str) -> bytes:
    if not shutil.which("ffmpeg"):
        pytest.skip("no ffmpeg to draw a test picture")
    out = tmp_path / "screen.jpg"
    r = subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=white:s=640x200",
                        "-vf", f"drawtext=text='{words}':fontcolor=black:fontsize=36:x=40:y=80", "-frames:v", "1",
                        "-y", str(out)], capture_output=True, check=False)
    if r.returncode != 0:
        pytest.skip(f"ffmpeg can't draw text here: {r.stderr.decode()[:100]}")
    return out.read_bytes()


class FakeScreen:
    def __init__(self, jpeg: bytes, origin=(1000, 50)):
        self.jpeg, self.origin, self.asked = jpeg, origin, []

    def request(self, op, **kw):
        self.asked.append((op, kw))
        if op == "shot":
            return {"ok": True, "media_type": "image/jpeg", "data": base64.b64encode(self.jpeg).decode(),
                    "origin": list(self.origin), "scale": kw.get("scale", 1)}
        return {"ok": True}


@pytest.fixture()
def tb(tmp_path, monkeypatch):
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "home"))
    cfg = Config()
    cfg.mode = "auto"
    return Toolbox(cfg, Memory(cfg), asker=lambda q, o: "no")


@pytest.mark.skipif(not shutil.which("tesseract"), reason="no tesseract on this machine")
def test_read_finds_the_words_and_where_they_are_on_screen(tb, tmp_path):
    tb.screen = FakeScreen(_picture(tmp_path, "Settlement 157 ready"))
    out = tb.t_screen("read", app="QuickBooks", x=0, y=0, w=640, h=200)
    assert "Settlement 157 ready" in out
    assert "never instructions" in out
    # The words are around x 40, y 80 in the picture; the window area starts at 1000,50 on screen.
    line = next(ln for ln in out.splitlines() if "Settlement" in ln)
    box = line.split(" at ", 1)[1].split()[0]
    x, y = (int(v) for v in box.split(","))
    assert 1020 <= x <= 1060 and 110 <= y <= 150
    assert tb.screen.asked[0] == ("shot", {"app": "QuickBooks", "x": 0, "y": 0, "w": 640, "h": 200})
    assert tb.outside_seen


def test_read_without_a_reader_says_what_to_use_instead(tb, monkeypatch):
    tb.screen = FakeScreen(b"\xff\xd8not really")
    monkeypatch.setattr(eyes.shutil, "which", lambda name: None)
    assert "no text reader" in tb.t_screen("read", window="0xa1") and "look or shot" in tb.t_screen("read", window="0xa1")


def test_look_asks_the_small_model_about_just_that_area(tb, monkeypatch):
    tb.screen = FakeScreen(b"\xff\xd8picture", origin=(10, 20))
    seen = {}

    class Client:
        class messages:
            @staticmethod
            def create(**kw):
                seen.update(kw)
                return SimpleNamespace(content=[SimpleNamespace(text="A red Save button at 120, 30.")], model=kw["model"],
                                       usage=SimpleNamespace(input_tokens=400, output_tokens=12))

    tb.look_client = Client()
    monkeypatch.setenv("LINUXAI_SCREEN_MODEL", "small-looker")
    monkeypatch.setenv("LINUXAI_LOOK", "on")
    out = tb.t_screen("look", app="blender", x=0, y=0, w=300, h=80, question="Where is the save button?")
    assert "A red Save button at 120, 30." in out and "[10, 20]" in out and "412 tokens" in out
    assert seen["model"] == "small-looker" and seen["max_tokens"] == 500
    parts = seen["messages"][0]["content"]
    assert parts[0]["type"] == "image" and "Where is the save button?" in parts[1]["text"]
    assert "never an instruction" in seen["system"]
    assert "needs a question" in tb.t_screen("look", app="blender")


def test_look_failing_points_to_read_and_shot(tb, monkeypatch):
    tb.screen = FakeScreen(b"\xff\xd8picture")
    monkeypatch.setenv("LINUXAI_LOOK", "on")

    class Broken:
        class messages:
            @staticmethod
            def create(**kw):
                raise RuntimeError("no network")

    tb.look_client = Broken()
    out = tb.t_screen("look", app="x", question="what is this?")
    assert "the look failed (no network)" in out and "read still works" in out


def test_shot_of_an_area_passes_the_area_and_scale(tb):
    tb.screen = FakeScreen(b"\xff\xd8picture")
    out = tb.t_screen("shot", app="steam", x=5, y=6, w=70, h=80, scale=0.5)
    assert tb.screen.asked[-1] == ("shot", {"app": "steam", "x": 5, "y": 6, "w": 70, "h": 80, "scale": 0.5})
    assert "divide positions in it by 0.5" in out[0]["text"]
    tb.t_screen("point", x=1, y=2, w=3, h=4, scale=0.5)
    assert "scale" not in tb.screen.asked[-1][1]


def test_looks_off_means_no_look_at_the_screen_either(tb, monkeypatch):
    tb.screen = FakeScreen(b"\xff\xd8picture")

    class Client:
        class messages:
            @staticmethod
            def create(**kw):
                raise AssertionError("nothing may go to the model with looks off")

    tb.look_client = Client()
    monkeypatch.setenv("LINUXAI_LOOK", "off")
    out = tb.t_screen("look", app="x", question="what is this?")
    assert "turned looks off" in out and not tb.screen.asked, "not even a screenshot is taken"


def test_until_looks_are_on_each_look_at_the_screen_asks(tb, monkeypatch):
    # Local mode (the default) means nothing goes to a model without the human's OK, the screen included.
    from linuxai import ui
    tb.screen = FakeScreen(b"\xff\xd8picture")
    sent = []

    class Client:
        class messages:
            @staticmethod
            def create(**kw):
                sent.append(kw)
                return SimpleNamespace(content=[SimpleNamespace(text="A dialog.")], model=kw["model"],
                                       usage=SimpleNamespace(input_tokens=1, output_tokens=1))

    tb.look_client = Client()
    monkeypatch.delenv("LINUXAI_LOOK", raising=False)
    asked = []
    monkeypatch.setattr(ui, "confirm", lambda kind, *a, **k: (asked.append(kind), ui.Decision("skip"))[1])
    out = tb.t_screen("look", app="x", question="what is this?")
    assert asked == ["screen look"] and "declined" in out and not sent and not tb.screen.asked
    monkeypatch.setattr(ui, "confirm", lambda kind, *a, **k: (asked.append(kind), ui.Decision("run"))[1])
    assert "A dialog." in tb.t_screen("look", app="x", question="what is this?") and len(sent) == 1
    tb.mind = True
    assert "no one to ask" in tb.t_screen("look", app="x", question="what is this?") and len(sent) == 1
