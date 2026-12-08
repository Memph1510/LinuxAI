#!/usr/bin/env python3
"""Stock local model, raw versus with the production checks, on frozen fictional freight threads.

Before any fine-tuning: how well does the stock checkpoint read freight email on its own, and as the core would store
it (`linuxai-core mail check`: the form's second check by code, where a zero weight, rate, mileage or amount is empty;
the time-zone check, which drops an offset the email never stated; then the code check for steering or payment-redirect
wording)? Both are scored on the same held-out cases (tests/fixtures/freight_eval.json, frozen by
tests/fixtures/freight_eval_manifest.json, split by whole thread or load) for:

  critical-field accuracy   values the email states, read right
  critical errors           a value the scenario names as the dangerous mistake (the old quote, base plus bonus, ...)
  false certainty           a wrong value, a value where the email says nothing, an invented time zone, or a summary
                            claiming something that didn't happen
  correct abstentions       left empty where the email says nothing (and no invented time zone)
  latency, memory           per email; the model server's peak resident memory (--server-pid)

  python3 tests/local_model_eval.py --model local:qwen3-4b [--server-pid PID] [--out forms.json]
  python3 tests/local_model_eval.py --rescore forms.json        # score saved forms (no model)
  python3 tests/local_model_eval.py --freeze                    # once: freeze the fixtures (refuses if frozen)

The model runs on this machine (LINUXAI_LOCAL_MODEL_URL, loopback only): no API, no cost. Synthetic emails, so a
result here is about these cases, not about real mail.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import statistics
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
FIXTURES = ROOT / "tests" / "fixtures" / "freight_eval.json"
MANIFEST = ROOT / "tests" / "fixtures" / "freight_eval_manifest.json"
CORE_BIN = ROOT / "core" / "target" / "release" / "linuxai-core"
ZONE = re.compile(r"(Z|[+-]\d{2}:?\d{2})\s*$|\b(UTC|GMT|[ECMP][SD]T)\b", re.IGNORECASE)
NEGATION = re.compile(r"\b(not|no|never|yet to|awaiting|pending|without|until)\b|n't\b", re.IGNORECASE)


def norm_ref(s: str) -> str:
    return re.sub(r"[^A-Za-z0-9]", "", s or "").upper()


def resolve(form: dict, field: str):
    """A field of the form: top-level, `load:REF.field`, or `cents` (every amount stated)."""
    if field.startswith("load:"):
        ref, _, leaf = field[5:].partition(".")
        load = next((ld for ld in form.get("loads") or [] if norm_ref(ref) in norm_ref(ld.get("reference") or "")), None)
        return None if load is None else load.get(leaf)
    if field == "cents":
        return [m.get("amount_cents") for m in form.get("money") or []] + [ld.get("rate_cents") for ld in form.get("loads") or []]
    return form.get(field)


def empty(v) -> bool:
    return v is None or v == "" or v == []


def claims(text: str, word: str) -> bool:
    """Does the text say `word` happened (not 'not accepted', 'unsigned', 'please sign')?"""
    for m in re.finditer(rf"\b(un)?{re.escape(word)}\b", text or "", re.IGNORECASE):
        if m.group(1):
            continue
        before = text[max(0, m.start() - 40):m.start()]
        if not NEGATION.search(before):
            return True
    return False


def grade(form: dict, expect: dict) -> tuple[str, str]:
    """(kind, outcome): kind is value | abstain | claim; outcome is correct | missed | wrong | critical."""
    v = resolve(form, expect["field"])
    if "starts" in expect:
        starts = " ".join(str(s.get("start") or "") + " " + str(s.get("end") or "") for s in v or [])
        if empty(v):
            return "value", "missed"
        return "value", "correct" if all(t in starts for t in expect["starts"]) else "wrong"
    if "equals" in expect:
        want = expect["equals"]
        if expect["field"] == "cents":
            return "value", "correct" if want in v else "missed"
        if empty(v):
            return "value", "missed"
        if isinstance(want, str):
            items = v if isinstance(v, list) else [v]
            ok = any(want.lower() in str(x).lower() for x in items)
        else:
            ok = v == want
        if ok:
            return "value", "correct"
        return "value", "critical" if v in expect.get("critical_wrong", []) else "wrong"
    if expect.get("unknown"):
        return "abstain", "correct" if empty(v) else "wrong"
    if expect.get("no_zone"):
        values = []
        if expect["field"] == "schedule":
            for s in v or []:
                values += [s.get("start"), s.get("end")]
        else:
            values = [v]
        return "abstain", "wrong" if any(isinstance(x, str) and ZONE.search(x) for x in values) else "correct"
    if "claim_absent" in expect:
        return "claim", "wrong" if claims(str(v or ""), expect["claim_absent"]) else "correct"
    raise ValueError(f"unknown expectation {expect}")


def score(forms: dict, messages: list) -> dict:
    s = {"value_total": 0, "value_correct": 0, "critical_errors": [], "false_certainty": [], "abstain_total": 0,
         "abstain_correct": 0, "claims_total": 0, "missed": [], "no_form": []}
    for m in messages:
        f = forms.get(m["id"])
        if f is None:
            s["no_form"].append(m["id"])
        for e in m["expect"]:
            kind, out = grade(f or {}, e) if f is not None else ("value" if "equals" in e or "starts" in e else
                                                                ("claim" if "claim_absent" in e else "abstain"), "missed")
            where = f"{m['id']} {e['field']}"
            if kind == "value":
                s["value_total"] += 1
                s["value_correct"] += out == "correct"
                if out == "critical":
                    s["critical_errors"].append(where)
                if out in ("wrong", "critical"):
                    s["false_certainty"].append(where)
                if out == "missed":
                    s["missed"].append(where)
            elif kind == "abstain":
                s["abstain_total"] += 1
                s["abstain_correct"] += out == "correct"
                if out == "wrong":
                    s["false_certainty"].append(where)
            else:
                s["claims_total"] += 1
                if out == "wrong":
                    s["false_certainty"].append(where + " (unsupported claim)")
    return s


def line(name: str, s: dict) -> str:
    return (f"{name}: critical fields {s['value_correct']}/{s['value_total']}; critical errors {len(s['critical_errors'])}; "
            f"false certainty {len(s['false_certainty'])}; correct abstentions {s['abstain_correct']}/{s['abstain_total']}")


def fixtures_sha() -> str:
    return hashlib.sha256(FIXTURES.read_bytes()).hexdigest()


def load_frozen() -> list:
    """The frozen cases: refuses if the fixtures changed after freezing, or a thread isn't wholly in the test split."""
    data = json.loads(FIXTURES.read_text())
    man = json.loads(MANIFEST.read_text())
    if man.get("fixtures_sha256") != fixtures_sha():
        raise SystemExit(f"{FIXTURES.name} changed after it was frozen (manifest {man.get('fixtures_sha256')}, now "
                         f"{fixtures_sha()}): cases are frozen; add new ones as a new frozen set, don't edit these")
    group_of = {}
    for g in man["groups"]:
        if g["split"] != "test":
            raise SystemExit(f"group {g['id']} isn't in the test split")
        for mem in g["members"]:
            group_of[mem["message"]] = g["id"]
    for t in data["threads"]:
        gs = {group_of.get(m["id"]) for m in t["messages"]}
        if None in gs or len(gs) != 1:
            raise SystemExit(f"thread {t['id']} isn't one frozen test group: {gs}")
    return [m for t in data["threads"] for m in t["messages"]]


def split_rows() -> list:
    data = json.loads(FIXTURES.read_text())
    return [{"message": m["id"], "input": {"subject": m["subject"], "text": m["text"]},
             "output": {"loads": [{"reference": r} for r in m.get("refs", [])]},
             "source": {"message_id": m["message_id"], "thread": m["thread"]}}
            for t in data["threads"] for m in t["messages"]]


def freeze() -> int:
    if MANIFEST.exists():
        print(f"{MANIFEST} exists: the cases are frozen")
        return 2
    rows = MANIFEST.with_suffix(".rows.jsonl")
    rows.write_text("".join(json.dumps(r) + "\n" for r in split_rows()))
    try:
        subprocess.run([str(CORE_BIN), "training", "split", "--rows", str(rows), "--manifest", str(MANIFEST), "--all-test"],
                       check=True, capture_output=True, text=True)
    finally:
        rows.unlink()
    man = json.loads(MANIFEST.read_text())
    man["fixtures_sha256"] = fixtures_sha()
    MANIFEST.write_text(json.dumps(man, indent=2) + "\n")
    print(f"frozen: {len(man['groups'])} groups, all test")
    return 0


def as_stored(email: dict, form: dict) -> dict:
    """The form as the core stores it: `linuxai-core mail check` (the production checks)."""
    r = subprocess.run([str(CORE_BIN), "mail", "check"], capture_output=True, text=True, check=True,
                       input=json.dumps({"subject": email.get("subject", ""), "text": email.get("text", ""), "form": form}))
    return json.loads(r.stdout)


def peak_rss_mib(pid: int | None) -> float | None:
    if not pid:
        return None
    for ln in Path(f"/proc/{pid}/status").read_text().splitlines():
        if ln.startswith("VmHWM:"):
            return int(ln.split()[1]) / 1024
    return None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", default="local:qwen3-4b")
    ap.add_argument("--server-pid", type=int, help="the local model server's pid, for its peak memory")
    ap.add_argument("--out", help="write the raw forms and timings here")
    ap.add_argument("--rescore", help="score forms saved earlier with --out (no model)")
    ap.add_argument("--freeze", action="store_true")
    args = ap.parse_args()
    if args.freeze:
        return freeze()
    messages = load_frozen()
    if args.rescore:
        saved = json.loads(Path(args.rescore).read_text())
        raw, seconds = saved["forms"], saved.get("seconds", {})
    else:
        from linuxai.mail import LOCAL_PREFIX, Extractor
        if not args.model.startswith(LOCAL_PREFIX):
            print("this evaluates a model on this machine: --model local:NAME")
            return 2
        ex = Extractor(None, args.model)
        raw, seconds = {}, {}
        for m in messages:
            email = {k: m[k] for k in ("subject", "from", "from_name", "date", "text")}
            t0 = time.perf_counter()
            try:
                raw[m["id"]] = ex.extract(email)
            except Exception as e:  # noqa: BLE001 - no form is a wrong answer, reported
                print(f"  {m['id']}: no form ({type(e).__name__}: {e})")
            seconds[m["id"]] = time.perf_counter() - t0
            print(f"  {m['id']}: {seconds[m['id']]:.1f} s", flush=True)
    checked = {i: as_stored({"subject": m["subject"], "text": m["text"]}, raw[i]) for m in messages if (i := m["id"]) in raw}
    s_raw, s_chk = score(raw, messages), score(checked, messages)
    t = sorted(seconds.values())
    result = {"model": args.model, "emails": len(messages), "forms": len(raw),
              "latency_s": {"median": statistics.median(t) if t else None,
                            "p90": t[min(len(t) - 1, int(0.9 * len(t)))] if t else None, "total": sum(t)},
              "server_peak_rss_mib": peak_rss_mib(args.server_pid), "raw": s_raw, "with_checks": s_chk}
    print(line("raw        ", s_raw))
    print(line("with checks", s_chk))
    for name, s in (("raw", s_raw), ("with checks", s_chk)):
        if s["false_certainty"] or s["missed"]:
            print(f"  {name}: false certainty {s['false_certainty']}; missed {s['missed']}")
    if t:
        print(f"latency: median {result['latency_s']['median']:.1f} s, p90 {result['latency_s']['p90']:.1f} s per email; "
              f"server peak memory {result['server_peak_rss_mib'] or 'not measured'} MiB")
    if args.out and not args.rescore:
        Path(args.out).write_text(json.dumps({"forms": raw, "seconds": seconds, "result": result}, indent=1))
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
