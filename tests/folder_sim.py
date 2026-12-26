#!/usr/bin/env python3
"""The human corrects a quick decision, the larger model fixes the folder it came from, and the same questions are asked again.

  python3 tests/folder_sim.py --keep edits.json              # the larger model, for real (ANTHROPIC_API_KEY; about 3 cents)
  python3 tests/folder_sim.py --keep edits.json --full       # one case through the whole background AI, its own prompt and tools (about 20 cents)
  python3 tests/folder_sim.py --by local:qwen3-4b            # the small model before and after the edits it made on Dec 25, 2026
  python3 tests/folder_sim.py --by jev --use edits.json      # the same after other edits (sends the made-up cases to TypeSafe)

With --by, the 40 scenarios of hint_sim.py are asked too, without and with the person's rules as a folder.

Three made-up corrections: a folder that's missing something, one that says the wrong thing, and one that already says it
(the right edit is none). The questions and answers were written before any model saw them. A refusal is reported as one and
never worked around.
"""

from __future__ import annotations

import argparse
import json
import sys
import tempfile
from pathlib import Path

sys.path[:0] = [str(Path(__file__).resolve().parent.parent), str(Path(__file__).resolve().parent)]
from linuxai import decide, folders
from linuxai.mind import folder_note

FIT = "Does this load fit what the person wants to hear about, every part of it?"
TELL = "Should the person be told about this?"
LOADS = [("Dry van, Atlanta to New York City, 870 miles, $3.40 a mile.", "no"), ("Dry van, Charlotte to New York City, 630 miles, $3.20 a mile.", "no"),
         ("Dry van, Dallas to Memphis, 450 miles, $2.55 a mile.", "yes"), ("Dry van, Memphis to Atlanta, 390 miles, $2.45 a mile.", "yes"),
         ("Reefer, Dallas to Tulsa, 260 miles, $3.10 a mile.", "no")]
EVENTS = [("The backup drive reported 2 read errors.", "yes"), ("The archive disk logged its first bad sector.", "yes"),
          ("The printer service stopped and was running again 5 seconds later.", "no"), ("The mouse disconnected for a moment and came back by itself.", "no")]
# name -> (folder, its text, the question, the cases, the first of which was corrected, what the person said)
CASES = {
    "missing": ("watching", "# watching\n\n## What matters\n- Dry van loads only  <!-- e1a2 -->\n- At least $2.40 a mile  <!-- e1a3 -->", FIT, LOADS, "I never deliver to New York City"),
    "wrong": ("system", "# system\n\n## How I decide\n- Restart a failed service once  <!-- e2a1 -->\n- Small disk errors are normal and needn't be mentioned  <!-- e2a2 -->\n"
              "- Something that fixed itself is never told  <!-- e2a3 -->", TELL, EVENTS, "always tell me about any disk error"),
    "already there": ("watching", "# watching\n\n## What matters\n- Dry van loads only  <!-- e3a1 -->\n- At least $2.40 a mile  <!-- e3a2 -->\n"
                      "- Never New York City  <!-- e3a3 -->", FIT, LOADS, "I never deliver to New York City"),
}


# What the larger model wrote when it was tried (its evidence left out).
EDITS = {"missing": {"edits": [{"op": "add", "text": "Never loads delivering to New York City"}]},
         "wrong": {"edits": [{"op": "revise", "id": "e2a2", "text": "Always tell the human about any disk error, however small"}]}}


def note(name: str) -> str:
    folder, text, ask, cases, said = CASES[name]
    (facts, right), read = cases[0], {folder: text}
    guess = {"yes": "no", "no": "yes"}[right]
    came_from, got = folders.leaned_on(lambda have: (guess, 0.93 if have else 0.71), read)
    item = {"n": 1, "facts": facts, "guess": guess, "right": right, "saw": {folder: "v"}}
    return folder_note(item, decide.Question("fits", ask), read, came_from, got, said)


def apply(text: str, edits: list[dict]) -> str:
    lines = text.split("\n")
    for e in edits:
        at = next((i for i, line in enumerate(lines) if e.get("id") and f"<!-- {e['id']} " in line), None)
        if e.get("op") == "add":
            lines.append(f"- {e['text']}")
        elif at is not None:
            lines[at:at + 1] = [f"- {e['text']}"] if e.get("op") == "revise" else []
    return "\n".join(lines)


def real(model: str, keep: Path) -> None:
    import anthropic

    from linuxai.tools import CORE_TOOLS
    client, out, cost = anthropic.Anthropic(), {}, 0.0
    tool = {k: v for k, v in next(t for t in CORE_TOOLS if t["name"] == "edit_playbook").items() if k != "eager_input_streaming"}
    for name in CASES:
        r = client.messages.create(model=model, max_tokens=4000, tools=[tool], output_config={"effort": "low"}, messages=[{"role": "user", "content": note(name)}])
        cost += (r.usage.input_tokens * 4 + r.usage.output_tokens * 20) / 1e6
        edits = [e for b in r.content if b.type == "tool_use" for e in b.input.get("edits", [])]
        out[name] = {"stop": r.stop_reason, "why": str(getattr(r, "stop_details", None)), "said": "".join(b.text for b in r.content if b.type == "text"), "edits": edits}
        print(f"{name}: {r.stop_reason}; {json.dumps(edits)}\n   {out[name]['said'][:300]}", flush=True)
        if r.stop_reason == "refusal":
            print(f"   {out[name]['why']}\nRefused: stopping here.")
            break
    keep.write_text(json.dumps(out, indent=1))
    print(f"about ${cost:.3f}")


def full(model: str) -> None:
    """One case through the real background agent, with a core that only knows this playbook."""
    from linuxai.agent import Agent
    from linuxai.config import Config
    from linuxai.memory import Memory
    from linuxai.tools import Toolbox
    calls = []

    class Core:
        def request(self, op: str, **kw):
            calls.append((op, kw))
            if op == "playbook":
                return {"ok": True, "chain": [{"category": "watching", "text": CASES["missing"][1]}]}
            return {"ok": True, "applied": True, "changes": []} if op == "playbook_edit" else {"ok": True}
    config = Config(home=Path(tempfile.mkdtemp()))
    config.ensure()
    config.model, config.effort, config.mode = model, "low", "auto"
    memory = Memory(config)
    agent = Agent(config, memory, Toolbox(config, memory, core=Core(), mind=True))
    ok = agent.turn(note("missing"))
    u = agent.usage
    print(f"whole agent: ok={ok} declined={agent.declined} error={agent.last_error}")
    print("   edits:", json.dumps([kw for op, kw in calls if op == "playbook_edit"], default=str)[:1500])
    print(f"   tokens: {u}; about ${((u['input'] - u['cache_write'] - u['cache_read']) * 4 + u['cache_write'] * 8 + u['cache_read'] * 0.4 + u['output'] * 20) / 1e6:.3f} at most")


def small(by: str, use: Path | None) -> None:
    done = json.loads(use.read_text()) if use else EDITS
    for name, (folder, text, ask, cases, _) in CASES.items():
        after = apply(text, done.get(name, {}).get("edits", []))
        q = decide.Question("fits", ask)
        said = {}
        for label, given in (("no folder", {}), ("before", {folder: folders.clean(text)}), ("after", {folder: folders.clean(after)})):
            said[label] = [decide.decide(by, *folders.together(facts, [q], given, decide.is_local(by))).answers["fits"]["choice"] for facts, _ in cases]
        print(f"{name} ({folder}): " + ", ".join(f"{k} {sum(a == c[1] for a, c in zip(v, cases, strict=True))}/{len(cases)}" for k, v in said.items()))
        for (facts, right), was, now in zip(cases, said["before"], said["after"], strict=True):
            print(f"   {'ok   ' if now == right else 'WRONG'} {was} -> {now}   {facts}")


def rules(by: str) -> None:
    import hint_sim
    for label, cases in (("20 scenarios", hint_sim.SEEN), ("20 kept aside", hint_sim.LAST)):
        out = []
        for given in ({}, {"rules": hint_sim.RULES}):
            got = [decide.decide(by, *folders.together(text, [hint_sim.question(kind)], given, decide.is_local(by))).answers[kind] for kind, text, _, _ in cases]
            out.append([(a["choice"] == c[2], a["p"]) for a, c in zip(got, cases, strict=True)])
        print(f"{label}: no folder {sum(ok for ok, _ in out[0])}/20, with the rules folder {sum(ok for ok, _ in out[1])}/20"
              f"   (wrong while 90% sure: {sum(not ok and p >= 0.9 for ok, p in out[1])})", flush=True)
        for (ok, p), c in zip(out[1], cases, strict=True):
            if not ok:
                print(f"   still wrong ({p:.0%}): {hint_sim.ASK[c[0]]} {c[1]}")


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--keep", type=Path)
    p.add_argument("--full", action="store_true")
    p.add_argument("--by")
    p.add_argument("--use", type=Path)
    p.add_argument("--model", default="claude-opus-5-5")
    a = p.parse_args()
    if a.by:
        small(a.by, a.use)
        rules(a.by)
    elif a.full:
        full(a.model)
    elif a.keep:
        real(a.model, a.keep)
    else:
        p.error("--keep FILE, --full, or --by WHO")


if __name__ == "__main__":
    main()
