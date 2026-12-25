# Files as data

LinuxAI's AI works with files the way it works with everything else: as data, not as pictures of an app. It reads a
document's words and tables directly, writes what it makes in plain formats it can edit, keeps a label on each file
saying what it is, and exports to Office formats only when something goes to someone who expects them.

## Reading documents

`read_file` reads these as text, with no app and no screenshot:

| Kind | How it comes out |
|---|---|
| Word (`.docx`), OpenDocument text (`.odt`) | Paragraphs; headings as `#`, tables as tab-separated rows, lists with the numbers Word shows (`2.1`, `(b)`) or `-` |
| Excel (`.xlsx`), OpenDocument sheets (`.ods`) | Each sheet as `## Sheet: name` and CSV rows; dates and times as `2026-12-28 08:00`, not Excel's day count |
| PowerPoint (`.pptx`), OpenDocument slides (`.odp`) | Each slide in order, with its speaker notes |
| PDF | Its text, laid out, from poppler's `pdftotext` (in the image). A scanned page is read from its picture (below) |

A document's words can come from anyone, so reading one marks the conversation as having seen outside information,
like a web page. A part over 64 MB unpacked, or one that declares its own XML entities, is refused.

**Scanned PDFs.** A page with no text, or one that's mostly a picture with only a line or two of text (a fax header), is
drawn by poppler and read by Tesseract, on this machine. The words come marked as read from a picture, because it can
misread a digit: check amounts and times against the original. Up to 20 scanned pages and two minutes per file; a page
nothing was read from is named, never silently missing. `LINUXAI_OCR_LANG` picks the language (default `eng`).

Text a Word file marks as hidden is left out, since the person opening it wouldn't see it. Not read: Word headers,
footers and text boxes, old `.doc` and `.xls` files, and formulas a spreadsheet was saved without results for.

The same reader reads email attachments (`cortex document <kind>`, file on stdin; docs/MAIL.md).

To change an Office file in place (styles, formulas, slides), the Craft apps still do it (docs/CRAFT.md).

## Labels on the file itself

A label says what a file is and where it came from. It's kept in the file's own extended attributes
(`user.linuxai.about`, `tags`, `source`, and for files the AI wrote, `made_by`, `why`, `at`), so it moves with the
file when it's renamed or moved on the same disk, and there's no second copy or index to fall out of step.

- Files the AI writes (`write_file`, `edit_file`, `files export`) are labelled for it: by the AI, when, and why.
- `files label` adds `about`, `tags` and `source` to any file, after the human's OK in ask mode.
- `read_file` shows a file's labels above its contents.
- `files find` looks for every word of a query in file names and labels under a folder (the home folder by
  default), labelled files first, newest first. It skips hidden folders and stops after 50,000 files.


**Limits.** Labels need a file system that keeps user extended attributes (ext4, btrfs, xfs and tmpfs do; FAT
USB sticks don't). `cp` drops them unless given `--preserve=xattr`, and most programs that save by writing a new
file drop them too. Sending a file by mail or upload never carries them.

## Export

What LinuxAI makes stays in formats the AI edits directly: Markdown for documents, CSV for tables. `files export`
writes an Office copy beside it with the same name, for sending:

- Markdown to Word: headings, paragraphs, bullet and numbered lists, bold and italic, tables.
- CSV to Excel: numbers stay numbers (so sums work), IDs and ZIP codes with a leading zero stay text, the first row
  is bold.

Keep editing the plain file and export again before sending. Anything richer goes through the Craft apps.

## The change list

`files changes` lists what changed in the last hour (or `minutes`), in one list: files the AI wrote
(`file.changed`), windows opened, closed and focused, pages the browser showed, Craft and Blender events, actions
and plans. It reads the core's event log; window titles and pages are outside information.

## Pieces

| Piece | What |
|---|---|
| `linuxai/files.py` | reading documents, labels, finding, export (standard library only) |
| `linuxai/tools.py` | `read_file` for documents and labels, labelling what the AI writes, the `files` tool |
| `tests/test_files.py` | round trips for each format, labels, find, export, the change list |

Photos, video and recordings get the same treatment, understood once when they're saved: see MEDIA.md.
