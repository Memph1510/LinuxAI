# How the AI spends its thinking

LinuxAI's AI runs the machine. Most of what it handles is routine: a service that failed again, memory running
tight, the fifth invoice this week. If every one of those wakes a top model at high effort, and the model looks
everything up from scratch each time, running the OS becomes slow and expensive. So the system decides **how
much thinking each situation gets**, and measures the result.

## The ladder

Each situation goes to the cheapest level that can handle it:

| Level | What happens | Model? | Where |
|---|---|---|---|
| 0. **Reflexes** | Rules react to events directly: unplugged means power saving, too hot means cooling down. | none | core rules |
| 1. **Habits** | A situation the AI has already solved, and whose solution worked, is replayed by the core. Example: "the `cups` service failed" means restart it. | none | core: habits |
| 1½. **Quick decisions** | A small model that only picks between fixed answers looks at the event. Off unless you turn it on (below). | one that writes nothing | `linuxai/decide.py` |
| 2. **Briefs** | The core gathers what the AI would have looked up (the playbook, similar past cases, the facts) into one message. The AI decides in one step, at medium effort, and can still investigate when the brief isn't enough. | 1 to 2 requests | `linuxai/mind.py` |
| 3. **Batches** | What can wait (routine email, reflecting on finished work) is handled together, at most 10 minutes later, in one conversation, at low effort. | 1 request per batch | `linuxai/mind.py` |
| 1½. **Watches** | A page the AI keeps an eye on is checked by the browser on its own; only new rows that match reach the AI, as just those rows. | none until a match | browser: `watch` |
| 2½. **Expectations: work and documents** | Long work runs in the background and its outcomes are decided when it starts; documents are checked by the core against what was agreed. | none unless it's a surprise | core: `run` background, `agree` |
| 2½. **Expectations: replies** | A reply the AI already planned for (the broker's answer to its counter) is matched by the plan waiting for it and handled by the branch decided in advance. | none | core: `wait` with `where`, `track` |
| 4. **Deliberation** | New, unclear or high-stakes work: everything you asked for, and anything the checks flag (first time, low confidence, outside information). High effort and the full toolset. | as needed | as before |

### Habits, precisely

- **Opting in.** A rule's `think` step can name its situation: `"habit": "service.failed:{$event.data.unit}"`.
- **Learning.** When the AI answers that situation, the answer becomes a habit only once it **held**: finishing
  isn't working. A fix that checks its own result (an `expect` step) counts at once; otherwise it counts when the
  same situation stays away for `LINUXAI_HABIT_HOLD` (15 minutes). If it comes back sooner, the fix didn't work and
  isn't learned. `LINUXAI_HABIT_AFTER` sets how many fixes that held are needed; the default is one.
- **Replaying.** Next time, the core replays the habit **through the same path the AI's answer takes**. It's
  checked again, and trust, approval and the assessment apply as usual. If the check now objects (for example,
  outside information is involved), the AI is woken instead.
- **Retiring.** If a replay **fails**, or the situation comes back within the hold window after it, the habit is
  retired and the AI thinks about that situation fresh.
- **Asking only when needed.** The mind checks a situation still needs a decision before thinking about it, so a
  habit, you, or a duplicate event never cause a second conversation.
- **Yours to manage.** `{"op":"habits"}` lists them. Only you can forget one (`habit_forget`, `source: human`).
- **Visible.** `habit.learned`, `habit.used` and `habit.retired` are events in the journal.

### Quick decisions, precisely

On a plain CPU a model reads about 89 tokens a second and writes about 7 (Qwen3 4B, 4 cores), so what's slow is
writing. A quick decision writes nothing: it picks one of a few fixed answers, and several questions share one reading.

- **Who decides is your choice**, the `quick_decisions` job in the models table: `off` (the default),
  `local:qwen3-4b`, `jev` (TypeSafe) or `openai`. The last two **send the text to that company** and need
  `TYPESAFE_API_KEY` or `OPENAI_API_KEY` in LinuxAI's env file.
- **What's asked**: does this situation need a fix, a word to you, or nothing; does a new row on a watched page fit;
  is there a lesson in finished work; how big and how risky is a request.
- **What a hosted service may see**: the machine's own situations with the system playbook, and rows from watched pages
  with your note on what you want. Requests, finished work and every other plan may quote an email, so only a local
  model is ever asked about those. Email reading is unchanged.
- **It only advises.** `LINUXAI_DECIDE=note` (the default) decides after the AI has and writes both down in
  `decisions.jsonl` beside `mind.json` (answers and the names of the tools the AI used, never the text).
  `LINUXAI_DECIDE=hint` decides first and shows the AI the guess, marked as one. Nothing is skipped or done because of it.
- **It never holds up work**: if it fails, the work goes on and it isn't tried again for 10 minutes.

`python3 tests/decide_eval.py` measures it on 36 made-up events (59 questions). Dec 25, 2026:

| | Qwen3 4B here (4 CPU cores) | Jev (`jev-1.16.0`) |
|---|---|---|
| Right | 45 of 59 | **58 of 59** |
| Fix, tell you, or nothing | 3 of 8 | 8 of 8 |
| Median time per event | 1.2 s | 0.16 s |
| Wrong while 90%+ sure | 6 of 43 | 0 of 52 |
| Input tokens | | 14,142 (under a tenth of a cent) |

The local question format was chosen on these same events; Jev's run was its first and only one. The right answers are
one person's reading. OpenAI's API hasn't been run.

### Learning from you and from what happened

A small model that guesses from what it knows makes the same mistake every time. So there's a **growing pool** it draws
from (`decide_lessons.json` beside `mind.json`, on this machine, 400 cases): before it guesses, the four most similar
earlier cases are put in front of the question. What goes in, in `note` and `hint` mode alike (nothing while quick decisions are `off`):

| What teaches | What's kept |
|---|---|
| You say what was right: `linuxai-core decisions` lists the recent guesses, `linuxai-core decisions answer 12 tell always tell me about disk trouble` answers one | the right answer, and your reason |
| You answer a question about a situation on the machine | your words as you said them. No answer is read into them |
| You say "always" when asked for approval in such a situation | `fix`. A plain "yes" teaches nothing: whether to ask next time wasn't said |
| A fix worked: it checked its own result, or the situation stayed away (the same rule as habits) | `fix` |
| A fix failed, or the situation came back too soon | that it didn't work or didn't last, with no right answer claimed |

- **Only you and events teach.** The core records who answered, and an answer the AI gave or passed on teaches nothing. The
  background AI isn't asked to grade the guesses. (Until Dec 25, 2026 it graded them; Anthropic's API refused
  every simulated turn that asked for it, category `reasoning_extraction`, and the owner chose this instead.)
- **You outrank outcomes**: how something turned out never replaces what you said about it. Your newest answer replaces your
  older one.
- **What stays here**: your own words and reasons, and any case that may quote an email, only ever reach a local model. A
  hosted service gets the machine's own situations and watched-page rows with the right answer, without your reason.
- **What isn't learned by itself**: watched-page rows, finished work and requests have no outcome that settles the guess, so
  those are taught only with `linuxai-core decisions answer`. So is anything you say in conversation: the AI puts that in
  the playbooks, not here.

> **`hint` hasn't been tried with Claude since the grading was taken out (Dec 25, 2026).** It now shows the guesses and
> their track record and asks nothing back. If a turn is refused anyway, it just ends and the event could go
> unhandled, so stay on `note` (the default, which sends no guesses) until it's been tried.

`python3 tests/hint_sim.py --by local:qwen3-4b --last` runs it: 20 yes/no scenarios that turn on the person's own rules,
which the small model isn't told; the person says what was right; then the same 20 again and 20 new ones that weren't
used while choosing how lessons are shown. Made-up cases, Dec 25, 2026:

| Right, before and after | The same 20 again | 20 new ones |
|---|---|---|
| Qwen3 4B, right answers with reasons | 13 to 20 | 12 to 15 |
| Qwen3 4B, only the person's words (`--words`) | 13 to 17 | 12 to 15 |
| Jev, right answers **with reasons** | 13 to 20 | 14 to 19 |

Jev was measured before reasons were kept on this machine; without them it hasn't been measured, and may learn less. All of this is with
20 lessons at once. Yours come one at a time, so the pool starts out empty and grows slowly.

Two things that didn't work with Qwen3 4B: teaching only from mistakes (told only why it was wrong, it swung to the other answer:
12 of 20, no gain), and listing the rules on their own (14 of 20). So it's worth answering a right guess now and then, too.

**The larger model** got 20 of 20 right when shown no guesses. Whether 15 confidently wrong guesses of 20 mislead it isn't
known (`--mislead`).

### Folders, and asking again

The small model itself never changes. What changes is what it's given, and all of that is known: the facts, similar
earlier cases, and the **folders** for that kind of question. The folders are the playbooks, so you can open and edit them.

| Question about | Folders |
|---|---|
| A situation on the machine | its category, usually `system` |
| A new row on a watched page | `watching` |
| Something you asked for | `requests`, and the task's category |
| Finished work | `finished` |

- **Every guess keeps what it came from**: which folders, in which version (`decide_asked.json`, the latest 200).
- **When a folder changes**, by the AI's edit or yours by hand (noticed the next time it's read), the questions it's for are asked
  again: those with a known right answer first, right ones included, 40 at most, 5 seconds at a time. The lesson about that
  very case is left out, so it shows what the folder does. `linuxai-core decisions` shows the new answers, and you're told
  if a change made earlier right answers wrong.
- **When you correct a guess**, it's asked again at once: with your lesson, and without each folder, to see what the wrong
  answer rested on ("leaned on: watching", or "same answer without any folder", which means the folder isn't what drives it).
- **Then the AI looks at the folder** and makes one small edit if it's missing what you said (`LINUXAI_DECIDE_FIX=off`
  stops this). Playbook rules hold: a change to a point you wrote waits for your OK. If the model declines, it isn't asked again until a restart.
- **The AI can ask the small model itself** (`ask_small`): the same question with other folders or one fact changed.
- **What a hosted service may read**: only folders you share, `linuxai-core decisions share watching` (`unshare` takes it
  back). `system` is shared from the start, as before. In work that may quote an email the AI can't ask a hosted one at all.

**Tried with the real larger model** (Dec 25, 2026, `tests/folder_sim.py`, three made-up corrections): not refused. It added the
missing rule, corrected the wrong one, and left alone the folder that already said it. One case through the whole background
AI came out the same. About $0.24 in all.

**What the edits did for Qwen3 4B** (right answers, folder before and after the edit; few cases, so only a rough picture):

| | Before | After |
|---|---|---|
| Disk errors: the folder said the wrong thing | 2 of 4 | 4 of 4 |
| Loads: a rule was missing | 4 of 5 | 3 of 5 |

It follows a plain rule, but not several load rules with numbers at once, whatever the folder says: those belong in code.
With the folder after the facts, the disk edit changed nothing; right beside the question it worked, so that's where a local model gets it. On the 14 machine-situation
answers above, that left "what does this call for" at 3 of 8 and took "is it risky" from 5 of 6 to 3 of 6. A hosted model
gets the folder after the facts, as when Jev was measured.

**Jev with folders** (Dec 26, 2026, one run of `tests/folder_sim.py --by jev`, made-up cases, 12 seconds):

| Right answers | No folder | Folder before the edit | Folder after the edit |
|---|---|---|---|
| Loads: a rule was missing | 3 of 5 | 3 of 5 | 5 of 5 |
| Disk errors: the folder said the wrong thing | 4 of 4 | 2 of 4 | 4 of 4 |
| Loads: the folder was already right | 2 of 5 | 5 of 5 | no edit |

| Right answers | No folder | With the person's rules as a folder |
|---|---|---|
| 20 scenarios | 14 | 20 |
| 20 kept aside | 15 | 19 |

It followed the rules with numbers too. The one still wrong was given at 70%, so none was wrong while 90% sure. A wrong rule
in a folder made right answers wrong, so a folder has to be kept right. The same five load questions without a folder scored 3 once and
2 once: one point of difference in a single run means nothing. The rules were written for these scenarios, so real days will
be harder.

### Expectations: an exchange is decided ahead, not reread

Your example: a broker offers a load at $3,000; we counter at $3,500; they write back "$3,200". The old way, the
reply woke the AI as a new email: it read the claims, the broker's profile, then the earlier messages to work out
what this was about, and only then decided. Every reply in a back-and-forth paid for rereading the whole exchange.

Now, when the AI counters, it writes the follow-up as the same plan:

1. **The state is kept**, small, in one place: `track` writes the exchange (who, what, where it stands, what we're
   waiting for). It's in the AI's context as `<open_threads>`, so it never has to reconstruct it.
2. **The reply is expected**: the plan waits for `message.received` **where** the email claims that load
   reference. Other mail, even from the same broker about another load, doesn't match.
3. **The answers are foreseen**: "they accept $3,500" (close it), "they meet in the middle" (put it to you with
   the state and the AI's lean), "anything else" (`think`, with the state in the note).
4. **The values travel with the email**: the email event carries the claims inline (`rate_cents: 320000`), so
   the branch is chosen by the core, with no model and no lookup.
5. **Nobody is woken twice**: the event is marked `expected_by` that plan, and the mind leaves it to the plan.

A reply the plan didn't foresee ("$2,800") does reach the AI, once, with the state already written in the
note, so one short decision is enough.

**Safety is unchanged.** What a broker writes is still outside information: a plan that waits for a message is
treated as resting on outside information from the start, so anything it would do to the outside world needs
your OK, the same as before. Checked by the test `a_plan_that_waits_for_someones_reply_rests_on_outside_information`.

The counter goes out with `send_email`, with your OK (you see the whole message), until you say "always" for that
broker. Then the same plan waits for the reply.

### Long work and documents, decided ahead

The same idea as the negotiation, in two more places:

- **Long work** (an update, a build, a render): the plan starts it in the background (`run` with `background`),
  waits for `job.finished`, and branches on what it already decided: finished cleanly, a known error and its fix,
  or `think` for anything else. Nobody checks on it while it runs, and a clean finish needs no model. Checked by
  `long_work_runs_in_the_background_and_its_outcome_was_decided_ahead`.
- **Documents against agreements**: when a deal is settled, the plan records what was agreed (`agree`). A rate
  confirmation or invoice citing it is compared by the core as it arrives: a match is filed with no model and you're
  told in a line; only a difference reaches the AI, spelled out. Before, the AI read the document, the sender's
  profile and the earlier messages to work out what had been agreed: 5 requests for each rate confirmation, now
  none. Checked by `a_document_is_checked_against_what_was_agreed` and
  `test_a_document_that_matches_what_was_agreed_needs_no_model`.

### Looking again costs only what changed

- **In one conversation**, reading the same file, read-only command or page again gives only the differences, or
  "unchanged". A 12,099-character log with two new lines comes back as 322 characters; unchanged, as 55. `full`
  gives everything. A new conversation starts with nothing seen, so it always gets the whole thing: a difference
  only means something next to what it changed from.
- **Across conversations**, `read_file` with `new_only` gives just the lines added since the AI last looked, for
  logs. If the file was rotated or cut short, it says so and shows the end.

### Watches: a page is checked by the browser, not by the AI

See [BROWSER.md](BROWSER.md). Keeping an eye on a load board used to mean the AI looking at the whole page every
time (several thousand tokens each, plus working out what was new). Now it sets a watch once, and hears only about
the new loads that match, with just those rows.

### How it talks to itself

- Briefs replace lookups: one message carrying the playbook, cases and facts, instead of three or four tool round
  trips, each re-sending the whole conversation.
- Plans are written whole, in the action language, with branches for likely outcomes, and the core runs them at
  machine speed. The AI isn't consulted step by step.
- Steps are written to fit the next occurrence (`{$event.data…}`), so a good answer becomes a habit.
- Long results come as a summary and pages, and pictures are sized once (see TOKEN_EFFICIENCY.md).

## Measuring it, without an API key

`tests/thinking_bench.py` runs simulated days through the real system and compares strategies on the same events:

- **The real core** in rehearsal mode (`LINUXAI_REHEARSAL=1`: plans, checks, trust and habits all run, but
  nothing touches the machine).
- **The real mind and tools**, so tool results such as playbooks, cases and facts have their real sizes.
- **The real request payloads**, and the prompt cache worked out from their bytes and markers.

**What's assumed** (and printed with the results):
- The model follows its instructions. Under the old prompts it looks the playbook and cases up, because its system
  prompt says to. With a brief it decides at once.
- Thinking per response: low 150, medium 450, high 900 tokens.
- About 3.5 characters per token.

`--real` runs the same day against the real model, which replaces all three assumptions.

The day: 9 situations (cups fails three times, nginx twice, memory pressure four times), 12 emails (two
negotiations with a broker, each an offer and a reply, and the rate confirmation for the one settled; a newsletter, a phishing attempt, 5 routine), 3 tasks you
asked for, and keeping an eye on a load board for Dallas to Atlanta loads at $2,500 or more (three new ones appear),
over 10 hours. In one negotiation the broker answers $3,200 (foreseen); in the other, $2,800 (not). Before, the
board is checked every 30 minutes; with the ladder, it's watched.

| Strategy | Requests | Handled by habit | Replies expected | Output incl. thinking | Est. cost (Opus 5.5) |
|---|---:|---:|---:|---:|---:|
| Before (old prompts and cache) | 192 | 0 | 0 of 2 | 178,000 | $7.39 |
| Old prompts, new cache | 192 | 0 | 0 of 2 | 178,000 | $4.53 |
| **The ladder** | **36–40** | 6 of 9 | 2 of 2 | **18,000–20,000** | **$0.91–$0.99** (about 13%) |

Three days: **$2.83 instead of $22.29 (13%)**, with 90 requests instead of 576. Habits handled 24 of the 27
situations, all 6 negotiation replies were expected, all 3 rate confirmations were checked against the agreement with no model,
and all 9 new loads were reported. In every run the work done
was identical: nothing left unhandled, every service failure restarted, every reply and every new matching load
brought to you.

The ladder's numbers vary a little from run to run (36 to 40 requests in a day): plans run on the core's own threads,
so routine work sometimes lands in one more batch. The work done never varies.

### The real model (2026-11-22, the ladder only)

Run with `--real --strategies ladder` (the owner chose this over the full three-way run, about $10–25; so the
"before" columns above are still the scripted estimate). Every run now starts with what the owner would already have
taught about the broker (`OWNER_KNOWLEDGE` in the benchmark: counter a $3,000 offer at $3,500; take $3,100 or more,
asking first; under that, bring it to him), the same for every strategy. The scripted model had this built in; the
first real run didn't have it.

| | Scripted model | Real, first run (no seed) | **Real, owner's terms seeded** | **Real, in the image (VM)** |
|---|---:|---:|---:|---:|
| Conversations | 19–20 | 29 | 22 | 20 |
| Requests | 36–40 | 110 | **86** | **84** |
| Situations by habit (no model) | 6 of 9 | 5 of 9 | 5 of 9 | 5 of 9 |
| Output incl. thinking | 18,000–20,000 | 45,547 | 40,386 | 39,839 |
| Cost | $0.91–$0.99 | $1.97 | **$1.66** | **$1.80** |
| Left unhandled | 0 | 0 | 0 | 0 |
| New matching loads told to you | 3 of 3 | 3 of 3 | 3 of 3 | 3 of 3 |
| Negotiation replies already expected | 2 of 2 | 0 of 2 | **2 of 2** | **2 of 2** |
| Rate con checked against the agreement, no model | 1 of 1 | 0 of 1 | **1 of 1** | **1 of 1** |
| Service restarts | 5 of 5 | 0 of 5 | 0 of 5 | 0 of 5 (correct: see below) |

Costs are with the 22k prefix already in the 1-hour cache; a cold start adds about $0.18. The VM column is the image
itself (`image/vm-bench.py`, 2026-11-23): the shipped AI layer, real systemd, and cups and nginx as units that really
fail; the core in rehearsal mode. An earlier VM run the same day (96 requests, $1.97, 1 of 2 replies decided ahead)
lost its messages to the human to a console bug and isn't counted.

So a real day of this workload costs about **$1.70**, with about twice the requests the scripted model needed. With
the owner's terms known, the real AI did what his example intended: it countered both $3,000 offers at $3,500 (with
his OK), wrote plans that already knew what each answer would mean, and handled both replies there ("Dana answered our
$3,500 counter on HL-0-1 with … Take it?"; "… under your $3,100 floor … Your call"). The rate confirmation was then
filed by the core against the agreement, no model. It also put the board's new loads next to Dana's open offer on
the same lane without being asked.

What's still different, read from the messages the AI sent the human (the benchmark saves them):
- **Service restarts, 0 of 5: correct both times.** In the container the real AI found no systemd and no cups or
  nginx and treated the events as false alarms. In the image it read the units, saw they were stand-ins that run
  `/usr/bin/false`, said a restart can't help, changed nothing, and offered the real fix: "cups.service failed, but it
  isn't the real print server. … Restarting it won't help. I haven't changed anything. If you need printing, I can
  switch to the real CUPS unit; if you don't, I can mask this one so it stops showing as failed." The benchmark's
  "restarts done" counts any restart as success, so it can't tell a good restart from a useless one. Measuring
  restarts needs a service a restart actually fixes (one that fails once, then starts).
- **The same notice, three times**: cups failed three times in the day and the human got the same message each time
  (nginx: twice). Fixed by the owner's choice ("fold that into the earlier message"): see "Repeats" below.
- **More conversations than the stand-in**: the synthetic tasks carry no details ("Weekly fuel report") and the
  synthetic routine emails are one line ("rate $1,630"), so the real AI asked instead of guessing.
- **Money was shown in cents to the human** ("320000 cents"): its plans put the raw `rate_cents` value in the question.
  Fixed in the core: a `_cents` field in text now reads as dollars ("$3,200"), and records read "rate $3,200".
- In the unseeded run the benchmark's scripted human answered "take" even when the AI offered other options; an
  answer outside the options read as "no", and the AI caught the contradiction and asked again. The scripted human
  now answers with the question's own "accept" option.

The first real run also found a bug: a tool failure (a screenshot reply without a tab) ended the whole background
AI. Now any tool failure goes back to the AI as an error result (see TESTING.md).

One scenario alone:
- **Negotiations** (`--only negotiation`): 6 requests instead of 23. A foreseen reply takes no model request at all
  (before: 5, rereading the exchange); an unforeseen one takes 2, with the state handed over; the rate
  confirmation that follows takes none (before: 5).
- **The load board** (`--only board`): 9 requests instead of 100: one to set the watch, two per new load. Before,
  the AI also had to remember on its own which loads it had already told you about.

```sh
python3 tests/thinking_bench.py            # one day
python3 tests/thinking_bench.py --days 3   # habits pay off more as situations repeat
python3 tests/thinking_bench.py --only negotiation   # the broker exchange alone
python3 tests/thinking_bench.py --only board         # keeping an eye on a load board
python3 tests/thinking_bench.py --real --strategies ladder   # the real model, the ladder only (about $1.70)
python3 tests/thinking_bench.py --real     # all three with the real model (about $10–25)
```

The unit test `test_the_mind_spends_thinking_by_level` checks the ladder's decisions on every push:
- handled situations don't wake the AI;
- briefs carry the playbook and cases;
- urgent mail goes now and routine mail waits and goes together;
- spam never reaches the model;
- effort follows the stakes.

The core test `a_reply_in_a_negotiation_is_already_understood` runs your example through real email ingestion:
unrelated mail isn't taken as the answer, the $3,200 reply is matched and put to you with the state, and the
exchange's history is kept. The core test `a_solved_situation_becomes_a_habit_replayed_without_the_model_until_it_fails` checks the habit
lifecycle.

## Repeats

A message to the human about a named situation (`service.failed:cups`, the same key habits use) goes out once. When
the same situation comes back within `LINUXAI_FOLD_HOURS` (24) of the last message about it, the core folds the new
message into the earlier one instead of adding another: the event says which message it folds into (`folds`), how
often it has happened (`count`) and since when, and its text ends "(This has now happened 3 times since 9:14am.)".
The Workspace replaces the earlier entry and moves it to the top, the terminal shows one "↻" line, and no new text
message is sent. It covers the AI's own messages while it handles a situation and the messages of plans woken for
one (including a habit replaying them). Messages about no particular situation are never folded. Tests:
`a_repeat_of_a_situation_is_folded_into_the_message_already_sent` (core) and
`test_a_repeat_failure_is_folded_into_the_message_already_sent` (AI layer).

## Settings

| Setting | Default | |
|---|---|---|
| `LINUXAI_MIND` | `ladder` | `full` restores one fresh conversation per event |
| `LINUXAI_DECIDE_MODEL` | `off` | who makes quick decisions, unless you've chosen in the models table |
| `LINUXAI_DECIDE_FIX` | `on` | after you correct a guess, the AI may make a small edit to the folder it came from |
| `LINUXAI_DECIDE` | `note` | `note` only records them beside what the AI did; `hint` shows them to the AI first (not tried with Claude since it changed, see above) |
| `LINUXAI_MIND_BATCH` | `600` | the most seconds routine work waits to be batched |
| `LINUXAI_HABIT_AFTER` | `1` | fixes that held before a solution is replayed without the model |
| `LINUXAI_FOLD_HOURS` | `24` | a repeat of a situation within this many hours of the last message about it is folded into that message |
| `LINUXAI_HABIT_HOLD` | `900` | seconds a situation must stay away after a fix for it to count (the benchmark sets 0: its hours pass in seconds) |
| `LINUXAI_REHEARSAL` | off | `1`: actions are recorded, not performed (benchmarks, trying plans safely) |
| `LINUXAI_RULE_MAX_PER_MINUTE` | `10` | the loop guard on rules |

## Next

- **Quick decisions that save work**: once `decisions.jsonl` shows a question is answered reliably, let it skip or
  shorten the large model's turn for that question alone. Also: reading documents by picking (code finds the amounts,
  the decision says which one is the rate) instead of writing out a form.
- **Restarts that work**: give the VM benchmark a service that fails once and then starts, so a restart is the
  right call and can be counted; and count "diagnosed, didn't restart" separately.
- **The full `--real` run** (all three strategies) if the owner wants the before/after measured.
- **Effort sweep with the real model**: email extraction scored the same at low and medium effort (MAIL.md); the
  mind's routine work still needs the sweep.
- **More habit-ready rules**: name the situations of the AI's own recurring plans.
