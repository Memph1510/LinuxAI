"""`cortex`: the terminal implant. Step inside the machine's mind and give it intent."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
from pathlib import Path
from typing import Any

from . import __version__, files, ui
from .config import Config
from .memory import Memory
from .tools import Toolbox, time_ago

BANNER = """\
{title}  you give the intent, it runs the machine, you're the guardrail.
mode: {mode} · model: {model} · memory: {solutions} solutions, {notes} notes
Type what you want. /help for commands. Ctrl-C stops whatever it is doing."""

HELP = """\
/help                 this list
/mode ask|trusted|auto
                      ask: confirm every change · trusted: read-only and learned commands run
                      on their own (default) · auto: everything runs, you watch and Ctrl-C
/inbox                let it look at what the observer noticed
/solutions            what it has learned so far
/notes                facts it keeps about this machine and you
/log                  recent actions and your decisions
/allow                commands you've told it to always run
/voice on|off         talk instead of typing: Enter on an empty line to talk, Enter when done; it answers out loud
/talk                 say one thing (push to talk)
/new                  start a fresh conversation (memory is kept)
/quit                 leave (Ctrl-D works too)
!<command>            run a shell command yourself, bypassing the AI"""


def _setup_readline(config: Config) -> None:
    try:
        import atexit
        import readline
    except ImportError:
        return
    hist = config.home / "history"
    try:
        readline.read_history_file(hist)
    except OSError:
        pass
    readline.set_history_length(2000)
    atexit.register(lambda: readline.write_history_file(hist))


def show_solutions(memory: Memory) -> None:
    rows = memory.list_solutions()
    if not rows:
        ui.out(ui.dim("  nothing learned yet"))
    for s in rows:
        ui.out(f"  #{s['id']:<4} {s['title']}  " + ui.dim(f"used {s['uses']}x · {time_ago(s['created'])}"))
    ui.out(ui.dim(f"  readable copies: {memory.config.mind_dir / 'solutions'}"))


def show_log(memory: Memory) -> None:
    for a in reversed(memory.recent_actions(25)):
        code = "" if a["exit_code"] is None else f" exit {a['exit_code']}"
        ui.out(ui.dim(f"  {time_ago(a['ts']):>8}  {a['kind']:<8} {a['decision']:<10}{code}  ") +
               a["detail"].splitlines()[0][:100])


YES_NO = {"y": "yes", "yes": "yes", "n": "no", "no": "no", "always": "always", "a": "always"}


def use_models(config: Config, core, job: str) -> None:
    """Take this job's model (and the effort) from the core's table: the human's choice, the environment or the default."""
    if not core:
        return
    try:
        jobs = {j["job"]: j for j in core.request("models")["jobs"]}
    except Exception:  # noqa: BLE001 - an older core without the table: keep the config's own values
        return
    if jobs.get(job, {}).get("uses"):
        config.model = jobs[job]["uses"]
    if jobs.get("thinking_effort", {}).get("uses"):
        config.effort = jobs["thinking_effort"]["uses"]


def decider(core):
    """Who makes the mind's quick decisions, looked up each time so a change needs no restart ("off": nobody)."""
    def uses() -> str:
        return next((j["uses"] for j in core.request("models")["jobs"] if j["job"] == "quick_decisions"), "off")
    return uses


def seen(config: Config, words: list[str]) -> str:
    """What's kept of the apps the AI has looked at (docs/SEEN.md), for the human: how much, and emptying a folder."""
    from .seen import Seen, show
    kept = Seen(config.home / "seen")
    if words[:1] == ["clear"] and len(words) == 2:
        return f"Removed {kept.clear(words[1])} from {words[1]}."
    kept.tidy()
    return show(kept.folders())


def connect_core():
    from .core_client import Core

    core = Core()
    return core if core.available() else None


class Voice:
    """Push to talk in the session: Enter to start, Enter to stop; the answer is spoken; talking again cuts it off.
    Each state is also an event (voice.listening, voice.heard, voice.speaking, voice.done), for the screen's
    voice indicator."""

    def __init__(self, core=None):
        self.on = False
        self.speaking = None
        self.core = core

    def _tell(self, kind: str, **data) -> None:
        if self.core:
            try:
                self.core.request("event", kind=kind, data=data)
            except Exception:  # noqa: BLE001 - the indicator is a convenience
                pass

    def hush(self) -> None:
        if self.speaking and self.speaking.poll() is None:
            self.speaking.terminate()
            self._tell("voice.done")
        self.speaking = None

    def listen(self) -> str | None:
        import subprocess

        from .tools import core_binary
        self.hush()
        ui.out(ui.magenta("  ● listening… press Enter when you're done"))
        self._tell("voice.listening")
        r = subprocess.run([core_binary(), "voice", "listen"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        try:
            out = json.loads(r.stdout)
        except ValueError:
            out = {"ok": False, "error": "the voice organ didn't answer"}
        if not out.get("ok"):
            ui.out(ui.dim(f"  {out.get('error')}"))
            self._tell("voice.done")
            return None
        ui.out(ui.dim("  you said: ") + out["text"])
        self._tell("voice.heard", text=out["text"])
        return out["text"]

    def say(self, text: str) -> None:
        import subprocess

        from .tools import core_binary
        if not text.strip():
            return
        self.hush()
        self.speaking = subprocess.Popen([core_binary(), "voice", "say"], stdin=subprocess.PIPE,
                                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, text=True)
        self.speaking.stdin.write(text)
        self.speaking.stdin.close()
        self._tell("voice.speaking", text=text[:300])


def shared_screen(core):
    """The screen organ (Hyprland). It may start after us, or not at all in the text session: the tool is offered
    only while it's running."""
    from .core_client import Core, compositor_socket

    return Core(path=compositor_socket(), timeout=60) if core else None


def shared_browser(core):
    """The browser organ, on the OS (alongside the core). It may start after us: requests just fail until it's up."""
    from .core_client import Core, browser_socket

    return Core(path=browser_socket(), timeout=120) if core else None


def follow_activity(core, pending: dict) -> None:
    """Print what the system is doing as it happens (runs in a background thread)."""
    import threading

    def show(text: str) -> None:
        ui.out("\r" + text)

    def loop() -> None:
        try:
            for ev in core.follow():
                kind, data = ev.get("kind", ""), ev.get("data") or {}
                if kind == "ai.tell" and data.get("folds") is not None:
                    # A repeat of something already said, marked as such (the text ends with how often and since when).
                    show(ui.dim("↻ ") + str(data.get("text", "")))
                elif kind == "ai.tell":
                    show(ui.magenta("◆ ") + str(data.get("text", "")))
                elif kind in ("plan.waiting", "plan.reminder") and (data.get("wait") or {}).get("question"):
                    w = data["wait"]
                    pending[data["plan_id"]] = w
                    opts = " / ".join(w.get("opts") or [])
                    prefix = "reminder: " if kind == "plan.reminder" else ""
                    show(ui.yellow("? " + prefix) + ui.bold(w["question"]) + (ui.dim(f"   [{opts}]") if opts else ""))
                    if w.get("why"):
                        show(ui.dim(f"  why I'm unsure: {w['why']}"))
                    if w.get("lean"):
                        show(ui.dim(f"  I'd lean: {w['lean']}"))
                    if w.get("fallback"):
                        show(ui.dim(f"  if I don't hear back in time: {w['fallback']}"))
                elif kind in ("plan.finished", "plan.stopped", "plan.failed"):
                    pending.pop(data.get("plan_id"), None)
                    if kind == "plan.failed":
                        show(ui.red(f"✗ {data.get('plan')}: {data.get('error')}"))
                elif kind == "action.done":
                    show(ui.dim(f"· {data.get('explain')}  ({data.get('plan')})"))
                elif kind == "action.failed":
                    show(ui.red(f"· {data.get('explain')} failed: {data.get('error')}"))
                elif kind in ("task.created", "task.done", "task.failed"):
                    color = ui.red if kind == "task.failed" else ui.green
                    show(color(f"◇ task {kind.split('.')[1]}: {data.get('title')}") +
                         (ui.dim(f"  ({data.get('error')})") if data.get("error") else ""))
                elif kind == "message.received":
                    show(ui.dim(f"✉ {data.get('from')} [{data.get('category')}]: {data.get('subject')}"
                                f"{'' if data.get('authenticated') else '  (sender not verified)'}"))
                elif kind == "playbook.updated":
                    show(ui.green(f"✓ playbook {data.get('category')}: {data.get('reason')}"))
                elif kind in ("rule.added", "trust.granted"):
                    show(ui.green(f"✓ {kind.replace('.', ' ')}: {data.get('rule') or data.get('plan')}"))
                elif kind.split(".")[0] in ("power", "battery", "memory", "cpu", "temperature", "service"):
                    show(ui.dim(f"· noticed {kind}"))
        except OSError:
            show(ui.red("· lost connection to the LinuxAI core"))

    threading.Thread(target=loop, daemon=True).start()


def route_answer(core, pending: dict, line: str) -> bool:
    """A short reply to an open question goes straight to the waiting plan, with no model involved."""
    if not core or not pending:
        return False
    plan_id, wait = list(pending.items())[-1]
    low = line.strip().lower()
    opts = [o.lower() for o in (wait.get("opts") or [])]
    answer = YES_NO.get(low) if wait.get("approval") else (line.strip() if low in opts else None)
    if answer is None and low.isdigit() and 1 <= int(low) <= len(opts):
        answer = wait["opts"][int(low) - 1]
    if answer is None:
        return False
    core.request("answer", plan_id=plan_id, text=answer, source="human")  # typed by the human, not passed on by the AI
    pending.pop(plan_id, None)
    return True


def repl(config: Config) -> None:
    from .agent import Agent

    memory = Memory(config)
    core = connect_core()
    use_models(config, core, "thinking")
    toolbox = Toolbox(config, memory, core=core, browser=shared_browser(core), screen=shared_screen(core))
    toolbox.decider = decider(core) if core else None
    agent = Agent(config, memory, toolbox)
    _setup_readline(config)
    ui.out(BANNER.format(title=ui.bold("LinuxAI"), mode=config.mode, model=config.model,
                         solutions=len(memory.list_solutions()), notes=len(memory.all_notes())))
    pending: dict = {}
    voice = Voice(core)
    if core:
        ui.out(ui.dim("connected to the LinuxAI core: you'll see what the system is doing as it happens"))
        for w in core.request("waiting").get("plans", []):
            if (w.get("wait") or {}).get("question"):
                pending[w["plan_id"]] = w["wait"]
                ui.out(ui.yellow("? ") + w["wait"]["question"])
        follow_activity(core, pending)
    while True:
        unseen = len(memory.unseen_inbox())
        badge = ui.yellow(f"[{unseen} noticed] ") if unseen else ""
        try:
            line = input("\n" + badge + ui.cyan("❯ ")).strip()
        except EOFError:
            ui.out()
            return
        except KeyboardInterrupt:
            ui.out()
            continue
        voice.hush()  # anything you do cuts off what it's saying
        if not line and voice.on:
            heard = voice.listen()
            if heard:
                agent.turn(heard, spoken=True)
                voice.say(agent.last_text())
            continue
        if not line:
            continue
        if route_answer(core, pending, line):
            continue
        if line.startswith("!"):
            toolbox.cwd = toolbox._spawn(line[1:], config.command_timeout)[2]
            continue
        if line.startswith("/"):
            cmd, _, arg = line[1:].partition(" ")
            if cmd in ("quit", "exit", "q"):
                return
            elif cmd == "help":
                ui.out(HELP)
            elif cmd == "mode" and arg in ("ask", "trusted", "auto"):
                config.mode = arg
                ui.out(ui.dim(f"  mode is now {arg}"))
            elif cmd == "mode":
                ui.out(ui.dim(f"  mode is {config.mode}; choose ask, trusted or auto"))
            elif cmd == "talk":
                heard = voice.listen()
                if heard:
                    agent.turn(heard, spoken=True)
                    voice.say(agent.last_text())
            elif cmd == "voice":
                import subprocess

                from .tools import core_binary
                if arg in ("on", "off"):
                    voice.on = arg == "on"
                    ui.out(ui.dim("  voice on: press Enter on an empty line to talk, Enter again when done; "
                                  "anything you type or say cuts off what it's saying" if voice.on else "  voice off"))
                caps = json.loads(subprocess.run([core_binary(), "voice", "caps"], capture_output=True, text=True).stdout or "{}")
                ui.out(ui.dim(f"  listening: {caps.get('record') or 'no recorder'} → {caps.get('speech_to_text') or 'no speech-to-text'}; "
                              f"speaking: {caps.get('text_to_speech') or 'nothing'}"))
                if caps.get("advice"):
                    ui.out(ui.dim("  " + caps["advice"]))
            elif cmd == "new":
                agent.reset()
                ui.out(ui.dim("  fresh conversation; long-term memory kept"))
            elif cmd == "solutions":
                show_solutions(memory)
            elif cmd == "notes":
                for n in memory.all_notes():
                    ui.out(f"  ({n['category']}) {n['fact']}")
            elif cmd == "log":
                show_log(memory)
            elif cmd == "allow":
                ui.out("\n".join(f"  {p}" for p in memory.allow_prefixes()) or ui.dim("  none yet"))
            elif cmd == "inbox":
                if not unseen:
                    ui.out(ui.dim("  nothing new"))
                else:
                    agent.turn("Look at what you noticed while I was away. Tell me what matters, briefly, "
                               "and propose (don't start) fixes for anything that needs attention.")
            else:
                ui.out(ui.dim("  unknown command; /help"))
            continue
        agent.turn(line)


def mind(config: Config) -> None:
    """Behind the scenes: handle plans that need judgment and answers to the AI's questions."""
    import time

    from .agent import Agent
    from .core_client import Core

    core = Core()
    while not core.available():
        time.sleep(3)
    config.mode = "auto"
    use_models(config, core, "background")
    memory = Memory(config)
    toolbox = Toolbox(config, memory, core=core, mind=True, browser=shared_browser(core), screen=shared_screen(core))
    toolbox.decider = decider(core) if core else None
    agent = Agent(config, memory, toolbox)

    import threading

    from .mind import Mind

    state = Path(os.environ.get("LINUXAI_MIND_STATE") or
                 Path(os.environ.get("XDG_STATE_HOME", Path.home() / ".local" / "state")) / "linuxai" / "mind.json")
    mind_ = Mind(agent, core, state=state, decider=decider(core))
    lock = threading.Lock()

    def tick_now_and_then() -> None:  # what's batched gets handled even when nothing new arrives
        while True:
            time.sleep(10)
            try:
                with lock:
                    mind_.tick()
            except Exception as e:  # noqa: BLE001 - the timer keeps going (review 2026-11-30 #7); the work is kept
                print(f"linuxai mind: timer: {e}", flush=True)

    threading.Thread(target=tick_now_and_then, daemon=True).start()
    print(f"linuxai mind: thinking strategy {mind_.strategy}", flush=True)
    follow_core(core, mind_, lock)


def follow_core(core: Any, mind_: Any, lock: Any, forever: bool = True) -> None:
    """Hand the mind every event, for good: when the core restarts (its stream ends, or the socket goes away) wait and
    reconnect, picking up after the last event handled (review 2026-11-30 #6: the mind used to exit there, and its
    unit didn't restart it after a clean exit)."""
    import time

    pause = 1.0
    while True:
        try:
            while not core.available():
                time.sleep(pause)
                pause = min(pause * 2, 60.0)
            with lock:
                if mind_.cursor is None:
                    # First start: what's waiting now, then everything new.
                    mind_.cursor = core.request("events", since=0, limit=0).get("last", 0)
                    # As events, so a turn that fails is kept and tried again like any other.
                    for w in core.request("waiting").get("plans", []):
                        if w["status"] == "needs_thought":
                            mind_.on_event({"kind": "plan.needs_thought", "data": w})
                    for t in core.request("tasks").get("needs_plan", []):
                        mind_.on_event({"kind": "task.needs_plan", "data": {
                            "task": t["id"], "title": t["title"], "category": t.get("category"), "context": t.get("context"),
                            "playbooks": core.request("playbook", category=t.get("category") or "general").get("chain")}})
                    mind_.save()
            print("linuxai mind: connected to the core", flush=True)
            for ev in core.follow(since=mind_.cursor):
                pause = 1.0
                with lock:
                    mind_.on_event(ev)
            print("linuxai mind: the core went away; reconnecting", flush=True)
        except (OSError, ValueError) as e:
            print(f"linuxai mind: lost the core ({e}); reconnecting", flush=True)
        except Exception as e:  # noqa: BLE001 - a core error (CoreError) on a request: try again
            print(f"linuxai mind: {e}; reconnecting", flush=True)
        if not forever:
            return
        time.sleep(pause)
        pause = min(pause * 2, 60.0)


def load_env(config: Config) -> None:
    """Read KEY=value lines from the LinuxAI env file (where the API key is kept)."""
    path = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "linuxai" / "env"
    if path.exists():
        for line in path.read_text().splitlines():
            if "=" in line and not line.lstrip().startswith("#"):
                k, v = line.split("=", 1)
                os.environ.setdefault(k.strip(), v.strip())


def ensure_api_key() -> None:
    """First boot: ask for the API key once and keep it (readable only by this user)."""
    if os.environ.get("ANTHROPIC_API_KEY") or os.environ.get("ANTHROPIC_AUTH_TOKEN"):
        return
    import getpass
    import subprocess

    ui.out(ui.bold("LinuxAI needs an Anthropic API key to think.") +
           ui.dim(" (Get one at console.anthropic.com. It is stored only on this machine.)"))
    key = getpass.getpass("API key (Enter to skip; the machine still runs on its rules): ").strip()
    if not key:
        return
    path = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "linuxai" / "env"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.touch(mode=0o600)
    path.chmod(0o600)  # touch keeps an existing file's mode (review L4)
    path.write_text(f"ANTHROPIC_API_KEY={key}\n")
    os.environ["ANTHROPIC_API_KEY"] = key
    # The background AI runs as its own account (a system service), started once the key exists.
    subprocess.run(["sudo", "-n", "systemctl", "restart", "linuxai-mind.service"], capture_output=True)


USER_UNIT = """\
[Unit]
Description=Cortex observer (LinuxAI background senses)

[Service]
ExecStart={exe} observe
Restart=on-failure
RestartSec=30

[Install]
WantedBy=default.target
"""


def install_service() -> None:
    exe = shutil.which("cortex") or f"{sys.executable} -m linuxai"
    unit_dir = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "systemd" / "user"
    unit_dir.mkdir(parents=True, exist_ok=True)
    path = unit_dir / "cortex-observer.service"
    path.write_text(USER_UNIT.format(exe=exe))
    print(f"wrote {path}\nenable it with:  systemctl --user daemon-reload && "
          f"systemctl --user enable --now cortex-observer.service")


# $ per million tokens: (input, output, cache read). Cache writes: 1.25x input (5 minutes) or 2x (1 hour).
PRICES = {"claude-opus-5-5": (4.00, 20.00, 0.20), "claude-sonnet-5-5": (2.00, 10.00, 0.10), "claude-haiku-5-5": (0.10, 0.50, 0.01),
          "claude-fable-5-2": (8.00, 40.00, 0.20)}


def print_usage(config: Config) -> None:
    """`cortex usage`: what the AI's requests cost, per day and per role, from its ledger (usage.jsonl)."""
    import datetime
    import json as _json
    path = config.home / "usage.jsonl"
    if not path.exists():
        print("No usage recorded yet.")
        return
    days: dict = {}
    for line in path.read_text().splitlines():
        try:
            r = _json.loads(line)
        except ValueError:
            continue
        key = (datetime.date.fromtimestamp(r["ts"]).isoformat(), r.get("role", "?"), r.get("model", "?"))
        d = days.setdefault(key, {"requests": 0, "input": 0, "cache_read": 0, "cache_write": 0, "cache_write_1h": 0, "output": 0})
        d["requests"] += 1
        for k in ("input", "cache_read", "cache_write", "output"):
            d[k] += r.get(k, 0)
        d["cache_write_1h"] += r.get("cache_write_1h", r.get("cache_write", 0))  # older rows: assume 1-hour (upper bound)
    print(f"{'day':<11} {'role':<8} {'model':<18} {'reqs':>5} {'fresh in':>10} {'from cache':>11} {'to cache':>9} {'out':>8} {'cost':>8}  cached")
    for (day, role, model), d in sorted(days.items()):
        p_in, p_out, p_read = PRICES.get(model, (0, 0, 0))
        w1 = min(d["cache_write_1h"], d["cache_write"])
        cost = (d["input"] * p_in + w1 * p_in * 2 + (d["cache_write"] - w1) * p_in * 1.25 + d["cache_read"] * p_read
                + d["output"] * p_out) / 1e6
        total_in = d["input"] + d["cache_read"] + d["cache_write"]
        hit = d["cache_read"] / total_in if total_in else 0
        print(f"{day:<11} {role:<8} {model:<18} {d['requests']:>5} {d['input']:>10,} {d['cache_read']:>11,} {d['cache_write']:>9,} "
              f"{d['output']:>8,} {'$' + format(cost, '.2f'):>8}  {hit:.0%}")
    print("(cache writes are priced as the API reported them, 1-hour or 5-minute; rows recorded before that was logged "
          "count as 1-hour, an upper bound. 'cached' is the share of input read from the cache)")


def main(argv: list[str] | None = None) -> None:
    p = argparse.ArgumentParser(prog="cortex", description="An AI mind that runs your Linux machine.")
    p.add_argument("--version", action="version", version=__version__)
    p.add_argument("--mode", choices=["ask", "trusted", "auto"], help="how much runs without asking")
    p.add_argument("--model", help="Claude model id (default claude-opus-5-5)")
    p.add_argument("--effort", choices=["low", "medium", "high", "xhigh", "max"])
    p.add_argument("intent", nargs="*", help="do this one thing and exit (omit for the interactive shell)")
    args = p.parse_args(argv)
    if len(args.intent) == 2 and args.intent[0] == "document" and "." + args.intent[1].lower() in files.DOCUMENTS:
        sys.exit(files.read_stdin(args.intent[1]))  # before any settings or keys are read

    config = Config()
    for k in ("mode", "model", "effort"):
        if getattr(args, k):
            setattr(config, k, getattr(args, k))
    config.ensure()

    load_env(config)
    words = args.intent
    if words == ["session"]:
        ensure_api_key()
        repl(config)
    elif words == ["mind"]:
        mind(config)
    elif words == ["extract"]:
        from .mail import main as extract_main
        core = connect_core()
        if core:
            use_models(config, core, "reading_email")  # your choice, else LINUXAI_EXTRACT_MODEL, else thinking's
        elif os.environ.get("LINUXAI_EXTRACT_MODEL"):
            config.model = os.environ["LINUXAI_EXTRACT_MODEL"]
        sys.exit(extract_main(config.model))
    elif words == ["usage"]:
        print_usage(config)
    elif words == ["observe"]:
        from .observer import run
        run()
    elif words == ["look-watch"]:
        from .media import watch
        watch()
    elif words == ["converse"]:
        from .talk import converse
        converse(config)
    elif words == ["install-service"]:
        install_service()
    elif words == ["solutions"]:
        show_solutions(Memory(config))
    elif words == ["seen"] or words[:2] == ["seen", "clear"]:
        try:
            print(seen(config, words[1:]))
        except ValueError as e:
            sys.exit(str(e))
    elif words == ["log"]:
        show_log(Memory(config))
    elif words == ["export"]:
        m = Memory(config)
        print(json.dumps({"solutions": [dict(r) for r in m.list_solutions()],
                          "notes": [dict(r) for r in m.all_notes()]}, indent=2))
    elif words:
        from .agent import Agent
        memory = Memory(config)
        Agent(config, memory, Toolbox(config, memory)).turn(" ".join(words))
    else:
        repl(config)


if __name__ == "__main__":
    main()
