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

## The plan

1. On the laptop: switch reading email to the local model (`local:qwen3-4b`) and measure its speed (LX-MAIL-2).
2. A few weeks of real mail: the human's corrections and answers accumulate.
3. Fine-tune Qwen3 4B with a LoRA adapter on these files, on the owner's machine (or a rented GPU, if the owner
   agrees to send the data there). Keep it only if it beats the stock model on emails it wasn't trained on
   (`tests/extract_eval.py --model local:...`). The core's code check stays whatever model reads the mail.
