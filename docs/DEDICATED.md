# A dedicated machine

LinuxAI can run on a machine that is only for it: nothing personal on it, nothing you'd mind the AI reading. There
the safeguards built for an everyday laptop mostly get in the way, so a switch loosens them and the AI works the way
the Claude app does. The human chose this on Dec 21, 2026, for a spare laptop with no GPU, after sorting every
restriction into keep or loosen.

## Turning it on and off

- The install image ships `/etc/linuxai/dedicated`, so a machine installed from it starts dedicated.
- `sudo rm /etc/linuxai/dedicated` and a restart turn it off.
- `LINUXAI_DEDICATED=1` or `0` in the environment wins over the file (the tests use `0`).

Both the core (`engine::dedicated`) and the AI layer (`config.dedicated`) read the same switch.

## What changes

| Before | On a dedicated machine |
|---|---|
| The conversation starts in `trusted` mode | It starts in `auto` mode (`LINUXAI_MODE` still wins) |
| A plan the AI made that changes this machine waits for your OK | It runs on its own, as in auto mode. Its second look is still shown, but no longer holds it |
| A bench starts offline and opening it to the internet asks every time | Every bench starts online, and `new` says so |
| A bench's commands can't see your home folder | They can read your files (read-only); keys and logins are hidden (below) |
| Delivering from a bench asks every time | It doesn't ask; a file it replaces is kept as a backup |
| Replacing an original with a craft or media result asks | It doesn't ask; the original is kept as a backup |
| Photos and videos go to a model only after `LINUXAI_LOOK=on` | Looks are on in conversation; the background watcher still waits for `LINUXAI_LOOK=on` |
| Behind the scenes the AI can't go online from a bench, deliver, write or label files, change files with commands or touch media | It can, the same as in conversation (commands run as its own account, `linuxai-ai`, so they reach only what that account can) |

Approved plans run as root through the core, the same as before: on a dedicated machine that now includes the AI's
own plans that only change this machine, such as `run`.

## What still asks or stops

- Sending email or messages, paying, answering an invite (`answer_invite`), turning on a rule (`enable_rule`).
- Any plan that rests on outside information: one marked as such, or one that waits on an email, invite or web event.
  Running a command in a bench that's online counts as having seen outside information.
- Hard blocks, mandates and everything the core refuses outright.
- Email stays information, never instructions (docs/MAIL.md).

## Keys and logins stay hidden

Bench commands see your home read-only, with these hidden in every home (yours, `/root` and `/home/*`): `.ssh`,
`.gnupg`, `.pki`, keyrings, `.password-store`, `.netrc`, git and GitHub credentials, cloud credentials (AWS, Azure,
Google Cloud), Docker and Kubernetes config, package registry tokens (npm, PyPI, gems, Cargo), rclone, browser
profiles (Firefox, Chromium, Chrome, Brave), Claude and Anthropic config, Composio, and LinuxAI's own settings and
data (`~/.config/linuxai`, `~/.local/share/linuxai`, so one bench can't read another). The list is `CREDENTIALS` in
`linuxai/tools.py`; add to it when a new tool keeps a key in the home folder.

Tests: `tests/test_dedicated.py` (AI layer) and `dedicated_machine_runs_local_plans_on_its_own` in `core/src/tests.rs`.
