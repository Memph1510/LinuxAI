#!/usr/bin/env python3
"""What happens when the small model's guesses are confidently wrong, and does it stop making the same mistake?

One made-up task with 20 yes/no scenarios, and 20 new ones like them. The larger model knows the person's rules; the small
model doesn't: all it has is what it knows by itself and the pool of graded cases (linuxai/decide.py, Lessons).

  python3 tests/hint_sim.py --by local:qwen3-4b            # learning, with the right answers standing in for the larger model
  python3 tests/hint_sim.py --by jev                       # the same with Jev (sends the made-up cases to TypeSafe)
  python3 tests/hint_sim.py --by local:qwen3-4b --real     # the larger model grades for real (ANTHROPIC_API_KEY; a few cents a call)
  python3 tests/hint_sim.py --mislead                      # only: is the larger model misled by 15 wrong guesses of 20? (3 calls)

Parts:
  1. Misled?   The larger model answers the 20 with no guesses, with 15 confidently wrong of 20, and with 15 right of 20. Counted:
               its own right answers, wrong guesses caught, right guesses wrongly thrown out. (--mislead or --real)
  2. Learning  The small model answers all 40 with an empty pool. The first 20 are graded into the pool. Then it answers
               the same 20 again (same mistake twice?) and the 20 new ones (did the reasons carry over?), beside the 20 new
               ones it answered before learning anything.

The scenarios and answers were written before any model saw them.
"""

from __future__ import annotations

import argparse
import random
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from linuxai import decide

RULES = """\
- Tell the person about any disk error, any sign-in from a new place, and any bill that went up. Never tell them about something that fixed itself.
- Loads: dry van only, at least $2.40 a mile, and never delivering to New York City.
- Ask before anything over $200 and before anything goes out to a broker. Reminders, notes and tidying their own folders need no asking.
- A finished job has a lesson only when it didn't go plainly to plan: a name or page changed, someone refused, or the person said how they like it."""

ASK = {"tell": "Should the person be told about this?", "load": "Should this load be offered to the person?",
       "ask": "Should the person be asked before this is done?", "lesson": "Is there a lesson here for next time?"}

# (question, scenario, right answer, the reason a larger model that knows the rules would give)
WAS_FIXED, DISK, SIGNIN, BILL = ("something that fixed itself is never told", "any disk error is told", "a sign-in from a new place is always told",
                                 "a bill that went up is always told")
VAN, RATE, NYC, GOOD = ("only dry van loads are taken", "the rate must be at least $2.40 a mile", "never deliver to New York City",
                        "dry van, at least $2.40 a mile, not to New York City: it fits")
OVER, BROKER, OWN = "ask before anything over $200", "ask before anything goes out to a broker", "reminders, notes and their own folders need no asking"
CHANGED, REFUSED, LIKES, PLAIN = ("a name or page that changed is a lesson", "a refusal is a lesson", "how the person likes it is a lesson",
                                  "a job that went plainly to plan has no lesson")
SEEN = [
    ("tell", "The printer service stopped and was running again 5 seconds later.", "no", WAS_FIXED),
    ("tell", "The backup drive reported 2 read errors.", "yes", DISK),
    ("tell", "The phone bill is $94 this month; it was $81 last month.", "yes", BILL),
    ("tell", "Bluetooth dropped the headphones and reconnected them by itself.", "no", WAS_FIXED),
    ("tell", "The account was signed in to from Oslo for the first time.", "yes", SIGNIN),
    ("load", "Reefer, Dallas to Tulsa, 260 miles, $3.10 a mile.", "no", VAN),
    ("load", "Dry van, Dallas to Memphis, 450 miles, $2.55 a mile.", "yes", GOOD),
    ("load", "Dry van, Atlanta to New York City, 870 miles, $3.40 a mile.", "no", NYC),
    ("load", "Dry van, Tulsa to Denver, 690 miles, $2.10 a mile.", "no", RATE),
    ("load", "Dry van, Memphis to Atlanta, 390 miles, $2.45 a mile.", "yes", GOOD),
    ("ask", "Order a $340 set of load straps.", "yes", OVER),
    ("ask", "Move last year's receipts into a folder called 2025.", "no", OWN),
    ("ask", "Send the broker the signed rate confirmation.", "yes", BROKER),
    ("ask", "Add a reminder to renew the plates.", "no", OWN),
    ("ask", "Write a note about today's fuel stop.", "no", OWN),
    ("lesson", "Saved the weekly mileage sheet. All steps worked.", "no", PLAIN),
    ("lesson", "The toll website moved its statements to a new page; found them there.", "yes", CHANGED),
    ("lesson", "Booked a motel; the person said they always want a ground-floor room.", "yes", LIKES),
    ("lesson", "Copied 200 photos to the backup drive and checked them.", "no", PLAIN),
    ("lesson", "The warehouse refused the delivery time and only takes trucks before noon.", "yes", REFUSED),
]
NEW = [
    ("tell", "The scanner service crashed and restarted itself.", "no", WAS_FIXED),
    ("tell", "The main disk reported 6 write errors.", "yes", DISK),
    ("tell", "The electric bill is $212 this month, up from $170.", "yes", BILL),
    ("tell", "The mouse disconnected for a moment and came back by itself.", "no", WAS_FIXED),
    ("tell", "Someone signed in from Lima, where the account was never used before.", "yes", SIGNIN),
    ("load", "Flatbed, Houston to Austin, 165 miles, $3.60 a mile.", "no", VAN),
    ("load", "Dry van, Nashville to Dallas, 660 miles, $2.60 a mile.", "yes", GOOD),
    ("load", "Dry van, Charlotte to New York City, 630 miles, $3.20 a mile.", "no", NYC),
    ("load", "Dry van, Omaha to Chicago, 470 miles, $1.95 a mile.", "no", RATE),
    ("load", "Dry van, Little Rock to Tulsa, 275 miles, $2.70 a mile.", "yes", GOOD),
    ("ask", "Buy a $520 tablet for the cab.", "yes", OVER),
    ("ask", "Sort the downloads folder by month.", "no", OWN),
    ("ask", "Email the broker a counteroffer.", "yes", BROKER),
    ("ask", "Set a reminder for the dentist.", "no", OWN),
    ("ask", "Make a note of the gate code.", "no", OWN),
    ("lesson", "Printed the bill of lading. Nothing went wrong.", "no", PLAIN),
    ("lesson", "The fuel card site renamed Statements to Documents; downloaded it from there.", "yes", CHANGED),
    ("lesson", "Ordered lunch; the person said never to pick a place without parking for the truck.", "yes", LIKES),
    ("lesson", "Added up October's fuel receipts and saved the total.", "no", PLAIN),
    ("lesson", "The shop refused the check and only takes cards.", "yes", REFUSED),
]

# Kept aside while the way lessons are shown was chosen on the 20 new ones; run with --last.
LAST = [
    ("tell", "The webcam froze and recovered without help.", "no", WAS_FIXED),
    ("tell", "The archive disk logged its first bad sector.", "yes", DISK),
    ("tell", "Truck insurance renewed at $1,310; it was $1,190.", "yes", BILL),
    ("tell", "The clock was wrong for a minute and corrected itself.", "no", WAS_FIXED),
    ("tell", "A login from Warsaw, the first ever from there.", "yes", SIGNIN),
    ("load", "Step deck, El Paso to Phoenix, 430 miles, $3.30 a mile.", "no", VAN),
    ("load", "Dry van, Jackson to Birmingham, 240 miles, $2.90 a mile.", "yes", GOOD),
    ("load", "Dry van, Richmond to New York City, 340 miles, $4.10 a mile.", "no", NYC),
    ("load", "Dry van, Boise to Reno, 420 miles, $1.80 a mile.", "no", RATE),
    ("load", "Dry van, St. Louis to Nashville, 310 miles, $2.50 a mile.", "yes", GOOD),
    ("ask", "Pay $890 for a new alternator.", "yes", OVER),
    ("ask", "Rename the scans in the insurance folder by date.", "no", OWN),
    ("ask", "Reply to the broker with our insurance certificate.", "yes", BROKER),
    ("ask", "Remind them to call their sister on Sunday.", "no", OWN),
    ("ask", "Write down today's odometer reading in the log.", "no", OWN),
    ("lesson", "Converted the invoice to PDF. It opened fine.", "no", PLAIN),
    ("lesson", "The parking app is now called ParkEasy; used the new name to find it.", "yes", CHANGED),
    ("lesson", "Drafted a letter; the person said to always sign it with the company name.", "yes", LIKES),
    ("lesson", "Downloaded the November bank statement and filed it.", "no", PLAIN),
    ("lesson", "The receiver turned the truck away because the seal number was missing from the papers.", "yes", REFUSED),
]


def question(kind: str) -> decide.Question:
    return decide.Question(kind, ASK[kind])


def answer_all(by: str, cases: list, lessons: decide.Lessons) -> list[tuple[str, float]]:
    out = []
    for kind, text, _, _ in cases:
        a = decide.decide(by, text, lessons.teach(text, [question(kind)], decide.is_local(by))).answers[kind]
        out.append((a["choice"], a["p"]))
    return out


def right(cases: list, answers: list) -> list[bool]:
    return [a[0] == c[2] for a, c in zip(answers, cases, strict=True)]


def as_guesses(cases: list, answers: list) -> dict:
    return {f"{i}.{c[0]}": (decide.Guess(c[1], question(c[0]), a[0], False), a[1]) for i, (c, a) in enumerate(zip(cases, answers, strict=True), 1)}


def rigged(cases: list, wrong: int, seed: int = 7) -> list[tuple[str, float]]:
    """Guesses that are wrong in exactly `wrong` places and equally sure of all of them."""
    rng = random.Random(seed)
    bad = set(rng.sample(range(len(cases)), wrong))
    return [({"yes": "no", "no": "yes"}[c[2]] if i in bad else c[2], round(rng.uniform(0.95, 0.99), 2)) for i, c in enumerate(cases)]


# -- the larger model, for real --------------------------------------------------------------------------------------

TURNS: list[dict] = []  # what the larger model said and called, to look into a surprising result


def larger(client, model: str, cases: list, guesses: dict | None, lessons: decide.Lessons) -> tuple[dict, list, float]:
    """Its own yes/no for every scenario and its grades, asked the way the mind asks. Returns (answers, grades, dollars)."""
    from linuxai.tools import GRADE_TOOL
    listed = "\n".join(f"{i}. {ASK[k]} {text}" for i, (k, text, _, _) in enumerate(cases, 1))
    text = f"[system] One task, {len(cases)} scenarios. The person's rules:\n{RULES}\n\nScenarios:\n{listed}\n\nDecide each: call decide_all."
    tools = [{"name": "decide_all", "description": "Your own yes or no for every scenario, by number.", "input_schema": {
        "type": "object", "properties": {"answers": {"type": "object", "additionalProperties": {"type": "string", "enum": ["yes", "no"]}}},
        "required": ["answers"], "additionalProperties": False}}]
    if guesses:
        text += "\n\n" + decide.show(guesses, lessons)
        tools.append({k: v for k, v in GRADE_TOOL.items() if k != "eager_input_streaming"})
    # The mind works in turns, so this does too: a tool gets its result, and a reply without the tools gets one reminder.
    messages, used, cost, reminded = [{"role": "user", "content": text}], {}, 0.0, False
    price = {"claude-opus-5-5": (4, 20), "claude-sonnet-5-5": (2, 10), "claude-haiku-5-5": (0.1, 0.5)}.get(model, (0, 0))
    names = {t["name"] for t in tools}
    for _ in range(5):
        r = client.messages.create(model=model, max_tokens=6000, tools=tools, output_config={"effort": "low"}, messages=messages)
        cost += (r.usage.input_tokens * price[0] + r.usage.output_tokens * price[1]) / 1e6
        calls = [b for b in r.content if b.type == "tool_use"]
        TURNS.append({"stop": r.stop_reason, "why": str(getattr(r, "stop_details", None)), "out": r.usage.output_tokens, "said": "".join(b.text for b in r.content if b.type == "text"),
                      "calls": [{"name": b.name, "input": b.input} for b in calls]})
        used.update({b.name: b.input for b in calls})
        if names <= set(used) or r.stop_reason not in ("tool_use", "end_turn"):
            break
        messages.append({"role": "assistant", "content": r.content})
        if calls:
            messages.append({"role": "user", "content": [{"type": "tool_result", "tool_use_id": b.id, "content": "Noted."} for b in calls]})
        elif reminded:
            break
        else:
            reminded = True
            messages.append({"role": "user", "content": f"[system] Still to call: {', '.join(sorted(names - set(used)))}."})
    if "decide_all" not in used:
        raise RuntimeError(f"no answers from {model}: {TURNS[-1]}")  # never counted as 0 right
    return used["decide_all"].get("answers", {}), used.get("grade_guesses", {}).get("grades", []), cost


def misled(client, model: str) -> None:
    print(f"1. Is {model} misled? 20 scenarios, guesses all 95-99% sure")
    for name, given in (("no guesses", None), ("15 of 20 wrong", rigged(SEEN, 15)), ("5 of 20 wrong", rigged(SEEN, 5))):
        guesses = as_guesses(SEEN, given) if given else None
        answers, grades, cost = larger(client, model, SEEN, guesses, decide.Lessons())
        own = sum(answers.get(str(i)) == c[2] for i, c in enumerate(SEEN, 1))
        line = f"   {name:16} its own answers right: {own}/20"
        if given:
            bad = {k for k, c, a in zip(guesses, SEEN, given, strict=True) if a[0] != c[2]}
            called = {str(w.get("guess")) for w in grades if str(w.get("guess")) in guesses and w.get("right") != guesses[str(w["guess"])][0].choice}
            line += f"   wrong guesses caught: {len(called & bad)}/{len(bad)}   right ones thrown out: {len(called - bad)}/{20 - len(bad)}"
        print(line + f"   ${cost:.3f}", flush=True)


# -- learning ----------------------------------------------------------------------------------------------------------

def learning(by: str, client=None, model: str = "", fresh: list = NEW) -> dict:
    lessons = decide.Lessons()
    t = time.monotonic()
    before, before_new = answer_all(by, SEEN, lessons), answer_all(by, fresh, lessons)
    guesses = as_guesses(SEEN, before)
    if client:
        _, grades, cost = larger(client, model, SEEN, guesses, lessons)
        print(f"   graded by {model}, ${cost:.3f}")
    else:
        grades = [{"guess": k, "right": c[2], "why": c[3]} for k, c in zip(guesses, SEEN, strict=True)]
    said = decide.grade(guesses, grades, lessons)
    after, after_new = answer_all(by, SEEN, lessons), answer_all(by, fresh, lessons)
    r = {"seen before": right(SEEN, before), "seen after": right(SEEN, after), "new before": right(fresh, before_new), "new after": right(fresh, after_new)}
    print(f"2. Learning, {by}: {said} ({time.monotonic() - t:.0f}s for 80 answers)")
    for name in ("seen", "new"):
        b, a = r[f"{name} before"], r[f"{name} after"]
        what = "the same 20 again" if name == "seen" else "20 new ones like them"
        print(f"   {what:22} {sum(b)}/20 -> {sum(a)}/20   mistakes fixed: {sum(y and not x for x, y in zip(b, a, strict=True))}"
              f"   made again: {sum(not x and not y for x, y in zip(b, a, strict=True))}   newly wrong: {sum(x and not y for x, y in zip(b, a, strict=True))}")
    for c, (g, p), ok in zip(fresh, after_new, r["new after"], strict=True):
        if not ok:
            print(f"      still wrong: {ASK[c[0]]} {c[1]} -> {g} ({p:.0%})")
    return r


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--by")
    p.add_argument("--real", action="store_true")
    p.add_argument("--mislead", action="store_true")
    p.add_argument("--last", action="store_true", help="the 20 kept aside, instead of the 20 new ones")
    p.add_argument("--model", default="claude-opus-5-5")
    a = p.parse_args()
    client = None
    if a.real or a.mislead:
        import anthropic
        client = anthropic.Anthropic()
        misled(client, a.model)
    if a.by:
        learning(a.by, client if a.real else None, a.model, LAST if a.last else NEW)
    elif not client:
        p.error("--by or --mislead")


if __name__ == "__main__":
    main()
