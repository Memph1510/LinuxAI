"""The conversation, in the Workspace: the same AI you talk with in the terminal, shown beside your files.

`cortex converse` runs as you (a user service) and keeps one conversation: one Agent with your Toolbox, exactly as
`cortex session` builds it. The Workspace page reaches it through the browser organ, which forwards a short list of
requests to this service's socket. Only your own account can connect (the socket is yours alone, and each
connection's account is checked), so the AI's account can't talk to it, and nothing on the network can.

Requests are one line of JSON each, like the core's:
  say {text}            you said something. One turn runs at a time; while the AI is waiting on you, what you say
                        is your answer (to a question) or tells it what to do instead (at a step it asked about)
  history {since, wait} what's changed in the conversation since `since` (a revision number); with `wait`, hold the
                        answer up to that many seconds until something changes
  decide {id, action, text}  your answer to a step the AI asked about (run, skip, redirect, always) or to its
                        question (answer)
  stop {}               stop the turn that's running; anything it was waiting on is skipped
  files {query}         your files: the ones whose name or labels match, or with no query the newest
  open {path}           one of your files as data: a document's words, a recording's tracks and transcript, a photo's
                        description, labels, and a small picture
  artifact {id, version}  something the AI made for you (a page, a drawing, a write-up): one version, to show

The conversation is a list of entries, each with an id and the revision it last changed at:
  human  what you said            ai  the AI's words
  work   what it did (commands, reads, results), shown folded
  confirm  a step waiting for your yes: {kind, summary, editable, prefix, decided}
  question  a question for you: {options, answered}
  artifact  something it made for you to look at, beside the conversation: {artifact: {id, title, kind, version}}
"""

from __future__ import annotations

import base64
import contextlib
import ctypes
import json
import os
import re
import socket
import socketserver
import struct
import threading
import time
from pathlib import Path

from . import artifacts, files, media, ui

ANSI = re.compile(r"\x1b\[[0-9;]*m")
MAX_ENTRIES = 400              # the conversation shown; the Agent keeps its own history
MAX_WORK = 20_000              # characters of one stretch of work kept for the page (the rest is in the log)
MAX_OPEN_TEXT = 200_000        # characters of a file's text sent to the page
OPS = ("say", "history", "decide", "stop", "files", "open", "artifact")


def socket_path() -> str:
    run = os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}"
    return os.environ.get("LINUXAI_TALK_SOCKET") or os.path.join(run, "linuxai-talk.sock")


class Stopped(KeyboardInterrupt):
    """Raised in the turn's thread when you press Stop (the Agent treats it like Ctrl-C)."""


class Conversation:
    """The conversation as the Workspace shows it, and the ui backend the Agent and Toolbox talk through."""

    def __init__(self):
        self.entries: list[dict] = []
        self.rev = 0
        self.next_id = 0
        self.cond = threading.Condition()
        self.waiting: dict[int, dict] = {}   # entry id -> {"answer": ...} once decided
        self.inbox: list[str] = []
        self.busy = False
        self.turn_thread: threading.Thread | None = None

    # -- entries ----------------------------------------------------------------------------------------------------
    def _touch(self, e: dict) -> dict:
        self.rev += 1
        e["rev"] = self.rev
        self.cond.notify_all()
        return e

    def _add(self, role: str, text: str = "", **extra) -> dict:
        self.next_id += 1
        e = {"id": self.next_id, "role": role, "text": text, "at": time.time(), **extra}
        self.entries.append(e)
        if len(self.entries) > MAX_ENTRIES:
            del self.entries[: len(self.entries) - MAX_ENTRIES]
        return self._touch(e)

    def _last(self, role: str) -> dict | None:
        e = self.entries[-1] if self.entries else None
        return e if e and e["role"] == role else None

    # -- the ui backend ---------------------------------------------------------------------------------------------
    def out(self, text: str, end: str = "\n") -> None:
        chunk = ANSI.sub("", text) + end
        with self.cond:
            e = self._last("work")
            if e is None:
                if not chunk.strip():
                    return
                e = self._add("work", chunk.lstrip("\n"))
            else:
                e["text"] = (e["text"] + chunk)[-MAX_WORK:]
                self._touch(e)

    def say(self, text: str) -> None:
        with self.cond:
            e = self._last("ai")
            if e is None:
                if not text.strip():
                    return
                self._add("ai", text.lstrip("\n"))
            else:
                e["text"] += text
                self._touch(e)

    def _wait_for(self, e: dict) -> dict:
        """Block the turn until you decide (or press Stop)."""
        with self.cond:
            self.waiting[e["id"]] = {}
            self._touch(e)
            try:
                while not self.waiting[e["id"]]:
                    self.cond.wait(1)
                return self.waiting[e["id"]]
            finally:
                self.waiting.pop(e["id"], None)

    def confirm(self, kind: str, summary: str = "", editable: str | None = None, prefix: str = "") -> ui.Decision:
        with self.cond:
            if not summary:
                # The step was just shown as work (the command, the diff): that's what you're deciding on.
                w = self._last("work")
                summary = "\n".join(w["text"].strip().splitlines()[-40:]) if w else ""
            e = self._add("confirm", summary, kind=kind, editable=editable, prefix=prefix, decided="")
        got = self._wait_for(e)
        action, text = got.get("action", "skip"), got.get("text", "")
        with self.cond:
            e["decided"] = {"run": "ran", "always": "ran", "redirect": "told it what to do instead"}.get(action, "skipped")
            if text and action in ("skip", "redirect"):
                e["decided"] += f": {text}"
            self._touch(e)
        if action == "always" and prefix:
            return ui.Decision("run", always=prefix)
        if action == "run":
            return ui.Decision("run", text if editable is not None and text.strip() else "")
        if action == "redirect" and text.strip():
            return ui.Decision("redirect", text)
        return ui.Decision("skip", text)

    def question(self, question: str, options: list[str]) -> str:
        with self.cond:
            e = self._add("question", question, options=list(options), answered="")
        got = self._wait_for(e)
        ans = got.get("text", "").strip()
        if ans.isdigit() and 1 <= int(ans) <= len(options):
            ans = options[int(ans) - 1]
        with self.cond:
            e["answered"] = ans or "(no answer)"
            self._touch(e)
        return ans

    def artifact(self, info: dict) -> None:
        """The AI made (or changed) an artifact: a card in the conversation; the page opens it beside the chat."""
        keep = {k: info.get(k) for k in ("id", "title", "kind", "version", "note")}
        with self.cond:
            self._add("artifact", str(info.get("title", "")), artifact=keep)

    def ask(self, prompt: str) -> str:
        return self.question(ANSI.sub("", prompt).strip().rstrip(">:").strip() or "Your answer?", [])

    # -- requests from the Workspace --------------------------------------------------------------------------------
    def history(self, since: int = 0, wait: float = 0) -> dict:
        deadline = time.monotonic() + max(0.0, min(float(wait or 0), 10.0))
        with self.cond:
            while self.rev <= since and time.monotonic() < deadline:
                self.cond.wait(deadline - time.monotonic())
            changed = [e for e in self.entries if e["rev"] > since]
            if since > self.rev:  # the service restarted: everything is new
                changed = list(self.entries)
            return {"ok": True, "rev": self.rev, "busy": self.busy, "entries": changed,
                    "first": self.entries[0]["id"] if self.entries else 0}

    def decide(self, eid: int, action: str, text: str = "") -> dict:
        with self.cond:
            if eid not in self.waiting or self.waiting[eid]:
                return {"ok": False, "error": "nothing is waiting on that"}
            e = next((x for x in self.entries if x["id"] == eid), None)
            if e is None:
                return {"ok": False, "error": "nothing is waiting on that"}
            if e["role"] == "question":
                self.waiting[eid] = {"action": "answer", "text": text}
            elif action in ("run", "skip", "redirect", "always"):
                self.waiting[eid] = {"action": action, "text": text}
            else:
                return {"ok": False, "error": f"unknown decision {action!r}"}
            self.cond.notify_all()
        return {"ok": True}

    def _open_wait(self) -> dict | None:
        return next((e for e in reversed(self.entries) if e["id"] in self.waiting and not self.waiting[e["id"]]), None)

    def hear(self, text: str) -> dict:
        """You said something: an answer to what's waiting on you, or the next thing to do."""
        text = text.strip()
        if not text:
            return {"ok": False, "error": "say something"}
        with self.cond:
            self._add("human", text)
            w = self._open_wait()
            if w is not None:
                self.waiting[w["id"]] = {"action": "answer" if w["role"] == "question" else "redirect", "text": text}
                self.cond.notify_all()
                return {"ok": True, "answered": w["id"]}
            self.inbox.append(text)
            self.cond.notify_all()
        return {"ok": True, "queued": True}

    def stop(self) -> dict:
        with self.cond:
            self.inbox.clear()
            for e in self.entries:
                if e["id"] in self.waiting and not self.waiting[e["id"]]:
                    self.waiting[e["id"]] = {"action": "skip", "text": "stopped"}
                    e["decided" if e["role"] == "confirm" else "answered"] = "stopped"
                    self._touch(e)
            t = self.turn_thread if self.busy else None
            self.cond.notify_all()
        if t is not None and t.ident:
            # Like Ctrl-C in the terminal: the Agent stops at its next step and says so.
            ctypes.pythonapi.PyThreadState_SetAsyncExc(ctypes.c_ulong(t.ident), ctypes.py_object(Stopped))
        return {"ok": True, "stopped": t is not None}

    # -- the turns --------------------------------------------------------------------------------------------------
    def run(self, agent, before_turn=None) -> None:
        """Take what you say, one turn at a time (in this thread, for good)."""
        self.turn_thread = threading.current_thread()
        while True:
            try:
                self._one_turn(agent, before_turn)
            except Stopped:
                # Stop pressed just as a turn ended: nothing to stop, but the conversation goes on.
                with self.cond:
                    self.busy = False
                    self._touch({"rev": 0})

    def _one_turn(self, agent, before_turn) -> None:
        with self.cond:
            while not self.inbox:
                self.cond.wait()
            text = self.inbox.pop(0)
            self.busy = True
            self._touch({"rev": 0})
        try:
            if before_turn:
                before_turn()
            agent.turn(text)
        except Stopped:
            self.out("■ stopped. Tell me what to do next.")
        except Exception as e:  # noqa: BLE001 - one bad turn mustn't end the conversation
            self.out(f"✗ {e}")
        finally:
            with self.cond:
                self.busy = False
                self._touch({"rev": 0})


# -- your files, as data ----------------------------------------------------------------------------------------------

def _home() -> Path:
    return Path(os.environ.get("HOME") or Path.home())


def _roots() -> list[Path]:
    env = os.environ.get("LINUXAI_FILES_ROOTS")
    roots = [Path(p).expanduser() for p in env.split(":")] if env else [_home()]
    return [r for r in roots if r.is_dir()]


def list_files(query: str = "", limit: int = 60) -> dict:
    query = (query or "").strip()
    if query:
        return {"ok": True, "files": files.find(query, _roots(), limit=limit, scan=20_000)}
    found = []
    for p in files._walk(_roots(), 20_000):
        try:
            found.append((p.stat().st_mtime, p))
        except OSError:
            continue
    found.sort(reverse=True)
    out = []
    for mtime, p in found[:limit]:
        lab = files.labels(p)
        out.append({"path": str(p), "modified": time.strftime("%Y-%m-%d %H:%M", time.localtime(mtime)),
                    **({"labels": lab} if lab else {})})
    return {"ok": True, "files": out}


def open_file(path: str) -> dict:
    """One of your files as data for the documents view. Only under your home folder."""
    p = Path(path).expanduser()
    try:
        p = p.resolve(strict=True)
    except OSError:
        return {"ok": False, "error": "no such file"}
    if not p.is_relative_to(_home().resolve()) or not p.is_file():
        return {"ok": False, "error": "only your own files, in your home folder"}
    r: dict = {"ok": True, "path": str(p), "name": p.name, "labels": files.labels(p), "size": p.stat().st_size}
    art = artifacts.which(p)
    if art:
        r["artifact"] = {"id": art[0], "version": art[1]}
    k = media.kind(p)
    ext = p.suffix.lower()
    try:
        if ext in files.DOCUMENTS:
            r["kind"], r["text"] = "document", files.read_document(p)[:MAX_OPEN_TEXT]
        elif k == "photo":
            r["kind"] = "photo"
            with contextlib.suppress(Exception):
                r["picture"] = base64.b64encode(media._photo_jpeg(p)).decode()
        elif k in ("video", "audio"):
            info = media.probe(p)
            r["kind"], r["tracks"] = k, media.describe_tracks(info)
            r["transcript"] = media.timed_text(media.read_transcript(p, info))[:MAX_OPEN_TEXT]
            if k == "video":
                with contextlib.suppress(Exception):
                    shot = media.frames(p, 1, info.get("duration"))
                    if shot:
                        r["picture"] = base64.b64encode(shot[0]).decode()
        elif p.stat().st_size <= 2 * 1024 * 1024:
            data = p.read_bytes()
            if b"\0" in data[:8192]:
                r["kind"] = "other"
            else:
                r["kind"], r["text"] = "text", data.decode(errors="replace")[:MAX_OPEN_TEXT]
        else:
            r["kind"] = "other"
    except (OSError, ValueError, RuntimeError) as e:
        r["kind"], r["error"] = r.get("kind", "other"), str(e)
    return r


def open_artifact(aid: str, version=None) -> dict:
    """One version of an artifact, for the Workspace to show (in its locked box)."""
    try:
        r = artifacts.read(aid, int(version) if version not in (None, "") else None)
    except (artifacts.ArtifactError, OSError) as e:
        return {"ok": False, "error": str(e)}
    return {"ok": True, **r}


# -- the socket -----------------------------------------------------------------------------------------------------

def _peer_uid(conn: socket.socket) -> int:
    creds = conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
    return struct.unpack("3i", creds)[1]


def handle(convo: Conversation, req: dict) -> dict:
    op = req.get("op")
    try:
        if op == "say":
            return convo.hear(str(req.get("text", "")))
        if op == "history":
            return convo.history(int(req.get("since") or 0), float(req.get("wait") or 0))
        if op == "decide":
            return convo.decide(int(req.get("id") or 0), str(req.get("action", "")), str(req.get("text", "")))
        if op == "stop":
            return convo.stop()
        if op == "files":
            return list_files(str(req.get("query", "")))
        if op == "open":
            return open_file(str(req.get("path", "")))
        if op == "artifact":
            return open_artifact(str(req.get("id", "")), req.get("version"))
    except (TypeError, ValueError) as e:
        return {"ok": False, "error": str(e)}
    return {"ok": False, "error": f"unknown request {op!r} (requests: {', '.join(OPS)})"}


def serve(convo: Conversation, path: str) -> socketserver.UnixStreamServer:
    me = os.getuid()

    class Handler(socketserver.StreamRequestHandler):
        def handle(self):
            if _peer_uid(self.connection) != me:
                return  # only you
            line = self.rfile.readline(1 << 20)
            try:
                req = json.loads(line or b"{}")
            except ValueError:
                req = {}
            out = handle(convo, req if isinstance(req, dict) else {})
            self.wfile.write((json.dumps(out) + "\n").encode())

    with contextlib.suppress(FileNotFoundError):
        os.unlink(path)
    old = os.umask(0o077)
    try:
        server = socketserver.ThreadingUnixStreamServer(path, Handler)
    finally:
        os.umask(old)
    os.chmod(path, 0o600)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def converse(config) -> None:
    """`cortex converse`: the conversation service behind the Workspace."""
    from .agent import Agent
    from .cli import connect_core, decider, load_env, shared_browser, shared_screen, use_models
    from .memory import Memory
    from .tools import Toolbox

    convo = Conversation()
    ui.set_backend(convo)
    memory = Memory(config)
    core = connect_core()
    use_models(config, core, "thinking")
    toolbox = Toolbox(config, memory, asker=convo.question, core=core, browser=shared_browser(core),
                      screen=shared_screen(core))
    toolbox.decider = decider(core) if core else None
    agent = Agent(config, memory, toolbox)

    def before_turn():
        # The key may have been saved (in the terminal, on first boot) after this service started.
        if not (os.environ.get("ANTHROPIC_API_KEY") or os.environ.get("ANTHROPIC_AUTH_TOKEN")):
            load_env(config)
            if os.environ.get("ANTHROPIC_API_KEY") or os.environ.get("ANTHROPIC_AUTH_TOKEN"):
                import anthropic
                agent.client = anthropic.Anthropic()

    serve(convo, socket_path())
    convo.run(agent, before_turn)
