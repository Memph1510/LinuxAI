"""Files the AI works with directly: documents read as their data, labels kept on the file itself, export for sending.

- **Reading documents as data.** Word, Excel, PowerPoint and OpenDocument files are zipped XML, so their words, tables
  and slides are read straight out of them (no app, no screenshots); a PDF's text comes from poppler's `pdftotext`,
  and a scanned page's words from Tesseract, both on this machine.
- **Labels on the file.** What a file is and where it came from is written into the file's own extended attributes
  (`user.linuxai.*`), so the label moves with the file and there's no second copy or index to fall out of step.
  `made_by`, `why` and `at` say the AI wrote it; `about` and `tags` say what it is.
- **Export.** What LinuxAI makes stays in plain formats the AI can edit (Markdown, CSV). When it goes to someone who
  expects Office, `export` writes a Word file from Markdown or an Excel file from CSV, beside the original.

Standard library only. See docs/FILES.md.
"""
from __future__ import annotations

import csv
import datetime
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile
from collections.abc import Iterator
from functools import lru_cache
from pathlib import Path
from xml.etree import ElementTree as ET
from xml.parsers import expat

PREFIX = "user.linuxai."
LABELS = ("about", "tags", "made_by", "why", "at", "task", "source", "seen", "looked")
DOCUMENTS = {".docx", ".xlsx", ".pptx", ".odt", ".ods", ".odp", ".pdf"}
MAX_LABEL = 1000  # bytes per label: a label says what the file is, it isn't a copy of it

_W = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
_S = "{http://schemas.openxmlformats.org/spreadsheetml/2006/main}"
_A = "{http://schemas.openxmlformats.org/drawingml/2006/main}"
_R = "{http://schemas.openxmlformats.org/officeDocument/2006/relationships}"
_TEXT = "{urn:oasis:names:tc:opendocument:xmlns:text:1.0}"
_TABLE = "{urn:oasis:names:tc:opendocument:xmlns:table:1.0}"
_MAX_XML = 64 * 1024 * 1024  # one part of a document, unzipped: enough for any real file, not for a zip bomb
_MAX_DOC = 256 * 1024 * 1024  # all the parts of one document read together, unzipped


# -- labels ---------------------------------------------------------------------------------------------------------

def labels(path: str | Path) -> dict[str, str]:
    """The labels on a file ({} if none, or the file system doesn't keep them)."""
    out = {}
    try:
        names = os.listxattr(path)
    except OSError:
        return {}
    for n in names:
        if n.startswith(PREFIX):
            try:
                out[n[len(PREFIX):]] = os.getxattr(path, n).decode(errors="replace")
            except OSError:
                pass
    return out


def label(path: str | Path, **fields: str | None) -> str:
    """Set (or, with an empty value, remove) labels on a file. Returns "" or what went wrong."""
    for k, v in fields.items():
        if k not in LABELS:
            return f"unknown label {k!r} (labels: {', '.join(LABELS)})"
        name = PREFIX + k
        try:
            if v:
                data = str(v).encode()[:MAX_LABEL]
                os.setxattr(path, name, data)
            else:
                try:
                    os.removexattr(path, name)
                except OSError as e:
                    if e.errno not in (61, 95):  # ENODATA: wasn't there; EOPNOTSUPP: handled below
                        raise
        except OSError as e:
            if e.errno == 95:
                return "this file system doesn't keep labels on files"
            return f"couldn't label it: {e.strerror}"
    return ""


def mark_written(path: str | Path, why: str = "", task: str = "") -> None:
    """Label a file the AI just wrote: by the AI, when, and why. Best effort: a file system without labels is fine."""
    label(path, made_by="ai", at=time.strftime("%Y-%m-%dT%H:%M:%S%z"), why=why[:300] or None, task=task or None)


# -- finding --------------------------------------------------------------------------------------------------------

def _walk(roots: list[Path], limit: int) -> Iterator[Path]:
    seen = 0
    for root in roots:
        for dirpath, dirs, files in os.walk(root):
            dirs[:] = sorted(d for d in dirs if not d.startswith(".") and d not in ("node_modules", "__pycache__", "target"))
            for f in sorted(files):
                if f.startswith("."):
                    continue
                seen += 1
                if seen > limit:
                    return
                yield Path(dirpath) / f


def find(query: str, roots: list[Path], limit: int = 20, scan: int = 50_000) -> list[dict]:
    """Files whose name or labels hold every word of the query, labelled ones first, newest first."""
    words = [w for w in re.split(r"\s+", query.lower()) if w]
    hits = []
    for p in _walk(roots, scan):
        lab = labels(p)
        hay = (p.name + " " + " ".join(lab.get(k, "") for k in ("about", "tags", "source", "why", "seen"))).lower()
        if all(w in hay for w in words):
            try:
                mtime = p.stat().st_mtime
            except OSError:
                continue
            hits.append({"path": str(p), "modified": time.strftime("%Y-%m-%d %H:%M", time.localtime(mtime)),
                         **({"labels": lab} if lab else {}), "_k": (not lab, -mtime)})
    hits.sort(key=lambda h: h.pop("_k"))
    return hits[:limit]


# -- reading documents as data --------------------------------------------------------------------------------------

def _xml(z: zipfile.ZipFile, name: str) -> ET.Element | None:
    try:
        info = z.getinfo(name)
    except KeyError:
        return None
    if info.file_size > _MAX_XML:
        raise ValueError(f"{name} is {info.file_size // 1_000_000} MB unpacked, too large to read")
    # All the parts read from one document count together (many sheets just under the limit are still too much).
    used = getattr(z, "_linuxai_read", 0) + info.file_size
    if used > _MAX_DOC:
        raise ValueError(f"the document is over {_MAX_DOC // 1_000_000} MB unpacked, too large to read")
    z._linuxai_read = used  # type: ignore[attr-defined]
    data = z.read(name)  # zipfile stops at the size the archive gives, and a wrong one fails its check
    _no_entities(name, data)
    return ET.fromstring(data)


def _no_entities(name: str, data: bytes) -> None:
    """Refuse a part that declares a DTD or entities, in any encoding (expat reads UTF-16 too; a search for the bytes
    "<!DOCTYPE" doesn't: outside review, Dec 19). A document never needs them."""
    def refuse(*_: object) -> None:
        raise ValueError(f"{name} declares its own entities, which a document never needs")

    p = expat.ParserCreate()
    p.StartDoctypeDeclHandler = refuse
    p.EntityDeclHandler = refuse
    p.UnparsedEntityDeclHandler = refuse
    p.ExternalEntityRefHandler = refuse
    try:
        p.Parse(data, True)
    except expat.ExpatError as e:
        raise ValueError(f"{name} isn't well-formed XML ({e})") from None


def _docx(z: zipfile.ZipFile) -> str:
    body = _xml(z, "word/document.xml")
    if body is None:
        return ""
    out: list[str] = []
    # Walk the body's direct blocks so a table comes out as rows, not as loose paragraphs.
    root = body.find(_W + "body")
    marks = _list_marks(z, root) if root is not None else {}
    for block in (root if root is not None else []):
        if block.tag == _W + "p":
            out.append(_para(block, marks))
        elif block.tag == _W + "tbl":
            for row in block.iter(_W + "tr"):
                out.append("\t".join(" ".join(_para(p, marks) for p in cell.iter(_W + "p")).strip() for cell in row.iter(_W + "tc")))
            out.append("")
    return "\n".join(out).strip()


def _numeral(n: int, fmt: str) -> str:
    if fmt in ("lowerLetter", "upperLetter") and n > 0:
        s = chr(97 + (n - 1) % 26) * ((n - 1) // 26 + 1)  # Word counts a..z, aa, bb
        return s if fmt == "lowerLetter" else s.upper()
    if fmt in ("lowerRoman", "upperRoman") and 0 < n < 4000:
        s = ""
        for v, r in ((1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"),
                     (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")):
            s, n = s + r * (n // v), n % v
        return s if fmt == "lowerRoman" else s.upper()
    return f"{n:02d}" if fmt == "decimalZero" else str(n)


def _list_marks(z: zipfile.ZipFile, body: ET.Element) -> dict[int, str]:
    """What Word shows in front of each list paragraph ("1.", "2.1", "(b)", or "-" for a bullet), by paragraph. The
    numbers aren't in the text: they're counted from the document's numbering, set on the paragraph or its style."""
    def val(el: ET.Element | None, name: str) -> str | None:
        c = el.find(_W + name) if el is not None else None
        return c.get(_W + "val") if c is not None else None

    def num(s: str | None, default: int = 0) -> int:
        return int(s) if s and re.fullmatch(r"\d{1,6}", s) else default

    def level(lvl: ET.Element) -> tuple[int, str, str]:
        return num(val(lvl, "start"), 1), val(lvl, "numFmt") or "decimal", val(lvl, "lvlText") or ""

    lists, nums, styles = {}, {}, {}
    root = _xml(z, "word/numbering.xml")
    if root is not None:
        for a in root.findall(_W + "abstractNum"):
            lists[a.get(_W + "abstractNumId")] = {num(lv.get(_W + "ilvl")): level(lv) for lv in a.findall(_W + "lvl")}
        for n in root.findall(_W + "num"):
            over = {num(o.get(_W + "ilvl")): num(val(o, "startOverride"), 1) for o in n.findall(_W + "lvlOverride")
                    if o.find(_W + "startOverride") is not None}
            nums[n.get(_W + "numId")] = (val(n, "abstractNumId"), over)
    st = _xml(z, "word/styles.xml")
    for s in (st.findall(_W + "style") if st is not None else []):
        np = s.find(f"{_W}pPr/{_W}numPr")
        styles[s.get(_W + "styleId")] = (val(np, "numId"), val(np, "ilvl"), val(s, "basedOn"))

    counts: dict[tuple[str | None, int], int] = {}
    started: set[str] = set()
    marks: dict[int, str] = {}
    for p in body.iter(_W + "p"):
        np = p.find(f"{_W}pPr/{_W}numPr")
        nid, ilvl, style = val(np, "numId"), val(np, "ilvl"), val(p.find(_W + "pPr"), "pStyle")
        for _ in range(20):  # a style takes its numbering from the one it's based on
            if nid is not None or style not in styles:
                break
            nid, s_lvl, style = styles[style]
            ilvl = ilvl if ilvl is not None else s_lvl
        if nid == "0" or (nid is None and np is None):
            continue  # not in a list, or taken out of one
        lv = num(ilvl)
        aid, over = nums.get(nid, (None, {}))
        levels = lists.get(aid, {})
        if lv not in levels:
            marks[id(p)] = "-"
            continue
        if nid not in started:
            started.add(nid)
            for k, first in over.items():  # this list starts again instead of carrying on
                counts[aid, k] = first - 1
        counts[aid, lv] = counts.get((aid, lv), levels[lv][0] - 1) + 1
        for k in [k for k in counts if k[0] == aid and k[1] > lv]:
            del counts[k]
        _, fmt, text = levels[lv]
        if fmt == "none":
            continue
        if fmt != "bullet":
            for k in range(lv + 1):  # "%1.%2" takes the count of each level above too
                first, kind, _ = levels.get(k, (1, "decimal", ""))
                text = text.replace(f"%{k + 1}", _numeral(counts.get((aid, k), first), kind))
        marks[id(p)] = "  " * lv + ("-" if fmt == "bullet" else text or "-")
    return marks


def _shown(r: ET.Element) -> bool:
    """Text Word is told not to show is left out: the person who opens the document wouldn't see it either."""
    v = r.find(f"{_W}rPr/{_W}vanish")
    return v is None or v.get(_W + "val", "true") in ("0", "false", "off")


def _para(p: ET.Element, marks: dict[int, str]) -> str:
    style = p.find(f"{_W}pPr/{_W}pStyle")
    s = style.get(_W + "val", "") if style is not None else ""
    hidden = {id(t) for r in p.iter(_W + "r") if not _shown(r) for t in r.iter()}
    text = "".join(t.text or "" if t.tag == _W + "t" else "\t" if t.tag == _W + "tab" else "\n" if t.tag in (_W + "br", _W + "cr") else ""
                   for t in p.iter() if id(t) not in hidden)
    mark = marks.get(id(p), "")
    m = re.match(r"(?i)heading\s*(\d)", s) or re.match(r"(?i)title$", s)
    if m and text.strip():
        return "#" * (int(m.group(1)) if m.groups() else 1) + " " + (mark.strip() + " " if mark.strip(" -") else "") + text
    return f"{mark} {text}" if mark and text.strip() else text


def _col(ref: str) -> int:
    n = 0
    for ch in re.match(r"[A-Z]+", ref).group(0):
        n = n * 26 + ord(ch) - 64
    return n - 1


# Excel's built-in date and time formats (the numbers below 164 aren't spelled out in the file).
_DATE_FORMATS = {**dict.fromkeys((*range(14, 18), *range(27, 32), 36, *range(50, 55), 57, 58), "d"),
                 **dict.fromkeys((*range(18, 22), *range(32, 36), 45, 47, 55, 56), "t"), 22: "dt", 46: "e"}


def _date_kind(code: str) -> str:
    """What a custom number format shows: "d" a date, "t" a time, "dt" both, "e" elapsed hours, "" a plain number."""
    code = re.sub(r'"[^"]*"|\\.|[_*].', "", code.split(";")[0]).lower()
    if re.search(r"\[(h+|m+|s+)\]", code):
        return "e"
    code = re.sub(r"\[[^\]]*\]", "", code)  # colours, conditions and locales
    time_ = bool(re.search(r"[hs]", code))
    return ("d" if re.search(r"[yd]", code) or ("m" in code and not time_) else "") + ("t" if time_ else "")


def _date_styles(z: zipfile.ZipFile) -> list[str]:
    """For each cell style, what kind of date it shows, if any. Excel stores a date as a count of days; only the
    cell's format says it's a date."""
    root = _xml(z, "xl/styles.xml")
    if root is None:
        return []
    custom = {f.get("numFmtId"): _date_kind(f.get("formatCode", "")) for f in root.iter(_S + "numFmt")}
    xfs = root.find(_S + "cellXfs")
    ids = [x.get("numFmtId", "0") for x in (xfs if xfs is not None else [])]
    return [custom[i] if i in custom else _DATE_FORMATS.get(int(i), "") if i.isdigit() else "" for i in ids]


def _excel_date(raw: str, kind: str, from_1904: bool) -> str:
    """A day count as the date or time it stands for; the number itself when it can't be one."""
    try:
        secs = round(float(raw) * 86400)
    except (ValueError, OverflowError):
        return raw
    if secs < 0 or secs >= 2958466 * 86400:  # past the year 9999
        return raw
    clock = lambda h, m, s: f"{h:02d}:{m:02d}" + (f":{s:02d}" if s else "")
    days, rest = divmod(secs, 86400)
    if kind == "e":
        return clock(secs // 3600, secs // 60 % 60, secs % 60)
    if days == 0 and kind == "t":
        return clock(rest // 3600, rest // 60 % 60, rest % 60)
    # Excel's 1900 calendar has a February 29 that never was, so days after it are one ahead.
    base = datetime.date(1904, 1, 1) if from_1904 else datetime.date(1899, 12, 30 if days > 60 else 31)
    try:
        day = (base + datetime.timedelta(days=days)).isoformat()
    except OverflowError:
        return raw
    return f"{day} {clock(rest // 3600, rest // 60 % 60, rest % 60)}" if rest or "t" in kind else day


def _xlsx(z: zipfile.ZipFile) -> str:
    shared = []
    ss = _xml(z, "xl/sharedStrings.xml")
    if ss is not None:
        shared = ["".join(t.text or "" for t in si.iter(_S + "t")) for si in ss.iter(_S + "si")]
    wb = _xml(z, "xl/workbook.xml")
    rels = _xml(z, "xl/_rels/workbook.xml.rels")
    dates = _date_styles(z)
    pr = wb.find(_S + "workbookPr") if wb is not None else None
    from_1904 = pr is not None and pr.get("date1904", "0") in ("1", "true")
    targets = {r.get("Id"): r.get("Target") for r in (rels if rels is not None else [])}
    sheets = []
    for s in (wb.iter(_S + "sheet") if wb is not None else []):
        t = targets.get(s.get(_R + "id"), "")
        t = t.lstrip("/") if t.startswith("/") else "xl/" + t
        sheets.append((s.get("name", ""), t))
    out = []
    for name, part in sheets:
        root = _xml(z, part)
        if root is None:
            continue
        buf = io.StringIO()
        w = csv.writer(buf, lineterminator="\n")
        for row in root.iter(_S + "row"):
            cells: dict[int, str] = {}
            for i, c in enumerate(row.iter(_S + "c")):
                kind = c.get("t", "")
                v = c.find(_S + "v")
                if kind == "s" and v is not None and (v.text or "").isdigit() and int(v.text) < len(shared):
                    val = shared[int(v.text)]
                elif kind == "inlineStr":
                    val = "".join(t.text or "" for t in c.iter(_S + "t"))
                else:
                    val = v.text if v is not None and v.text is not None else ""
                    style = c.get("s", "0")
                    how = dates[int(style)] if style.isdigit() and int(style) < len(dates) else ""
                    if val and how and kind in ("", "n"):
                        val = _excel_date(val, how, from_1904)
                cells[_col(c.get("r")) if c.get("r") else i] = val
            if cells:
                w.writerow([cells.get(i, "") for i in range(max(cells) + 1)])
        out.append(f"## Sheet: {name}\n{buf.getvalue().rstrip()}")
    return "\n\n".join(out)


def _pptx(z: zipfile.ZipFile) -> str:
    def num(n: str) -> int:
        m = re.search(r"(\d+)\.xml$", n)
        return int(m.group(1)) if m else 0
    slides = sorted((n for n in z.namelist() if re.fullmatch(r"ppt/slides/slide\d+\.xml", n)), key=num)
    out = []
    for n in slides:
        root = _xml(z, n)
        paras = ["".join(t.text or "" for t in p.iter(_A + "t")) for p in root.iter(_A + "p")] if root is not None else []
        text = "\n".join(p for p in paras if p.strip())
        notes = _xml(z, f"ppt/notesSlides/notesSlide{num(n)}.xml")
        nt = ""
        if notes is not None:
            nt = "\n".join(t for t in ("".join(x.text or "" for x in p.iter(_A + "t")) for p in notes.iter(_A + "p")) if t.strip() and not t.strip().isdigit())
        out.append(f"## Slide {num(n)}\n{text}" + (f"\n\nNotes: {nt}" if nt else ""))
    return "\n\n".join(out)


def _odf(z: zipfile.ZipFile) -> str:
    root = _xml(z, "content.xml")
    if root is None:
        return ""
    in_tables = {id(x) for t in root.iter(_TABLE + "table") for x in t.iter() if x is not t}
    out = []
    for el in root.iter():
        if id(el) in in_tables:
            continue
        if el.tag in (_TEXT + "h", _TEXT + "p"):
            text = "".join(el.itertext())
            lvl = el.get(_TEXT + "outline-level")
            out.append(("#" * int(lvl) + " " if el.tag == _TEXT + "h" and lvl and lvl.isdigit() else "") + text)
        elif el.tag == _TABLE + "table":
            out.append(f"## Table: {el.get(_TABLE + 'name', '')}")
            for row in el.iter(_TABLE + "table-row"):
                out.append("\t".join("".join(c.itertext()) for c in row if c.tag == _TABLE + "table-cell"))
    return "\n".join(out).strip()


MAX_SCANNED_PAGES = 20  # pages of one PDF read as pictures; a few seconds each on a plain CPU
_SCAN_SECONDS = 120


def _picture_pages(p: Path) -> set[int]:
    """The pages mostly covered by one picture: a scan, perhaps with a fax header or a stamp as its only real text."""
    r = subprocess.run(["pdfimages", "-list", str(p)], capture_output=True, text=True, errors="replace", timeout=60, check=False)
    out = set()
    for row in r.stdout.splitlines()[2:]:
        f = row.split()
        try:
            page, w, h, xppi, yppi = int(f[0]), int(f[3]), int(f[4]), float(f[12]), float(f[13])
            if w / xppi * h / yppi > 40:  # square inches; a letter page is 93
                out.add(page)
        except (IndexError, ValueError, ZeroDivisionError):
            continue
    return out


def _read_page(p: Path, page: int, seconds: float) -> str:
    """One PDF page read as a picture, on this machine. Rows stay rows, so a table's columns line up."""
    until = time.monotonic() + seconds
    # The long side is fixed (about 230 dpi on a letter page), so a page that claims to be enormous stays small.
    pic = subprocess.run(["pdftoppm", "-f", str(page), "-l", str(page), "-gray", "-scale-to", "2550", str(p)],
                         capture_output=True, timeout=seconds, check=False)
    if pic.returncode != 0 or not pic.stdout:
        return ""
    r = subprocess.run(["tesseract", "stdin", "stdout", "-l", os.environ.get("LINUXAI_OCR_LANG") or "eng", "--psm", "6",
                        "-c", "preserve_interword_spaces=1"], input=pic.stdout, capture_output=True,
                       timeout=max(until - time.monotonic(), 0.1), check=False)
    return r.stdout.decode(errors="replace").replace("\f", "").strip() if r.returncode == 0 else ""


def _pdf(p: Path) -> str:
    if not shutil.which("pdftotext"):
        raise ValueError("reading PDFs needs poppler's pdftotext")
    r = subprocess.run(["pdftotext", "-layout", "-enc", "UTF-8", str(p), "-"], capture_output=True, text=True,
                       errors="replace", timeout=120, check=False)
    if r.returncode != 0:
        raise ValueError(f"pdftotext couldn't read it: {r.stderr.strip()[:200]}")
    pages = r.stdout.split("\f")
    if len(pages) > 1 and not pages[-1].strip():
        pages.pop()  # every page ends in a form feed
    words = [sum(c.isalnum() for c in t) for t in pages]
    pictures = _picture_pages(p) if any(0 < n < 200 for n in words) and shutil.which("pdfimages") else set()
    scans = [i for i, n in enumerate(words) if n == 0 or (n < 200 and i + 1 in pictures)]
    ready = shutil.which("pdftoppm") and shutil.which("tesseract")
    until = time.monotonic() + _SCAN_SECONDS
    unread = []
    for i in scans:
        left = until - time.monotonic()
        text = ""
        if ready and left > 0 and i < MAX_SCANNED_PAGES + scans[0]:
            try:
                text = _read_page(p, i + 1, left)
            except subprocess.TimeoutExpired:
                text = ""
        if text:
            note = f"[Page {i + 1} is a scan. Its words were read from the picture, so check numbers against the original.]"
            pages[i] = "\n".join(x for x in (pages[i].strip("\n"), note, text) if x.strip())
        else:
            unread.append(str(i + 1))
    if unread:
        why = "no words found in the picture" if ready else "this machine has no text reader for pictures (tesseract)"
        if ready and (len(scans) > MAX_SCANNED_PAGES or time.monotonic() > until):
            why = "blank, or past the limit on scanned pages"
        pages.append(f"[No text from page{'s' if len(unread) > 1 else ''} {', '.join(unread)}: {why}.]")
    return "\n\n".join(pages).strip()


@lru_cache(maxsize=8)
def _pdf_once(path: str, _changed: int, _size: int) -> str:
    return _pdf(Path(path))  # reading a long scan in parts doesn't read its pictures again


def read_document(path: str | Path) -> str:
    """A document's words and tables as text: headings as #, lists with their numbers or -, tables as tab- or
    comma-separated rows, dates as dates."""
    p = Path(path)
    ext = p.suffix.lower()
    if ext == ".pdf":
        st = p.stat()
        return _pdf_once(str(p.resolve()), st.st_mtime_ns, st.st_size)
    try:
        with zipfile.ZipFile(p) as z:
            return {".docx": _docx, ".xlsx": _xlsx, ".pptx": _pptx}.get(ext, _odf)(z)
    except zipfile.BadZipFile as e:
        raise ValueError(f"it isn't a valid {ext} file") from e


def read_stdin(ext: str) -> int:
    """`cortex document <ext>`: a document on stdin, its text on stdout. The mail organ reads attachments this way, as
    its own account and with none of its settings or keys in the environment."""
    ext = "." + ext.lower().lstrip(".")
    if ext not in DOCUMENTS:
        print(f"not a kind of document that can be read: {ext}", file=sys.stderr)
        return 2
    with tempfile.NamedTemporaryFile(suffix=ext) as f:
        shutil.copyfileobj(sys.stdin.buffer, f)
        f.flush()
        try:
            text = read_document(f.name)
        except (ValueError, OSError, KeyError, ET.ParseError, subprocess.TimeoutExpired) as e:
            print(f"couldn't read it: {e}", file=sys.stderr)
            return 1
    sys.stdout.buffer.write(text.encode(errors="replace"))
    return 0


# -- export ---------------------------------------------------------------------------------------------------------

def _esc(s: str) -> str:
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace('"', "&quot;")


def _runs(text: str) -> str:
    """Markdown **bold** and *italic* inside a line, as Word runs."""
    out = []
    for part in re.split(r"(\*\*[^*]+\*\*|\*[^*]+\*)", text):
        if not part:
            continue
        props = ""
        if part.startswith("**") and part.endswith("**") and len(part) > 4:
            part, props = part[2:-2], "<w:rPr><w:b/></w:rPr>"
        elif part.startswith("*") and part.endswith("*") and len(part) > 2:
            part, props = part[1:-1], "<w:rPr><w:i/></w:rPr>"
        out.append(f'<w:r>{props}<w:t xml:space="preserve">{_esc(part)}</w:t></w:r>')
    return "".join(out)


_DOCX_TYPES = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
               '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
               '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
               '<Default Extension="xml" ContentType="application/xml"/>'
               '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
               '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>'
               '</Types>')
_ROOT_RELS = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
              '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
              '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="{}"/>'
              '</Relationships>')
_DOC_RELS = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
             '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
             '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>'
             '</Relationships>')
_STYLES = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
           '<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
           '<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/>'
           '<w:pPr><w:spacing w:after="120"/></w:pPr><w:rPr><w:sz w:val="22"/></w:rPr></w:style>'
           + "".join(f'<w:style w:type="paragraph" w:styleId="Heading{i}"><w:name w:val="heading {i}"/><w:basedOn w:val="Normal"/>'
                     f'<w:next w:val="Normal"/><w:pPr><w:keepNext/><w:spacing w:before="240"/><w:outlineLvl w:val="{i - 1}"/></w:pPr>'
                     f'<w:rPr><w:b/><w:sz w:val="{36 - 4 * i}"/></w:rPr></w:style>' for i in range(1, 5))
           + '<w:style w:type="paragraph" w:styleId="ListBullet"><w:name w:val="List Bullet"/><w:basedOn w:val="Normal"/>'
           '<w:pPr><w:ind w:left="360" w:hanging="360"/></w:pPr></w:style>'
           '</w:styles>')


def markdown_to_docx(md: str) -> bytes:
    """A Word file from Markdown: headings, paragraphs, bullet and numbered lists, bold and italic, and tables."""
    paras = []
    lines = md.splitlines()
    i = 0
    while i < len(lines):
        line = lines[i].rstrip()
        if line.startswith("|") and i + 1 < len(lines) and re.fullmatch(r"\|?\s*:?-{3,}.*", lines[i + 1].strip()):
            rows = []
            while i < len(lines) and lines[i].strip().startswith("|"):
                if not re.fullmatch(r"\|?[\s:|-]+\|?", lines[i].strip()):
                    rows.append([c.strip() for c in lines[i].strip().strip("|").split("|")])
                i += 1
            cells = "".join("<w:tr>" + "".join(f"<w:tc><w:p>{_runs(('**' + c + '**') if r == 0 and c else c)}</w:p></w:tc>"
                                               for c in row) + "</w:tr>" for r, row in enumerate(rows))
            paras.append('<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="0" w:type="auto"/>'
                         '<w:tblBorders>' + "".join(f'<w:{b} w:val="single" w:sz="4" w:space="0" w:color="999999"/>'
                                                     for b in ("top", "left", "bottom", "right", "insideH", "insideV"))
                         + f'</w:tblBorders></w:tblPr>{cells}</w:tbl>')
            continue
        m = re.match(r"(#{1,4})\s+(.*)", line)
        if m:
            paras.append(f'<w:p><w:pPr><w:pStyle w:val="Heading{len(m.group(1))}"/></w:pPr>{_runs(m.group(2))}</w:p>')
        elif re.match(r"\s*[-*+]\s+", line):
            item = _runs("• " + re.sub(r"^\s*[-*+]\s+", "", line))
            paras.append(f'<w:p><w:pPr><w:pStyle w:val="ListBullet"/></w:pPr>{item}</w:p>')
        elif re.match(r"\s*\d+[.)]\s+", line):
            paras.append(f'<w:p><w:pPr><w:pStyle w:val="ListBullet"/></w:pPr>{_runs(line.strip())}</w:p>')
        elif line.strip():
            paras.append(f"<w:p>{_runs(line.strip())}</w:p>")
        else:
            pass  # blank lines separate paragraphs; Word spaces them by style
        i += 1
    doc = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
           '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>'
           + "".join(paras) + '<w:sectPr><w:pgSz w:w="12240" w:h="15840"/>'
           '<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>'
           '</w:sectPr></w:body></w:document>')
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", _DOCX_TYPES)
        z.writestr("_rels/.rels", _ROOT_RELS.format("word/document.xml"))
        z.writestr("word/_rels/document.xml.rels", _DOC_RELS)
        z.writestr("word/document.xml", doc)
        z.writestr("word/styles.xml", _STYLES)
    return buf.getvalue()


def _letters(i: int) -> str:
    s = ""
    i += 1
    while i:
        i, r = divmod(i - 1, 26)
        s = chr(65 + r) + s
    return s


_NUMBER = re.compile(r"-?(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?")


def csv_to_xlsx(text: str, sheet: str = "Sheet1") -> bytes:
    """An Excel file from CSV: numbers stay numbers (so sums work), everything else is text; the first row is bold."""
    rows = list(csv.reader(io.StringIO(text)))
    xml_rows = []
    for r, row in enumerate(rows, 1):
        cells = []
        for c, val in enumerate(row):
            ref = f"{_letters(c)}{r}"
            style = ' s="1"' if r == 1 else ""
            plain = val.strip()
            if re.fullmatch(r"-?\d{1,3}(,\d{3})+(\.\d+)?", plain):
                plain = plain.replace(",", "")  # 1,234.50
            leading_zero = re.match(r"-?0\d", plain)  # a ZIP code or an ID, not a number
            if r > 1 and _NUMBER.fullmatch(plain) and not leading_zero:
                cells.append(f'<c r="{ref}"{style}><v>{plain}</v></c>')
            elif val:
                cells.append(f'<c r="{ref}" t="inlineStr"{style}><is><t xml:space="preserve">{_esc(val)}</t></is></c>')
        xml_rows.append(f'<row r="{r}">{"".join(cells)}</row>')
    sheet_xml = ('<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                 '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
                 f'<sheetData>{"".join(xml_rows)}</sheetData></worksheet>')
    name = _esc(re.sub(r"[\[\]:*?/\\]", " ", sheet)[:31] or "Sheet1")
    files = {
        "[Content_Types].xml": '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
        '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
        '<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>'
        '</Types>',
        "_rels/.rels": _ROOT_RELS.format("xl/workbook.xml"),
        "xl/workbook.xml": '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" '
        'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
        f'<sheets><sheet name="{name}" sheetId="1" r:id="rId1"/></sheets></workbook>',
        "xl/_rels/workbook.xml.rels": '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>'
        '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>'
        '</Relationships>',
        "xl/styles.xml": '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
        '<fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="11"/><name val="Calibri"/></font></fonts>'
        '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
        '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
        '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
        '<cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>'
        '<xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/></cellXfs>'
        '</styleSheet>',
        "xl/worksheets/sheet1.xml": sheet_xml,
    }
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for n, data in files.items():
            z.writestr(n, data)
    return buf.getvalue()


EXPORTS = {(".md", ".docx"): lambda s, p: markdown_to_docx(s),
           (".markdown", ".docx"): lambda s, p: markdown_to_docx(s),
           (".txt", ".docx"): lambda s, p: markdown_to_docx(s),
           (".csv", ".xlsx"): lambda s, p: csv_to_xlsx(s, p.stem)}


def export(src: Path, to: str) -> tuple[Path, bytes]:
    """The exported file's path (beside the source, same name) and its bytes. Raises ValueError for a pair it can't do."""
    to = to if to.startswith(".") else "." + to
    fn = EXPORTS.get((src.suffix.lower(), to.lower()))
    if fn is None:
        pairs = ", ".join(f"{a} to {b}" for a, b in EXPORTS if a != ".markdown")
        raise ValueError(f"can't export {src.suffix or 'that'} to {to} (it does {pairs}; edit other formats with craft)")
    return src.with_suffix(to.lower()), fn(src.read_text(errors="replace"), src)
