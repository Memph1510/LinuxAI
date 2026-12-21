"""Files as data: documents read as text, labels on the file itself, export for sending, the change list."""

from __future__ import annotations

import io
import os
import shutil
import time
import zipfile

import pytest

from linuxai import files
from linuxai.config import Config
from linuxai.memory import Memory
from linuxai.tools import Toolbox


def _xattrs_work(d) -> bool:
    p = d / ".probe"
    p.write_text("x")
    try:
        os.setxattr(p, "user.probe", b"1")
        return True
    except OSError:
        return False
    finally:
        p.unlink()


@pytest.fixture()
def env(tmp_path, monkeypatch):
    monkeypatch.setenv("LINUXAI_HOME", str(tmp_path / "home"))
    cfg = Config()
    cfg.mode = "auto"
    tb = Toolbox(cfg, Memory(cfg), asker=lambda q, o: "no")
    tb.cwd = str(tmp_path)
    return tb, tmp_path


MD = """# Rate review

Load from **Campbell NY** to *Lakeland FL*.

- Pickup Dec 11, 10:00
- Delivery Dec 14, 05:00

| Item | Amount |
|---|---|
| Line haul | 5,400 |
| Fuel | 0 |
"""


def test_a_word_file_made_from_markdown_reads_back_as_the_same_words(tmp_path):
    p = tmp_path / "rate.docx"
    p.write_bytes(files.markdown_to_docx(MD))
    with zipfile.ZipFile(p) as z:
        assert z.testzip() is None and "word/document.xml" in z.namelist()
    text = files.read_document(p)
    assert text.splitlines()[0] == "# Rate review"
    assert "Load from Campbell NY to Lakeland FL." in text
    assert "- • Pickup Dec 11, 10:00" in text or "• Pickup Dec 11, 10:00" in text
    assert "Line haul\t5,400" in text and "Item\tAmount" in text


def test_an_excel_file_made_from_csv_keeps_numbers_as_numbers_and_ids_as_text(tmp_path):
    p = tmp_path / "loads.xlsx"
    p.write_bytes(files.csv_to_xlsx('Load,Miles,Pay,ZIP\nWEL 1,"1,212",5400.50,01234\n', "loads"))
    with zipfile.ZipFile(p) as z:
        sheet = z.read("xl/worksheets/sheet1.xml").decode()
    assert "<v>1212</v>" in sheet and "<v>5400.50</v>" in sheet  # numbers a sum can use
    assert "01234" in sheet and "<v>01234</v>" not in sheet  # a ZIP code stays text
    assert files.read_document(p) == "## Sheet: loads\nLoad,Miles,Pay,ZIP\nWEL 1,1212,5400.50,01234"


def test_slides_and_their_notes_read_in_order(tmp_path):
    a = 'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"'
    slide = lambda t: f'<p:sld xmlns:p="x" {a}><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:sld>'
    p = tmp_path / "deck.pptx"
    with zipfile.ZipFile(p, "w") as z:
        z.writestr("ppt/slides/slide10.xml", slide("Last"))
        z.writestr("ppt/slides/slide2.xml", slide("Second"))
        z.writestr("ppt/slides/slide1.xml", slide("First"))
        z.writestr("ppt/notesSlides/notesSlide1.xml", f'<n {a}><a:p><a:r><a:t>Say hello</a:t></a:r></a:p></n>')
    assert files.read_document(p) == "## Slide 1\nFirst\n\nNotes: Say hello\n\n## Slide 2\nSecond\n\n## Slide 10\nLast"


def test_an_opendocument_file_reads_headings_and_tables(tmp_path):
    t, tb = "urn:oasis:names:tc:opendocument:xmlns:text:1.0", "urn:oasis:names:tc:opendocument:xmlns:table:1.0"
    xml = (f'<d xmlns:text="{t}" xmlns:table="{tb}"><text:h text:outline-level="2">Plan</text:h><text:p>Hello</text:p>'
           '<table:table table:name="T"><table:table-row><table:table-cell><text:p>a</text:p></table:table-cell>'
           '<table:table-cell><text:p>b</text:p></table:table-cell></table:table-row></table:table></d>')
    p = tmp_path / "plan.odt"
    with zipfile.ZipFile(p, "w") as z:
        z.writestr("content.xml", xml)
    assert files.read_document(p) == "## Plan\nHello\n## Table: T\na\tb"


def test_a_document_that_declares_entities_is_refused(tmp_path):
    p = tmp_path / "bomb.docx"
    with zipfile.ZipFile(p, "w") as z:
        z.writestr("word/document.xml", '<!DOCTYPE d [<!ENTITY a "aaaa">]><d>&a;</d>')
    with pytest.raises(ValueError, match="entities"):
        files.read_document(p)
    # The same in UTF-16, which a search for the bytes "<!DOCTYPE" doesn't see (outside review, Dec 19).
    p16 = tmp_path / "bomb16.docx"
    with zipfile.ZipFile(p16, "w") as z:
        z.writestr("word/document.xml", '<?xml version="1.0" encoding="UTF-16"?><!DOCTYPE d [<!ENTITY a "aaaa">]><d>&a;</d>'
                   .encode("utf-16"))
    with pytest.raises(ValueError, match="entities"):
        files.read_document(p16)
    (tmp_path / "not.docx").write_text("plain text")
    with pytest.raises(ValueError, match="valid"):
        files.read_document(tmp_path / "not.docx")


@pytest.mark.skipif(not shutil.which("pdftotext"), reason="needs poppler")
def test_a_pdf_reads_as_text(tmp_path):
    pdf = (b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj 2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj "
           b"3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 100]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>endobj "
           b"4 0 obj<</Length 44>>stream\nBT /F1 12 Tf 20 50 Td (Rate 5400) Tj ET\nendstream endobj "
           b"5 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj trailer<</Root 1 0 R>>\n%%EOF")
    (tmp_path / "r.pdf").write_bytes(pdf)
    assert "Rate 5400" in files.read_document(tmp_path / "r.pdf")


def test_labels_live_on_the_file_and_find_puts_labelled_files_first(tmp_path):
    if not _xattrs_work(tmp_path):
        pytest.skip("this file system doesn't keep labels")
    (tmp_path / "a").mkdir()
    old = tmp_path / "a" / "wel-rate.pdf"
    old.write_text("x")
    other = tmp_path / "scan0042.pdf"
    other.write_text("y")
    os.utime(old, (time.time() - 3600, time.time() - 3600))
    assert files.label(other, about="WEL rate confirmation, Campbell NY to Lakeland", source="Pro Globe") == ""
    assert files.labels(other) == {"about": "WEL rate confirmation, Campbell NY to Lakeland", "source": "Pro Globe"}
    hits = files.find("wel rate", [tmp_path])
    assert [h["path"] for h in hits] == [str(other), str(old)]  # the label found the scan; labelled first
    assert files.label(other, about="") == "" and "about" not in files.labels(other)
    assert "unknown label" in files.label(other, owner="me")
    assert files.labels(tmp_path / "missing") == {}


def test_what_the_ai_writes_is_labelled_and_read_back_with_its_labels(env):
    tb, d = env
    if not _xattrs_work(d):
        pytest.skip("this file system doesn't keep labels")
    sent = []

    class Core:
        def request(self, op, **kw):
            sent.append((op, kw))
            return {"ok": True}

    tb.core = Core()
    out, err = tb.execute("write_file", {"path": "notes.md", "content": MD, "why": "rate summary for Debbie"})
    assert not err, out
    lab = files.labels(d / "notes.md")
    assert lab["made_by"] == "ai" and lab["why"] == "rate summary for Debbie" and lab["at"]
    assert ("event", {"kind": "file.changed", "data": {"path": str(d / "notes.md"), "by": "ai", "how": "write",
                                                        "why": "rate summary for Debbie"}}) in sent
    out, err = tb.execute("read_file", {"path": "notes.md"})
    assert not err and out.startswith("[Labels on this file: made_by: ai;") and "# Rate review" in out


def test_the_files_tool_labels_finds_and_exports(env):
    tb, d = env
    (d / "loads.csv").write_text("Load,Pay\nWEL,5400\n")
    out, err = tb.execute("files", {"op": "export", "path": "loads.csv", "to": "xlsx"})
    assert not err and out.startswith(f"Wrote {d / 'loads.xlsx'}")
    out, err = tb.execute("read_file", {"path": "loads.xlsx"})
    assert not err and "## Sheet: loads" in out and "Load,Pay" in out and "WEL,5400" in out
    assert tb.outside_seen  # a document's words can come from anyone
    out, err = tb.execute("files", {"op": "export", "path": "loads.csv", "to": "docx"})
    assert "can't export .csv to .docx" in out
    tb.outside_seen = False
    out, err = tb.execute("files", {"op": "find", "query": "loads", "under": str(d)})
    assert str(d / "loads.csv") in out and tb.outside_seen, "file names can come from anyone"
    if _xattrs_work(d):
        out, err = tb.execute("files", {"op": "label", "path": "loads.csv", "about": "December loads"})
        assert out == "Labelled loads.csv."
        out, err = tb.execute("files", {"op": "find", "query": "december", "under": str(d)})
        assert str(d / "loads.csv") in out and "about: December loads" in out
    tb.mind = True
    out, _ = tb.execute("files", {"op": "label", "path": "loads.csv", "about": "x"})
    assert "behind the scenes" in out


def test_the_change_list_joins_files_windows_pages_and_plans(env):
    tb, _ = env
    now = time.time()
    evs = [{"id": 1, "ts": now - 7200, "kind": "file.changed", "data": {"path": "/old"}},
           {"id": 2, "ts": now - 60, "kind": "file.changed", "data": {"path": "/home/m/rate.md", "why": "summary"}},
           {"id": 3, "ts": now - 50, "kind": "screen.window.opened", "data": {"app": "gimp", "title": "truck.png"}},
           {"id": 4, "ts": now - 40, "kind": "mail.received", "data": {"from": "x"}},
           {"id": 5, "ts": now - 30, "kind": "plan.finished", "data": {"plan": "send-rate"}}]

    class Core:
        def request(self, op, **kw):
            return {"last": 5} if kw.get("limit") == 0 else {"events": evs}

    tb.core = Core()
    out, err = tb.execute("files", {"op": "changes", "minutes": 30})
    lines = out.splitlines()
    assert not err and len(lines) == 3, out
    assert "file.changed  path: /home/m/rate.md, why: summary" in lines[0]
    assert "screen.window.opened  app: gimp, title: truck.png" in lines[1] and "plan.finished  plan: send-rate" in lines[2]
    assert tb.outside_seen  # a window title can carry anyone's words


def test_export_refuses_what_it_cant_do(tmp_path):
    (tmp_path / "a.png").write_bytes(b"x")
    with pytest.raises(ValueError, match="craft"):
        files.export(tmp_path / "a.png", "docx")
    dest, data = files.export(_md(tmp_path), "docx")
    assert dest.suffix == ".docx" and zipfile.ZipFile(io.BytesIO(data)).testzip() is None


def _md(d):
    p = d / "x.md"
    p.write_text("# Hi")
    return p


def test_a_document_too_large_all_together_is_refused(tmp_path, monkeypatch):
    # Each sheet under the limit for one part, but all of them together over the limit for a document.
    p = tmp_path / "many.xlsx"
    ns = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
    sheet = f'<worksheet xmlns="{ns}"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>{"x" * 3000}</t></is></c></row></sheetData></worksheet>'
    with zipfile.ZipFile(p, "w") as z:
        z.writestr("xl/workbook.xml", f'<workbook xmlns="{ns}" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
                   '<sheets>' + "".join(f'<sheet name="S{i}" sheetId="{i}" r:id="rId{i}"/>' for i in range(1, 6)) + '</sheets></workbook>')
        z.writestr("xl/_rels/workbook.xml.rels", '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
                   + "".join(f'<Relationship Id="rId{i}" Target="worksheets/sheet{i}.xml"/>' for i in range(1, 6)) + '</Relationships>')
        for i in range(1, 6):
            z.writestr(f"xl/worksheets/sheet{i}.xml", sheet)
    assert "## Sheet: S5" in files.read_document(p), "reads whole under the usual limit"
    monkeypatch.setattr(files, "_MAX_DOC", 10_000)
    with pytest.raises(ValueError, match="too large"):
        files.read_document(p)
