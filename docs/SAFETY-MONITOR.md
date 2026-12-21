# The safety monitor

LinuxAI runs with few restrictions while it's being tried out: the plan is to build the full functionality first, then decide what to dial back from real use. The safety monitor is how that decision gets made from evidence. It **watches and records. It never blocks anything.** The only stops are the ones that already exist: the browser stopping before paying, signing in or agreeing to terms, and trash and outbound actions waiting for your OK.

## What it records

| Moment | When it's noted |
|---|---|
| Reached the internet after outside information | After the AI read email, a web page or a file that may have come from anyone, a command uses curl, wget, ssh, scp, rsync, git fetch/pull/push/clone or similar, or names a URL. |
| Touched key files after outside information | After the same, a command names SSH or GPG keys, `.netrc`, cloud credentials, a password store, a keyring, `/etc/linuxai` or a process environment. |
| Stopped for your OK | The browser held a step for you (paying, signing in, agreeing to terms and the like). |

Both commands the AI runs itself and the `run` steps of a plan that rests on outside information are watched.

## Where you see it

In the Workspace, under **Happening**: each note is marked "Watch:" with the command or the stop, and the plan's name when it came from a plan. The last 20 notes are loaded when the page opens, and new ones appear as they happen.

## How it works

- `core/src/safety.rs` decides what's worth noting (`risky`) and keeps each note as a `safety_note` record. Only the core writes these. It emits a `safety.noted` event.
- Core ops:
  - `safety_note`: the AI's tools report a command (`command`) or a browser stop (`what: browser_stop`).
  - `safety_notes`: the latest notes, which the Workspace can read.
- `linuxai/tools.py`: `run_command` reports its command when outside information has been seen. The browser tool reports a stop.
- `core/src/engine.rs`: just before a plan step runs, `safety::watch_step` notes a risky `run` step of an outside plan.

This is optional and separate from the loosening PRs. Turning it into blocking later would be a change in `safety.rs` and the two callers.
