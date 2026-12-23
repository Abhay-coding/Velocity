# Searching in Velocity

[Back to using Velocity](usage.md)

Type part of a name, or describe what you want. Velocity reads a request with fixed rules on this PC. It uses no online service or language model, and it never sends file names, document contents or searches anywhere.

## Describe what you want

| Try typing | Filters that appear |
| :--- | :--- |
| `PDFs in Downloads from last week` | PDFs · In Downloads · Modified last week |
| `invoice pdfs larger than 10 MB` | PDFs · Larger than 10 MB, with “invoice” in the name |
| `photos in the summer trip folder` | Images · In summer trip |
| `notes modified between monday and today` | Modified monday to today |
| `holiday photos from last year but not draft` | Images · Modified last year · Exclude draft |
| `large videos on the D drive` | Large · Videos · In D:\ |
| `latest presentations` | Presentations, newest first |
| `documents in this folder` | Documents · In the folder that is open |
| `files containing payment terms` | Files only · Containing payment terms |

Each filter is a chip under the search box. Click one to remove it, or press **Backspace** in an empty search box to remove the last one. The search box keeps only your own words. **Search exact words** ignores the filters and looks for the words as you typed them.

A request that could also be a file name, such as `holiday photos`, is searched as a name first. The filtered reading is offered beside it. Dates such as `01/12/2026` can mean two different days, so Velocity asks for `YYYY-MM-DD` instead of guessing.

## Filters you can type

| Filter | Examples |
| :--- | :--- |
| `type:` | `image`, `video`, `audio`, `document`, `pdf`, `spreadsheet`, `presentation`, `archive`, `code`, `program`, `folder` |
| `ext:` | `ext:pdf`, `ext:pdf;docx` |
| `size:` | `size:>10mb`, `size:1mb..5mb`, `size:empty`, `size:small`, `size:medium`, `size:large`, `size:huge` |
| `modified:` | `today`, `yesterday`, `"last week"`, `"last 7 days"`, `"3 weeks ago"`, `friday`, `"march 2025"`, `2026-12-01..2026-12-05`, `">=2026-01-01"` |
| `in:` | `in:Downloads`, `in:"Client Work"`, `in:"D:\Work"` |
| `exclude:` | `exclude:draft` |
| `content:` | `content:"payment terms"`. See [Search inside files](#search-inside-files). |
| `sort:` | `newest`, `relevance`, `name`, `size` |
| `file:`, `folder:` | Files only, folders only |

A filter becomes a chip as soon as you type a space or closing quotation mark after it, or leave the search box. A new filter of the same kind replaces the old one, except `exclude:`, which adds another word to leave out.

Quotation marks keep words together, as in `"budget draft"`. Dates follow the time zone of this PC and use the last modification.

## Typing mistakes

If no name matches, Velocity shows close names with the matching letters highlighted. It allows for a wrong, missing, extra or swapped letter, and for two of them in words of eight letters or more. It also finds `budget-report` for `budgetreport`, and “Quarterly business review” for `qbr`. Filters still apply. Words in quotation marks are never changed.

## Suggestions

Suggestions finish the word or filter you are typing. They come from names in your index, your saved searches and, if you turned it on, your recent searches. Click one, or press **Alt+→** at the end of the text to use the first. When there is nothing to suggest, the row offers common filters.

## Order and location

The order button offers **Newest first**, **Best match first**, **Name A to Z** and **Largest first**. The choice is kept. The order covers every match, not only the first page, so scrolling further never brings a newer file than the ones above it.

The location button limits a search to the folder that is open, or to any of the drives and folders in the index.

## Saved and recent searches

**Saved searches** keeps the text, filters, locations and order. Relative dates stay relative, so “last week” is always the previous week.

**Recent searches** is off until you turn it on in the same panel. It keeps the last 50 searches that led you to open something, in `search-preferences.toml` on this PC. **Clear** removes them. Turning it off removes them too.

## Search inside files

This is off until you choose a folder. Open **Filters → Text inside files** and select **Choose a folder**. Velocity then reads documents in that folder in the background, at low priority, and follows changes.

- **What is read:** see the table below. Files that exist only in the cloud are skipped, because reading them would download them.

| Files | Formats | Results show |
| :--- | :--- | :--- |
| PDF, up to 256 MB | PDF | Page |
| Presentations, up to 256 MB | PPTX, PPTM, PPSX, PPSM, POTX and ODP, with speaker notes | Slide |
| Spreadsheets, up to 256 MB | XLSX, XLSM, XLTX, XLTM and ODS, with numbers and dates as they are shown | Sheet name |
| Documents, up to 256 MB | DOCX, DOCM, DOTX, DOTM and ODT | Line |
| Older Office files and RTF, up to 256 MB | PPT, PPS, POT, DOC, DOT, XLS, XLT and RTF | Matching text |
| Books, up to 256 MB | EPUB without copy protection | Matching text |
| Text, up to 4 MB | Plain text, Markdown, CSV, logs, subtitles, web pages, notebooks, settings and about 60 kinds of code file | Line |

- **PDFs, older Office files and RTF:** readers built into Windows do the work, in a separate process that cannot start programs, so a damaged file cannot stop Velocity. Microsoft Office is not needed. Reading stops after 10 seconds or 2 MB of text in one file, and the part read until then is searchable.
- **Not found:** scanned pages without text, text inside pictures and charts, and files that need a password. Some PDFs store headings without spaces between the words, and those headings may not be found. In large workbooks, the first 20,000 rows of each sheet are read. Hidden sheets are left out.
- **Matches:** files that contain all the words in that order. The last word may be unfinished. Results show the matching text and where it is.
- **Memory:** the index stops growing at 192 MB and says so.
- **Turning it off:** **Turn off** stops the work and deletes the stored index at once. A folder you remove is dropped from the index as well.

### Find by meaning

**By meaning** also finds files that say the same thing in other words. A search for “car repair” finds “The automobile was fixed by the mechanic”. It is off until you select it next to the folder controls.

- **Your words count too:** files with several of your words rank higher, in any order and with other endings, so “repairs invoice” finds “Invoice for the repair”. This also works for names and other languages.
- **Order:** files that contain the exact phrase come first, then up to 50 similar files with the closest first. Ordering by name or size mixes them. Similar files show **Similar** with the nearest text.
- **Any PC:** it uses a 3.8 MB table inside the app and an ordinary processor. There is no model to download, no graphics card is used and nothing leaves the PC.
- **Size:** each file adds up to 1 KB to the index, within the same 192 MB limit.
- **Turning it off:** selecting it again deletes what it stored and keeps the word index.
- **Limits:** it understands other wordings in English only. It compares the main subject, so it can show files that are only loosely related, and it does not follow “not” or the order of words. Long files are compared by their name, their opening and up to seven larger sections.

The index is stored in `%LOCALAPPDATA%\Velocity\content`. It contains words from your documents and is not encrypted.

[Measured search times](benchmarks/2026-12-23-intelligent-search.md)
