#!/usr/bin/env python3
"""Can the small model answer about a screen (linuxai/seen.py) from its words, its picture, or both? Made-up screens in
tests/screens, with the words Tesseract read from them (words.json).

  python3 tests/seen_sim.py --by local:qwen3-4b     # words only
  python3 tests/seen_sim.py --by jev                # words, picture and both (sends the made-up screens to TypeSafe)
"""

import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from linuxai import decide

# (question, right answer, whether the words alone can tell)
ASK = {
    "email": [("Does Dana want an answer today?", "yes", True), ("Is Dana's offer over $1,200?", "no", True),
              ("Has the message from Westline Insurance been opened already?", "no", False),
              ("Has the message from Harbor Logistics been opened already?", "yes", False), ("Is the tire invoice still owed?", "no", True)],
    "sheet": [("Does the trip from Boise to Reno pay more than $1,000?", "yes", True), ("Has Memphis to Atlanta been paid?", "no", False),
              ("Has Dallas to Tulsa been paid?", "yes", False), ("Are the total miles over 1,500?", "no", True),
              ("Is every trip on the sheet paid?", "no", False)],
    "board": [("Is the Dallas to Memphis load still open?", "yes", False), ("Is the Tulsa to Denver load still open?", "no", False),
              ("Is the El Paso to Phoenix load for a dry van?", "no", True), ("Is the Dallas to Memphis load over 400 miles?", "yes", True),
              ("Can the button for Tulsa to Denver be clicked?", "no", False)],
    "settings": [("Is the nightly backup turned on?", "yes", False), ("Will an email be sent when a backup fails?", "no", False),
                 ("Did the last backup skip any files?", "yes", True), ("Is there more than 100 GB free?", "no", True),
                 ("Is 'Keep old versions' turned on?", "yes", False)],
}


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("--by", required=True)
    by = p.parse_args().by
    words = json.loads((HERE / "screens/words.json").read_text())
    ways = ["words"] if decide.is_local(by) else ["words", "picture", "both"]
    for way in ways:
        right, sure, wrong, secs = {True: 0, False: 0}, 0, [], 0.0
        for screen, asked in ASK.items():
            text = "What was on screen: " + (f"\n\n{words[screen]}" if way != "picture" else "(see the picture)")
            pic = b"" if way == "words" else (HERE / f"screens/{screen}.jpg").read_bytes()
            d = decide.decide(by, text, [decide.Question(f"q{n}", q) for n, (q, _, _) in enumerate(asked)], picture=pic)
            secs += d.seconds
            for n, (q, want, told) in enumerate(asked):
                a = d.answers[f"q{n}"]
                if a["choice"] == want:
                    right[told] += 1
                else:
                    wrong.append(f"   wrong ({a['p']:.0%}): {screen}: {q}")
                    sure += a["p"] >= 0.9
        of = [sum(t is told for qs in ASK.values() for _, _, t in qs) for told in (True, False)]
        print(f"{way}: {right[True]}/{of[0]} where the words tell, {right[False]}/{of[1]} where only the look does; "
              f"{sure} wrong while 90% sure; {secs / len(ASK):.1f} s a screen", *wrong, sep="\n", flush=True)


if __name__ == "__main__":
    main()
