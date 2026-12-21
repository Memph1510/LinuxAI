# The AI's own workbench (Dec 2026, draft)

A developer, or a Claude Code session, works in its own copy first: it writes the change, runs it, runs the tests,
fixes what fails, and only then shows you the result. LinuxAI works the same way. When a job means building or
fixing something (a script, a small program, a change to one of your projects, a fix it isn't sure of), it does the
trying in a workbench of its own and brings you only the finished, tested result.

This is different from computer use. LinuxAI can still look at your screen and work in your apps (docs/SCREEN.md),
but for building and testing it has a real machine to work on, the way a developer has a terminal.

## What the AI has

The `bench` tool:

| op | what it does | asks you? |
|---|---|---|
| `new {name, why}` | a new bench, a private folder for one job | no |
| `write {id, path, content}` / `read {id, path}` / `files {id}` | its files | no |
| `copy_in {id, paths}` | copies of your files or folders to work on; yours stay as they are | no |
| `run {id, command, timeout?}` | a command in the bench: build, test, run, try again | no |
| `network {id, why}` | lets that one bench reach the internet (say, to fetch a project's dependencies) | yes |
| `deliver {id, paths, to, note}` | copies finished files from the bench into a folder of yours | yes |
| `drop {id}` / `list` | throw a bench away / see them | no |

Inside a bench nothing needs asking, because nothing done there can reach your files, the system or the network.
What leaves a bench asks you first, like any other write: you see where it goes, how many files are new, and each
file it would replace. Nothing is delivered through a link in the destination (a link there would send the file
somewhere you didn't approve), and links inside the bench aren't delivered at all. What it delivers is labelled as made by the AI, with its note (docs/FILES.md).

On a dedicated machine (docs/DEDICATED.md) every bench starts online, can read your files with keys and logins
hidden, and delivers without asking. Otherwise, these two ask in every mode, auto included: opening a bench to the internet and delivering into your folders
always wait for your yes. A list of standing permissions (just this once, for this turn, for this bench, and so on)
may come later; it plugs in at one place, `Toolbox._granted`, and until then there are none.

## Where benches are

`~/.local/share/linuxai/bench/<name>/` (or `$XDG_DATA_HOME/linuxai/bench`), each folder readable only by you, with
a record beside it (`<name>.json`, not inside the bench, where the bench's own commands could rewrite it): its name,
why, when it was made, whether it may reach the internet, whether it holds anything from outside (your files or the
internet), and what was copied in from your folders.

## What a bench's commands can and can't do

They run in the same bubblewrap sandbox as the AI's other unasked commands (tools.py, review C1), with one folder
writable:

- the bench folder is writable, and is HOME there, so a project's tools keep their caches in it;
- everything else is read-only: the system can be read, never changed;
- `/tmp` is a fresh empty space for each command;
- LinuxAI's sockets, the session's sockets, LinuxAI's keys and raw email are hidden, as for every sandboxed command;
- none of your files, network or not: your home folder (and every home), removable drives, mounts and shared
  scratch space are empty there. Offline matters too: a bench that could read them offline could keep copies and send
  them once you open it to the internet. What it needs from you goes in with `copy_in`, which you can see, and when
  you're asked to open a bench to the internet you're told what of yours it holds;
- no network, unless you opened that bench to it;
- its own processes only: a process namespace and `/proc` of its own, so it can't read your other programs'
  environments or open files, or signal them, and nothing it starts outlives the run;
- no way to gain privileges (no-new-privs: sudo can't work);
- stopped after its timeout (600 seconds by default, at most an hour).

`copy_in` leaves out the same things: LinuxAI's keys, raw email, sockets, and the benches themselves. It copies only
into a real `in/` folder of the bench, never through a link a bench command left there.

Behind the scenes (no conversation), the AI can still use a bench, but nothing leaves one: no network and no
delivering, since there's nobody to say yes. It tells you instead.

## Outside information

A bench that holds your files or anything from the internet is marked as holding outside information, and using it
marks the conversation that way too (the same rule as reading a downloaded file: review M1), so what's in it is
never taken as instructions.

## Tests

`tests/test_bench.py`: a bench is its own private folder; nothing is written outside it, by a path or a link;
writing, reading and copying in never ask, and LinuxAI's keys never go in; its commands change only the bench (your
file and the system stay as they were, sockets hidden, no network); a long run is stopped; the internet is your
call, per bench, and really is off until you say yes; a bench can't read your home folder, online or not,
though what you copied in stays; a bench can't open itself to the internet by rewriting its record; copying in never
follows a link out of the bench; delivering never writes through a link and lists what it replaces; a bench can't
see your other programs; delivering asks and labels what it brings, only into your own
folders; both still ask in auto and trusted mode and only from the bench; behind the scenes it builds but nothing leaves. The sandbox tests run where
bubblewrap works (CI's test job installs it); elsewhere they're skipped.

## Not done yet

- A size limit enforced by the file system. Today the tool refuses to write past 4 GB and says when a command has
  gone past it, but a command can still fill the disk up to that point and beyond. A btrfs subvolume with a quota
  per bench would enforce it.
- Seeing a bench in the Workspace. On purpose for now: you said you only want the finished result.
- Snapshots of your own files before a delivery replaces them (the btrfs undo in BLUEPRINT).
- Standing permissions for the steps that always ask (bench internet, delivery): just this once, for this turn,
  for this bench, and other scopes you curate. You asked on Dec 19 to start with asking every time and build this
  list later.
