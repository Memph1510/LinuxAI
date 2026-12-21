"""Shared test settings."""

from __future__ import annotations

import pytest


@pytest.fixture(autouse=True)
def _not_dedicated_unless_asked(monkeypatch):
    """Tests run as an ordinary machine even on a LinuxAI laptop that ships /etc/linuxai/dedicated; the dedicated-machine
    tests (test_dedicated.py) turn it on themselves."""
    monkeypatch.setenv("LINUXAI_DEDICATED", "0")
