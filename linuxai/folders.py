"""What the small model is given to work from, what it answered from it, and asking again once that changes.

The folders are the playbooks: small, versioned files the human can open and edit. Nothing about the small model itself
changes, only what's put in front of it. So for every question it's kept which folders it saw, in which version; when
one of them changes, the same questions are asked again, the ones it had right included, to see what the change fixed and
whether it broke anything.
"""

from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Callable
from dataclasses import replace
from pathlib import Path

from . import decide

MOST = 8000  # characters of folders put in front of one question


def clean(text: str) -> str:
    """A folder as the small model reads it: without the ids and counts, which change without the content changing."""
    return re.sub(r"[ \t]*<!--.*?-->", "", text, flags=re.DOTALL).strip()


def version(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()[:10] if text else ""


def together(facts: str, questions: list[decide.Question], folders: dict[str, str], local: bool) -> tuple[str, list[decide.Question]]:
    """The facts and the questions with what the folders say put in. A small local model only follows a folder that's right
    beside the question (measured, docs/THINKING.md); a hosted one gets it after the facts, once for all the questions."""
    shown = "\n\n".join(f"=== {name} ===\n{text}" for name, text in folders.items() if text)
    if not shown:
        return facts, questions
    says = f"What the playbook says:\n{shown[:MOST]}" + ("\n[cut here: the rest wasn't read]" if len(shown) > MOST else "")
    if not local:
        return f"{facts}\n\n{says}", questions
    turn = "Now the text at the top, by those rules. "
    return facts, [replace(q, ask=f"{says}\n\n" + ("" if turn in q.ask else turn) + q.ask) for q in questions]


def question(d: dict) -> decide.Question:
    return decide.Question(**d)


def as_dict(q: decide.Question) -> dict:
    return {"name": q.name, "ask": q.ask, "options": q.options, "kind": q.kind, "about": q.about}


def leaned_on(ask: Callable[[dict[str, str]], tuple[str, float]], folders: dict[str, str]) -> tuple[str, dict[str, tuple[str, float]]]:
    """Which folders an answer rests on, found by asking without them: in words, and every answer. `ask` answers the same
    question from the folders it's given."""
    have = {n: t for n, t in folders.items() if t}
    got = {"all": ask(have)}
    if not have:
        return "no folder says anything about this", got
    got["none"] = ask({})
    if len(have) > 1:
        got |= {f"without {n}": ask({m: t for m, t in have.items() if m != n}) for n in have}
    choice, p = got["all"]
    moved = lambda k: got[k][0] != choice or abs(got[k][1] - p) >= 0.2  # noqa: E731
    on = [n for n in have if moved("none" if len(have) == 1 else f"without {n}")]
    if on:
        return f"leaned on: {', '.join(on)}", got
    return ("leaned on the folders together" if moved("none") else "same answer without any folder"), got


class Asked:
    """The latest questions, with what each was answered from. Kept on this machine in one file."""

    KEEP, ROUND, LONGEST = 200, 40, 12_000

    def __init__(self, path: Path | str | None = None):
        self.path = Path(path) if path else None
        self.items: list[dict] = []
        self.versions: dict[str, str] = {}  # each folder as last read, to notice an edit made by hand
        self.queue: list[int] = []
        self.round: dict[str, list[int]] = {}  # how the questions asked again so far came out
        if self.path and self.path.exists():
            try:
                kept = json.loads(self.path.read_text())
                self.items, self.versions, self.queue, self.round = kept["items"], kept["versions"], kept["queue"], kept["round"]
            except (OSError, ValueError, KeyError) as e:
                print(f"linuxai mind: couldn't read the questions asked before ({e}); starting over", flush=True)
                self.path.replace(self.path.with_suffix(".unreadable"))

    def save(self) -> None:
        if self.path:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            tmp = self.path.with_suffix(".tmp")
            tmp.write_text(json.dumps({"items": self.items, "versions": self.versions, "queue": self.queue, "round": self.round}))
            tmp.replace(self.path)

    def add(self, n: int, facts: str, q: decide.Question, saw: dict[str, str], choice: str, p: float, private: bool, outside: bool) -> None:
        """`saw`: every folder meant for the question, with its version ("" when it was empty or not to be shown)."""
        if len(facts) <= self.LONGEST:
            self.items = [*self.items, {"n": n, "facts": facts, "q": as_dict(q), "saw": saw, "guess": choice, "now": choice, "p": p,
                                        "right": None, "private": private, "outside": outside}][-self.KEEP:]

    def get(self, n: int) -> dict | None:
        return next((i for i in self.items if i["n"] == n), None)

    def settle(self, kind: str, about: str, right: str) -> list[dict]:
        """The right answer to these is known now."""
        found = [i for i in self.items if question(i["q"]).sort == kind and (i["q"]["about"] or i["facts"])[:600] == about]
        for i in found:
            i["right"] = right
        return found

    def changed(self, folder: str) -> None:
        """Ask again whatever this folder is meant for: what has a known right answer first, then the newest."""
        for_it = sorted((i for i in self.items if folder in i["saw"]), key=lambda i: (i["right"] is None, -i["n"]))
        self.queue += [i["n"] for i in for_it[:self.ROUND] if i["n"] not in self.queue]

    def read(self, folder: str, text: str) -> None:
        """A folder as it is now. One that was read before and is different has changed, whoever changed it."""
        v = version(text)
        if self.versions.get(folder, v) != v:
            self.changed(folder)
        self.versions[folder] = v

    def again(self, i: dict, choice: str, p: float, saw: dict[str, str]) -> str:
        """The answer to a question asked again. Says how it came out."""
        was, i["now"], i["p"], i["saw"] = i["now"], choice, p, saw
        if i["right"]:
            how = {(False, True): "fixed", (True, False): "broken", (True, True): "still right", (False, False): "still wrong"}[
                was == i["right"], choice == i["right"]]
        else:
            how = "same" if was == choice else "different"
        self.round.setdefault(how, []).append(i["n"])
        return how

    def finish(self) -> dict[str, list[int]]:
        done, self.round = self.round, {}
        return done
