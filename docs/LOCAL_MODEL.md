# Teaching a local model (training data)

The owner asked (2026-12-01) whether LinuxAI should build its own local model. The answer: not from scratch (that
takes millions of dollars of compute, and the open models already on the image are better than anything trained
here), but **fine-tune a small open model (Qwen3 4B, which the image already serves; MAIL.md) on the owner's own
work**, once there is real work to learn from. This page covers the first step: collecting that data from now on.

## What is recorded

- **Each email's reading**: the message record keeps `reading`: what the reading model filled in (before the core's
  own code check, which the model didn't produce) and which model it was (`by`: `local:qwen3-4b`, or a Claude model).
- **The human's answers**: every answer to a question LinuxAI asked is an event, `plan.answered` (question, why, the
  AI's lean, options, whether it was an approval, the answer, and who gave it).
- **Cases**: situations, what was decided and how it turned out (`record_case`), as before.
- **Verdicts**: facts later confirmed or contradicted (`fact_verdict`), as before. An email whose facts proved wrong
  is kept out of training and listed for review.

## Exporting

```bash
sudo linuxai-core export-training --out ~/linuxai-training/2026-12-01
```

`sudo` because the raw mail belongs to the mail service; the files are handed to whoever ran it, readable only by
them (folder 0700, files 0600). Nothing is sent anywhere. Files (JSON Lines, one example per line):

| File | Input | Output | Labelled by |
|---|---|---|---|
| `reading_email.jsonl` | the email exactly as the reading model was given it (subject, sender, date, cleaned text) | the form it filled in | the model that read it |
| `needs_review.jsonl` | the same, for emails whose facts later proved wrong | (fix before training) | |
| `human_answers.jsonl` | the question, why it was asked, the AI's lean, the options | the human's answer | the human |
| `decisions.jsonl` | the situation's category and variables | what was decided, and the outcome | Claude |
| `manifest.json` | counts, and what was left out and why | | |

**Claude's labels are left out unless `--include-claude-labels`.** Anthropic's terms may restrict using Claude's
outputs to train another model; that's the owner's call to make, not the exporter's. Readings by the local model
and the human's own answers are always included. So until the local model reads the mail (LX-MAIL-2), most email
examples come out only with the flag.

Events are pruned after a while (the digest keeps the summary), so export regularly, e.g. weekly.

**The export is a review queue, not training data.** A row whose facts nobody contradicted is not a row anybody
confirmed (most rows have no verdict at all), and the human answering one question isn't approval of a whole
reading. Nothing goes from the export to a model except through the reviewed-data step below.

## The reviewed-data step (2026-12-08)

```bash
linuxai-core training review-template --export ~/linuxai-training/2026-12-01 > ~/review.jsonl
# fill in ~/review.jsonl (each field's status; see below)
linuxai-core training review-submit ~/review.jsonl
linuxai-core training curate --export ~/linuxai-training/2026-12-01 --out ~/linuxai-training/reviewed \
    --manifest ~/linuxai-training/split_manifest.json
```

1. **The template** lists, for every exported email, every critical field of the reading as `pending`: the category,
   the contradictions it noted, and each load's reference, origin, destination, pickup, delivery, equipment, weight,
   rate and per-mile rate, each payment's amount, direction and reference, and each appointment's title, start and
   end. Each row carries its `row_sha256`: the review is bound to exactly that reading.
2. **The human reviews each field**: `confirmed` (the reading is right); `corrected` with the right `value` and a
   `quote` copied from the email that states it; `unknown` (the email doesn't say: the target is empty, which is
   what teaches a model to abstain); `not_applicable` for a whole item that shouldn't exist (`loads[1]`). A field
   the reading missed is added by its path (`loads[1].rate_cents`), with its item's other fields. `complete: true`
   attests that nothing critical is missing. An empty field can't be "confirmed": it's `unknown`, `not_applicable`
   or corrected.
3. **Submitting** records each review in the core (`training_review`), with who sent it from the kernel
   (SO_PEERCRED) and when. The AI's own account can't submit one or read the data. Earlier reviews stay on record;
   the latest counts.
4. **Curating** promotes a row only if: its model is known (a local model, or Claude's with
   `--include-claude-labels`); its contradiction status is known; a human review exists for this exact version of the
   row; every critical field was reviewed and the review is complete; every correction stands on field-specific evidence
   (below); and, if a fact was contradicted, a correction the email itself states resolved it (confirming everything,
   i.e. clearing the flag, isn't enough, and neither is an attestation).
   Everything else goes to `held_out.jsonl` with the reasons. The export folder is hashed before and after and must
   be unchanged; the output and the manifest can't be inside it.
5. **The split** is by whole thread or load, never by single message: rows sharing a message id or thread header,
   a load or payment reference, duplicate text, quoted text (a reply or a forward quoting another), or an
   attachment are one group. Groups are frozen in the manifest: a group keeps its split for good, a new reply joins
   its thread's split, and a row tying a train group to a test group is held out rather than leaked.

**Evidence for a correction** (tightened 2026-12-21 after an independent check of the pull request). The quote must be
in the email, not cut inside a word or number, and state that field's own value: the whole amount as money (`$3,100`
doesn't show 100, and a weight, a reference like AX-2050 or a per-mile rate doesn't show an all-in rate); a weight or
mileage as itself; that date, that time, and a time zone only if one is stated; every word of a place or reference.
Those are marked `stated`. What a quote can't state by itself (a relative date such as "tomorrow", who owes whom, a
contradiction, a reworded title) can stand on the reviewer's explicit word: `attested: true` with a `note` saying why,
marked `attested` in the row's `evidence`. Numbers, places and references are never attested.

**Emails that aren't promoted still tie a thread together.** Groups are formed over every email the core knows, held
or never exported, by its headers, attachments and text (never by an unreviewed reading's guesses). Otherwise a held
reply could hide the link between two promoted emails and let them land in different splits.

**What the record proves.** A review is refused from the AI's own background account. In an interactive session the AI
runs as the human (HANDOFF, known limits), so there the record says "sent from the human's account", not "typed by the
human": submit reviews yourself, and don't have the AI fill them in.

Output (folder 0700, files 0600): `train.jsonl` and `test.jsonl` (the reviewed reading, the model's original reading,
and the review trail), `held_out.jsonl`, `curation_manifest.json` (counts, held-out reasons, the export's file hashes).

## Evaluating before any fine-tuning

`tests/local_model_eval.py` measures a stock local model on frozen, fictional freight threads
(`tests/fixtures/freight_eval.json`, frozen by `freight_eval_manifest.json`: six threads, all test, split by the same
grouping; the script refuses to run if the cases changed after freezing). The scenarios: a counteroffer overriding an
older quote (and a forward duplicating the original), a base rate versus conditional incentives, appointment times
with no time zone, overlapping appointments for one truck, a tracking request sent but not accepted, and a price
agreed by phone versus an unsigned rate confirmation. It scores the model's own reading and the reading after the
production checks (`linuxai-core mail check`: the form's second check, where a zero weight, rate, mileage or amount
is empty; the time-zone check, which drops an offset the email never stated, keeping the local time and noting it in
`normalized_by_code`; and the code check for steering wording) for critical-field accuracy, critical errors (the dangerous mistake each
scenario names), false certainty (a wrong value, a value the email doesn't state, an invented time zone, a claim
that didn't happen), correct abstentions, latency and the server's peak memory.

```bash
sudo linuxai-core models fetch qwen3-4b      # the pinned file (or any llama.cpp server on 127.0.0.1)
LINUXAI_LOCAL_MODEL_URL=http://127.0.0.1:8080 python3 tests/local_model_eval.py --model local:qwen3-4b \
    --server-pid $(pidof llama-server) --out ~/eval-qwen3-4b.json
```

Results so far: TESTING.md. A synthetic score is about these cases, not about real mail.

## The plan

1. On the laptop: switch reading email to the local model (`local:qwen3-4b`) and measure its speed (LX-MAIL-2).
2. A few weeks of real mail: the human's corrections and answers accumulate; export weekly and review.
3. Only then consider an adapter, and only if it can beat **stock plus the production checks** on held-out threads
   (the frozen freight cases and the reviewed test split) with no new critical errors. No adapter is trained or
   installed until then. The core's code check stays whatever model reads the mail.
