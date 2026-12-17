"""Artifacts: pages, pictures and notes the AI makes for you in the conversation, kept with every version.

When the AI builds something for you to look at or use (a page, a small app, a chart, a drawing, a write-up), it
makes an artifact. It shows up in the conversation as a card and opens beside it; each change is a new version, and
the old ones stay. They're ordinary files in your home folder, one folder each:

  ~/Artifacts/<name>/v1.html, v2.html, …     the versions (.html, .svg or .md)
  ~/Artifacts/<name>/artifact.json           its title, kind and the note on each version

Every version is labelled as made by the AI (docs/FILES.md). Nothing here overwrites a file: an update writes the next
version beside the last. The Workspace shows a page or a drawing in a locked box (no network, no line to the OS, no
reach into your other files): docs/ARTIFACTS.md.
"""

from __future__ import annotations

import json
import os
import re
import time
from pathlib import Path

from . import files

KINDS = {"html": ".html", "svg": ".svg", "markdown": ".md"}
MAX_BYTES = 2 * 1024 * 1024     # one version; a page this big is better as a file the AI writes
MAX_TITLE = 120
_ID = re.compile(r"^[a-z0-9][a-z0-9-]{0,63}$")


class ArtifactError(ValueError):
    pass


def root() -> Path:
    env = os.environ.get("LINUXAI_ARTIFACTS_DIR")
    return Path(env).expanduser() if env else Path(os.environ.get("HOME") or Path.home()) / "Artifacts"


def _slug(title: str) -> str:
    s = re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-")[:48].strip("-")
    return s or "artifact"


def _folder(aid: str) -> Path:
    if not isinstance(aid, str) or not _ID.match(aid):
        raise ArtifactError(f"no artifact {aid!r}")
    p = root() / aid
    if not (p / "artifact.json").is_file():
        raise ArtifactError(f"no artifact {aid!r}")
    return p


def _meta(folder: Path) -> dict:
    try:
        m = json.loads((folder / "artifact.json").read_text())
    except (OSError, ValueError) as e:
        raise ArtifactError(f"artifact {folder.name!r} can't be read: {e}") from e
    if not isinstance(m, dict) or m.get("kind") not in KINDS or not isinstance(m.get("versions"), list):
        raise ArtifactError(f"artifact {folder.name!r} isn't in order")
    return m


def _check(content: str) -> str:
    if not isinstance(content, str) or not content.strip():
        raise ArtifactError("content must be the artifact itself (a whole page, drawing or note)")
    if len(content.encode()) > MAX_BYTES:
        raise ArtifactError(f"too big for an artifact ({len(content.encode()):,} bytes; the limit is {MAX_BYTES:,})")
    return content


def _write(folder: Path, meta: dict, n: int, content: str, note: str, why: str) -> dict:
    path = folder / f"v{n}{KINDS[meta['kind']]}"
    # A new file each time (never over one): if it's somehow there already, that's a mistake, not something to replace.
    with open(path, "x", encoding="utf-8") as f:
        f.write(content)
    files.mark_written(path, why=why or f"artifact: {meta['title']}")
    files.label(path, about=(meta["title"] + (f" (version {n})" if n > 1 else ""))[:200])
    meta["versions"].append({"n": n, "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "note": note[:300]})
    tmp = folder / "artifact.json.new"
    tmp.write_text(json.dumps(meta, indent=1))
    os.replace(tmp, folder / "artifact.json")
    return summary(folder.name, meta)


def summary(aid: str, meta: dict) -> dict:
    last = meta["versions"][-1] if meta["versions"] else {"n": 0, "note": ""}
    return {"id": aid, "title": meta["title"], "kind": meta["kind"], "version": last["n"],
            "versions": len(meta["versions"]), "note": last.get("note", ""),
            "path": str(root() / aid / f"v{last['n']}{KINDS[meta['kind']]}")}


def make(title: str, kind: str, content: str, note: str = "", why: str = "") -> dict:
    """A new artifact (version 1)."""
    title = " ".join(str(title or "").split())[:MAX_TITLE]
    if not title:
        raise ArtifactError("give the artifact a title")
    if kind not in KINDS:
        raise ArtifactError(f"kind must be one of: {', '.join(KINDS)}")
    _check(content)
    base = root()
    base.mkdir(parents=True, exist_ok=True)
    slug, n = _slug(title), 1
    while True:
        aid = slug if n == 1 else f"{slug[:60]}-{n}"
        try:
            (base / aid).mkdir()
            break
        except FileExistsError:
            n += 1
    meta = {"title": title, "kind": kind, "made": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "versions": []}
    return _write(base / aid, meta, 1, content, note, why)


def update(aid: str, content: str, note: str = "", why: str = "", title: str = "") -> dict:
    """The next version of an artifact. The earlier versions stay as they are."""
    folder = _folder(aid)
    meta = _meta(folder)
    _check(content)
    if title and title.strip():
        meta["title"] = " ".join(title.split())[:MAX_TITLE]
    n = max((int(v.get("n", 0)) for v in meta["versions"]), default=0) + 1
    return _write(folder, meta, n, content, note, why)


def read(aid: str, version: int | None = None) -> dict:
    """One version (the newest without `version`): its summary and its content."""
    folder = _folder(aid)
    meta = _meta(folder)
    ns = [int(v.get("n", 0)) for v in meta["versions"]]
    if not ns:
        raise ArtifactError(f"artifact {aid!r} has no versions")
    n = int(version) if version else max(ns)
    if n not in ns:
        raise ArtifactError(f"artifact {aid!r} has no version {n} (it has {', '.join(map(str, ns))})")
    path = folder / f"v{n}{KINDS[meta['kind']]}"
    real = path.resolve()
    if not real.is_relative_to(folder.resolve()) or not real.is_file():
        raise ArtifactError(f"version {n} of {aid!r} is missing")
    out = summary(aid, meta)
    out.update(version=n, path=str(path), content=real.read_text(encoding="utf-8", errors="replace")[:MAX_BYTES],
               notes=[{"n": v.get("n"), "at": v.get("at", ""), "note": v.get("note", "")} for v in meta["versions"]])
    return out


def listing(limit: int = 50) -> list[dict]:
    """Your artifacts, the most recently changed first."""
    base = root()
    if not base.is_dir():
        return []
    found = []
    for d in base.iterdir():
        if not _ID.match(d.name) or not (d / "artifact.json").is_file():
            continue
        try:
            found.append(((d / "artifact.json").stat().st_mtime, summary(d.name, _meta(d))))
        except (OSError, ArtifactError):
            continue
    found.sort(key=lambda x: x[0], reverse=True)
    return [s for _, s in found[:limit]]


def which(path: str | Path) -> tuple[str, int] | None:
    """If a file is one of the artifacts' versions: (its id, the version)."""
    try:
        p = Path(path).expanduser().resolve()
        rel = p.relative_to(root().resolve())
    except (OSError, ValueError):
        return None
    m = re.fullmatch(r"v(\d+)\.(html|svg|md)", rel.name) if len(rel.parts) == 2 else None
    if not m or not _ID.match(rel.parts[0]):
        return None
    return rel.parts[0], int(m.group(1))
