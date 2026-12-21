"""Dec 21, item 11 of the restriction sort: the AI browses freely and the browser stops where the human would be
committed (core/src/commit.rs). Reading pages doesn't put the per-site gate back; email and other outside
information still do."""

from __future__ import annotations

import pytest

from linuxai.config import Config
from linuxai.memory import Memory
from linuxai.tools import Toolbox


class FakeBrowser:
    def __init__(self):
        self.sent: list[tuple[str, dict]] = []

    def request(self, op, **args):
        self.sent.append((op, args))
        return {"ok": True, "tab": "T1", "url": "https://loads.example/", "title": "Loads", "text": "DAL-ATL", "controls": []}


@pytest.fixture()
def tb(tmp_path, monkeypatch):
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "lx"))
    cfg = Config()
    t = Toolbox(cfg, Memory(cfg), asker=lambda q, o: "no")
    t.browser = FakeBrowser()
    return t


def test_reading_a_page_then_clicking_is_just_browsing(tb):
    tb.t_browser("open", url="https://loads.example/")
    assert tb.outside_seen, "a page is still outside information for plans"
    tb.t_browser("click", tab="T1", target="Search")
    assert "taint" not in tb.browser.sent[-1][1]


def test_email_or_other_outside_information_still_gates_the_site(tb):
    tb.t_browser("open", url="https://loads.example/")
    tb.outside_seen = True  # say, an email's facts came in
    tb.t_browser("click", tab="T1", target="Search")
    assert tb.browser.sent[-1][1].get("taint") == "outside"
    tb.outside_seen = False  # a new turn
    assert not tb.outside_beyond_pages
