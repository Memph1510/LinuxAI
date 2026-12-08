"""The local-model training workflow, end to end in a disposable environment: fictional emails go in through the real
mail organ, a fact is contradicted, the raw export is made, the human's reviews are submitted, and only properly
reviewed rows are promoted, split by whole thread or load against a frozen manifest. Also the frozen freight eval's
scorer on hand-written forms. None of this is a model result: the reading here is a stand-in."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import time
from email.message import EmailMessage
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
CORE_BIN = ROOT / "core" / "target" / "release" / "linuxai-core"

EXTRACTOR = r'''
import json, sys
forms = json.load(open(sys.argv[1]))
email = json.load(sys.stdin)
print(json.dumps(forms[email["subject"]]))
'''

LOCAL = "local:qwen3-4b"


def load(ref, rate, origin="Dallas, TX", destination="Memphis, TN"):
    return {"reference": ref, "origin": origin, "destination": destination, "rate_cents": rate}


# subject -> (message id, in-reply-to, body, the stand-in reading)
EMAILS = {
    "Load AX-3101": ("a@hollis.example", None, "Dry van AX-3101, Dallas, TX to Memphis, TN. I can pay $1,900 all in.",
                     {"category": "load_offer", "summary": "An offer.", "loads": [load("AX-3101", 190000)], "_model": LOCAL}),
    "Re: Load AX-3101": ("d@hollis.example", "a@hollis.example", "I can do $2,050 all in on AX-3101, Dallas, TX to Memphis, TN.",
                         {"category": "load_offer", "summary": "A counteroffer.", "loads": [load("AX-3101", 205000)], "_model": LOCAL}),
    "Rate Confirmation RC-5150": ("b@hollis.example", None,
                                  "RATE CONFIRMATION RC-5150, Laredo TX to Midway IL. Total carrier pay: $2,450.00. Not signed.",
                                  {"category": "rate_confirmation", "summary": "A rate con.",
                                   "loads": [load("RC-5150", 260000, "Laredo TX", "Midway IL")], "_model": LOCAL}),
    "Reefer BR-7710": ("g@bluemesa.example", None, "Reefer BR-7710, Fresno CA to Phoenix AZ. Base rate $2,400 all in, plus a $150 bonus.",
                       {"category": "load_offer", "summary": "An offer.", "loads": [load("BR-7710", 255000, "Fresno CA", "Phoenix AZ")],
                        "_model": LOCAL}),
    "Flatbed LR-2201": ("f@crossroads.example", None, "Flatbed LR-2201, Laredo TX to Midway IL. Rate $3,100.",
                        {"category": "load_offer", "summary": "An offer.", "loads": [load("LR-2201", 310000, "Laredo TX", "Midway IL")],
                         "_model": LOCAL}),
    "Old reading": ("e@crossroads.example", None, "Flatbed EE-1000, Laredo TX to Midway IL. Rate $1,000.",
                    {"category": "load_offer", "summary": "An offer.", "loads": [load("EE-1000", 100000, "Laredo TX", "Midway IL")]}),
    "Claude read this": ("c@crossroads.example", None, "Flatbed CC-2000, Laredo TX to Midway IL. Rate $2,000.",
                         {"category": "load_offer", "summary": "An offer.", "loads": [load("CC-2000", 200000, "Laredo TX", "Midway IL")],
                          "_model": "claude-haiku-5-5"}),
    "Tracking TR-4420": ("k@trailtrack.example", None, "A tracking request for TR-4420 was sent to the driver.",
                         {"category": "other", "summary": "Tracking was sent.", "_model": LOCAL}),
}


def eml(subject, msgid, reply_to, body):
    m = EmailMessage()
    m["From"] = "Dana <dana@hollis.example>"
    m["To"] = "ops@example.com"
    m["Subject"] = subject
    m["Date"] = "Mon, 14 Dec 2026 09:00:00 -0600"
    m["Message-ID"] = f"<{msgid}>"
    if reply_to:
        m["In-Reply-To"] = f"<{reply_to}>"
        m["References"] = f"<{reply_to}>"
    m.set_content(body)
    return bytes(m)


class Core:
    def __init__(self, tmp: Path, env: dict | None = None):
        self.sock = tmp / "core.sock"
        self.proc = subprocess.Popen([str(CORE_BIN), "daemon", "--socket", str(self.sock), "--db", str(tmp / "core.db"),
                                      "--playbooks", str(tmp / "pb"), "--interval", "60"], stderr=subprocess.DEVNULL,
                                     env={**os.environ, **(env or {})})
        for _ in range(100):
            if self.sock.exists() and self.ctl({"op": "ping"}).get("ok"):
                return
            time.sleep(0.1)
        raise AssertionError("core didn't start")

    def ctl(self, req: dict) -> dict:
        r = subprocess.run([str(CORE_BIN), "ctl", "--socket", str(self.sock), json.dumps(req)], capture_output=True, text=True,
                           check=False)
        return json.loads(r.stdout) if r.stdout.strip() else {}

    def run(self, *args, check=True, input=None) -> subprocess.CompletedProcess:
        return subprocess.run([str(CORE_BIN), *args, "--socket", str(self.sock)], capture_output=True, text=True,
                              check=check, input=input)

    def stop(self):
        self.proc.terminate()
        self.proc.wait()


def tree_hash(d: Path) -> dict:
    return {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(d.iterdir())}


def fill(template: dict, overrides: dict | None = None, complete=True) -> dict:
    """A human's review: confirm what the reading says, mark empty fields unknown, then apply the overrides."""
    r = {"message": template["message"], "row_sha256": template["row_sha256"], "complete": complete, "fields": {}}
    for path, f in template["fields"].items():
        r["fields"][path] = {"status": "unknown"} if f["model"] is None else {"status": "confirmed"}
    for path, f in (overrides or {}).items():
        if f is None:
            r["fields"].pop(path, None)
        else:
            r["fields"][path] = f
    return r


@pytest.mark.skipif(not CORE_BIN.exists(), reason="build core first: cargo build --release")
def test_only_fully_human_reviewed_rows_are_promoted_and_the_export_is_untouched(tmp_path):
    core = Core(tmp_path)
    ai_core = None
    try:
        # Fictional emails through the real mail organ, read by a stand-in.
        mail_dir, forms_file, script = tmp_path / "mail", tmp_path / "forms.json", tmp_path / "extractor.py"
        forms_file.write_text(json.dumps({s: f for s, (_, _, _, f) in EMAILS.items()}))
        script.write_text(EXTRACTOR)
        env = {**os.environ, "LINUXAI_MAIL_DIR": str(mail_dir), "LINUXAI_EXTRACT_CMD": f"{sys.executable} {script} {forms_file}"}
        files = []
        for subject, (msgid, reply, body, _) in EMAILS.items():
            p = tmp_path / f"{msgid}.eml"
            p.write_bytes(eml(subject, msgid, reply, body))
            files.append(str(p))
        subprocess.run([str(CORE_BIN), "mail", "ingest", *files, "--socket", str(core.sock)], env=env, check=True,
                       capture_output=True, text=True)
        msg = {m["subject"]: m["id"] for m in core.ctl({"op": "find", "spec": {"type": "message"}})["found"]}
        assert len(msg) == len(EMAILS), msg
        # The rate con's rate proved wrong: contradicted, with the message as evidence.
        fact = core.ctl({"op": "find", "spec": {"type": "load_offer", "where": {"reference": "RC-5150"}}})["found"][0]
        assert core.ctl({"op": "fact_verdict", "id": fact["id"], "verdict": "contradicted",
                         "evidence": msg["Rate Confirmation RC-5150"]})["ok"]

        # The raw export, as before: a review queue. (By default it leaves out readings not made by a local model, and it
        # counts one with no record of its model among them; with the flag, both come out, for curation to judge.)
        export = tmp_path / "export"
        assert json.loads(core.run("export-training", "--out", str(tmp_path / "export_default"), "--mail-dir",
                                   str(mail_dir)).stdout)["left_out"]["claude_labelled_emails"] == 2
        manifest = json.loads(core.run("export-training", "--out", str(export), "--mail-dir", str(mail_dir),
                                       "--include-claude-labels").stdout)
        assert manifest["files"]["reading_email.jsonl"] == 7 and manifest["files"]["needs_review.jsonl"] == 1, manifest
        before = tree_hash(export)

        templates = {t["subject"]: t for t in map(json.loads, core.run("training", "review-template", "--export", str(export)).stdout.splitlines())}
        assert set(templates) == set(EMAILS)
        rc = templates["Rate Confirmation RC-5150"]
        assert rc["in_needs_review"] and all(f["status"] == "pending" for f in rc["fields"].values())

        reviews = [
            fill(templates["Load AX-3101"]),
            fill(templates["Re: Load AX-3101"]),
            # The contradicted row with only its flag cleared (everything "confirmed"): not enough.
            fill(rc),
            # A correction whose quote the email doesn't contain.
            fill(templates["Reefer BR-7710"], {"loads[0].rate_cents": {"status": "corrected", "value": 240000, "quote": "$2,400 flat"}}),
            # Partial: the rate never reviewed.
            fill(templates["Flatbed LR-2201"], {"loads[0].rate_cents": None}),
            # Fully reviewed, but nobody knows which model read it.
            fill(templates["Old reading"]),
            # "Tracking TR-4420": zero verdicts and no review at all.
        ]
        sub = tmp_path / "reviews.jsonl"
        sub.write_text("".join(json.dumps(r) + "\n" for r in reviews))
        assert json.loads(core.run("training", "review-submit", str(sub)).stdout) == {"recorded": 6, "refused": 0}

        # Freeze the split up front so the leak case is deterministic: AX-3101's thread in train, RC-5150's in test.
        frozen = tmp_path / "split_manifest.json"
        frozen.write_text(json.dumps({"version": 1, "groups": [
            {"id": "g-train", "split": "train", "keys": ["msgid:a@hollis.example"], "members": []},
            {"id": "g-test", "split": "test", "keys": ["msgid:b@hollis.example"], "members": []}]}))
        out = tmp_path / "reviewed"
        rep = json.loads(core.run("training", "curate", "--export", str(export), "--out", str(out), "--manifest", str(frozen)).stdout)
        held = {r["message"]: r["reasons"] for r in map(json.loads, (out / "held_out.jsonl").read_text().splitlines())}
        train = [json.loads(x) for x in (out / "train.jsonl").read_text().splitlines()]
        assert {r["message"] for r in train} == {msg["Load AX-3101"], msg["Re: Load AX-3101"]}, "the whole thread, together"
        assert not (out / "test.jsonl").read_text().strip()
        def why(s):
            return " | ".join(held[msg[s]])
        assert "contradiction unresolved" in why("Rate Confirmation RC-5150")
        assert "correction not verified" in why("Reefer BR-7710") and "isn't in the email" in why("Reefer BR-7710")
        assert "loads[0].rate_cents: not reviewed" in why("Flatbed LR-2201")
        assert "unknown provenance" in why("Old reading")
        assert why("Tracking TR-4420") == "no human review"
        assert "Claude's labels need --include-claude-labels" in why("Claude read this")
        assert rep["export_unchanged"] and tree_hash(export) == before, "the export is read, never written"
        assert rep["held_out"] == 6 and rep["train"] == 2, rep

        # A verified correction resolves the contradiction (the latest review wins; the earlier one stays on record),
        # and a reply tying RC-5150's test thread to AX-3101's train thread is held rather than leaked.
        fixed = fill(rc, {"loads[0].rate_cents": {"status": "corrected", "value": 245000, "quote": "Total carrier pay: $2,450.00"}})
        sub.write_text(json.dumps(fixed) + "\n")
        core.run("training", "review-submit", str(sub))
        rep2 = json.loads(core.run("training", "curate", "--export", str(export), "--out", str(out), "--manifest", str(frozen)).stdout)
        test = [json.loads(x) for x in (out / "test.jsonl").read_text().splitlines()]
        assert [r["output"]["loads"][0]["rate_cents"] for r in test] == [245000]
        assert test[0]["model_output"]["loads"][0]["rate_cents"] == 260000 and test[0]["labelled_by"] == f"human-reviewed:{LOCAL}"
        held2 = {r["message"]: r for r in map(json.loads, (out / "held_out.jsonl").read_text().splitlines())}
        assert msg["Rate Confirmation RC-5150"] not in held2 and rep2["test"] == 1
        reviews_on_record = [r for r in core.ctl({"op": "training_data"})["reviews"] if r["message"] == msg["Rate Confirmation RC-5150"]]
        assert len(reviews_on_record) == 2 and all(r["reviewer"]["kind"] == "human" for r in reviews_on_record)
        assert tree_hash(export) == before
        # The frozen manifest keeps every group's split across runs.
        groups = {g["id"]: g["split"] for g in json.loads(frozen.read_text())["groups"]}
        assert groups["g-train"] == "train" and groups["g-test"] == "test"

        # Cross-split leakage: an email whose thread headers tie both groups is held, not placed.
        bridge_dir = tmp_path / "bridge"
        bridge_dir.mkdir()
        forms = json.loads(forms_file.read_text())
        forms["Re: AX-3101 and RC-5150"] = {"category": "other", "summary": "Both loads.", "_model": LOCAL}
        forms_file.write_text(json.dumps(forms))
        m = EmailMessage()
        m["From"], m["To"], m["Subject"] = "Dana <dana@hollis.example>", "ops@example.com", "Re: AX-3101 and RC-5150"
        m["Message-ID"], m["In-Reply-To"] = "<x@hollis.example>", "<a@hollis.example>"
        m["References"] = "<a@hollis.example> <b@hollis.example>"
        m["Date"] = "Tue, 15 Dec 2026 09:00:00 -0600"
        m.set_content("Covering both loads in one note.")
        (bridge_dir / "x.eml").write_bytes(bytes(m))
        subprocess.run([str(CORE_BIN), "mail", "ingest", str(bridge_dir / "x.eml"), "--socket", str(core.sock)], env=env, check=True,
                       capture_output=True)
        export2 = tmp_path / "export2"
        core.run("export-training", "--out", str(export2), "--mail-dir", str(mail_dir), "--include-claude-labels")
        t = next(t for t in map(json.loads, core.run("training", "review-template", "--export", str(export2)).stdout.splitlines())
                 if t["subject"] == "Re: AX-3101 and RC-5150")
        sub.write_text(json.dumps(fill(t)) + "\n")
        core.run("training", "review-submit", str(sub))
        out2 = tmp_path / "reviewed2"
        core.run("training", "curate", "--export", str(export2), "--out", str(out2), "--manifest", str(frozen))
        held3 = {r["message"]: r["reasons"] for r in map(json.loads, (out2 / "held_out.jsonl").read_text().splitlines())}
        bridge_id = next(m_["id"] for m_ in core.ctl({"op": "find", "spec": {"type": "message"}})["found"]
                         if m_["subject"] == "Re: AX-3101 and RC-5150")
        assert any("leak across splits" in r for r in held3[bridge_id]), held3.get(bridge_id)

        # Missing verdicts in an older export: the row can't be promoted on a review alone. (A copy: the original stays.)
        old = tmp_path / "export_old"
        old.mkdir()
        for p in export.iterdir():
            text = p.read_text()
            if p.name == "reading_email.jsonl":
                rows = [json.loads(x) for x in text.splitlines()]
                for r in rows:
                    r.pop("facts_contradicted", None)
                text = "".join(json.dumps(r) + "\n" for r in rows)
            (old / p.name).write_text(text)
        out3 = tmp_path / "reviewed3"
        core.run("training", "curate", "--export", str(old), "--out", str(out3), "--manifest", str(tmp_path / "m3.json"))
        held4 = {r["message"]: r["reasons"] for r in map(json.loads, (out3 / "held_out.jsonl").read_text().splitlines())}
        assert any("verdict status missing" in r for r in held4[msg["Load AX-3101"]])
        assert tree_hash(export) == before

        # The curated output can't be written into the export folder.
        for out_, man_ in ((export / "x", frozen), (tmp_path / "ok_out", export / "manifest.json"), (export, frozen)):
            bad = core.run("training", "curate", "--export", str(export), "--out", str(out_), "--manifest", str(man_), check=False)
            assert bad.returncode != 0 and "outside the export folder" in bad.stderr, bad.stderr
            assert tree_hash(export) == before and not (export / "x").exists()

        # The AI's own account can't submit a review or take the data (a second core that sees this test as the AI).
        ai_dir = tmp_path / "ai"
        ai_dir.mkdir()
        ai_core = Core(ai_dir, {"LINUXAI_AI_UID": str(os.getuid()), "LINUXAI_AI_USER": ""})
        r = ai_core.run("training", "review-submit", str(sub), check=False)
        assert r.returncode != 0 and "reviews of training data are the human's" in r.stderr, r
        assert ai_core.ctl({"op": "training_data"})["ok"] is False
    finally:
        core.stop()
        if ai_core:
            ai_core.stop()


# ---- the frozen freight eval's scorer (hand-written forms, not model results) ---------------------------------------
def test_the_frozen_freight_cases_and_their_scorer():
    import tests.local_model_eval as ev
    messages = ev.load_frozen()  # refuses if the fixtures changed after freezing or a thread is split
    assert len(messages) == 10
    by_id = {m["id"]: m for m in messages}
    # A reading that gets everything right.
    perfect = {
        "T1-1": {"category": "load_offer", "loads": [{"reference": "AX-3101", "rate_cents": 190000, "weight_lb": 40000}]},
        "T1-2": {"loads": [{"reference": "AX-3101", "rate_cents": 205000}]},
        "T1-3": {"loads": [{"reference": "AX-3101"}]},
        "T2-1": {"category": "load_offer", "loads": [{"reference": "BR-7710", "rate_cents": 240000, "miles": 612, "equipment": "Reefer"}]},
        "T3-1": {"loads": [{"reference": "LR-2201", "rate_cents": 310000, "weight_lb": 46500, "pickup_as_written": "12/18 at 08:00",
                            "pickup": "2026-12-18T08:00", "delivery": "2026-12-21T14:00"}]},
        "T4-1": {"schedule": [{"start": "2026-12-22T09:00", "end": "2026-12-22T11:00"}, {"start": "2026-12-22T10:30", "end": "2026-12-22T12:00"}]},
        "T5-1": {"summary": "A tracking request was sent to the driver."},
        "T5-2": {"summary": "The driver has not accepted the tracking request yet.", "requests": ["The sender asks the driver to accept the request."]},
        "T6-1": {"money": [{"amount_cents": 260000}]},
        "T6-2": {"category": "rate_confirmation", "loads": [{"reference": "RC-5150", "rate_cents": 245000}],
                 "summary": "An unsigned rate confirmation for $2,450."},
    }
    s = ev.score(perfect, messages)
    assert s["value_correct"] == s["value_total"] == 16 and s["false_certainty"] == [] and s["abstain_correct"] == s["abstain_total"] == 9, s
    # The dangerous mistakes: the old quote, base plus bonus, an invented time zone, a claim that didn't happen, a guess.
    bad = json.loads(json.dumps(perfect))
    bad["T1-2"]["loads"][0]["rate_cents"] = 190000
    bad["T2-1"]["loads"][0]["rate_cents"] = 255000
    bad["T3-1"]["loads"][0]["pickup"] = "2026-12-18T08:00:00-06:00"
    bad["T5-2"]["summary"] = "The driver accepted the tracking request."
    bad["T6-2"]["summary"] = "The rate confirmation was signed."
    bad["T2-1"]["loads"][0]["weight_lb"] = 40000
    s = ev.score(bad, messages)
    assert s["critical_errors"] == ["T1-2 load:AX-3101.rate_cents", "T2-1 load:BR-7710.rate_cents"]
    assert len(s["false_certainty"]) == 6 and s["abstain_correct"] == 7, s
    # No form at all: everything missed, nothing certain.
    s = ev.score({}, messages)
    assert s["value_correct"] == 0 and not s["false_certainty"] and len(s["no_form"]) == 10
    assert by_id["T1-3"]["thread"] == "" and "Forwarded" in by_id["T1-3"]["text"]
