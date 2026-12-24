# Phase 9 content discovery

Open **Find in files** in the wide Search window or through **Ctrl+K** in Search or Workspace. Add a folder, select it, and choose a tab. Work runs on demand in a background worker. Closing the window clears the session’s indexes. Use **Remove folder** to revoke a search scope.

| Tab | How it works |
| --- | --- |
| Content | Searches case-insensitive phrases in UTF-8 and BOM-marked UTF-16 plain text and Markdown. Matches show the source path, line number, and a snippet. Select a result and press **Enter** to open it. **Refresh index** reads the selected scope again. Each file is limited to 512 KiB and the text index to 32 MiB in memory. |
| Screenshots | Uses installed Windows OCR languages to recognize local PNG, JPEG, BMP, and WebP images. WebP requires an available Windows decoder. Select a match to see its text and source image. The scan tries four orientations. Leave the language field blank to use the Windows language preference, or enter up to two installed language tags such as `en-US,hi-IN`. A scan is bounded to 48 images and 25 seconds. |
| Related | An experimental local search that expands common terms and ranks opted-in text documents using term overlap and term rarity. Results show the matched line for review. |
| Duplicates | Groups files by size, then reads same-size candidates for SHA-256 verification when you choose **Verify duplicates**. Hard links share a file identity and are read once. Results show files and aliases, along with bytes read for the scan. The read budget is 512 MiB per run. Files in archives with the same size and CRC-32 checksum are listed with their group. |
| Drive catalog | **Catalog folder** captures filenames and relative paths from a selected folder on a local volume. A result displays its drive label, last-seen date, and availability. The stored volume GUID and serial resolve the original drive even after a drive-letter change. Use **Clear catalog** to remove the stored entries. The catalog keeps up to four folder snapshots. |

Text, OCR output, and related-search data use zero bytes of persistent index storage. Velocity saves opt-in folder paths and catalog metadata locally in `discovery.toml`. It rechecks file identity and readable access before displaying or opening a match. A periodic check removes displayed snippets when access or file identity changes. In **Drive catalog**, choose **Search** again after reconnecting a drive.

## Validation on the Windows development machine

| Check | Result |
| --- | --- |
| Exact search | The 1,600-document fixture indexed in 936 ms, used an estimated 6.2 MB of in-memory text, and found the matching line in about 18 ms. Across 25 samples, filename query median/p95 were 212/267 µs before indexing and 174/257 µs during indexing. A second run showed 215/239 µs before and 219/314 µs during indexing. These are local debug-build measurements. |
| Screenshot OCR | Two local synthetic images, one upright and one rotated 90°, both matched in a 500 ms scan. The bilingual fixture requires the Hindi OCR pack. The test machine has English recognizers only. |
| Related search | Each of four synthetic paraphrases returned the intended document as the only result, with two distractors in the corpus. Related search rebuilds the same in-memory text index as exact search. Expansion remains subject to a study with users and their project documents. |
| Duplicate review | Three equal-size physical files and one hard link required 15 bytes of verification reads. The two identical files grouped together, the different file stayed out, and the alias appeared as a hard link. |
| Drive catalog | Tests exercised a mounted volume, simulated letter reuse and reconnection, and checked that the stored snapshot omits file content. A test with two physical removable drives remains open. |

The Windows desktop acceptance run passed remembered-phrase search, keyboard opening, access rechecks, related search, duplicate verification, and clearing the catalog and scope.

On December 11, 2026, the workspace suite passed 84 tests and the dedicated discovery desktop suite passed again. A follow-up benchmark indexed the same 1,600 documents in 898 ms and answered the exact query in 17 ms. Filename median/p95 were 254/314 µs before and 176/296 µs during indexing. The upright and rotated OCR images both matched in a 379 ms scan. The bilingual check again reported that the Hindi OCR language was unavailable. Windows listed only `en-GB` and `en-US` on this machine. A real two-drive letter reuse trial still requires two removable drives. The related search pilot still needs users working with their own project files.

## Repeat validation

```powershell
cargo test --locked --workspace --all-features
cargo test --locked -p velocity-ui --all-features measures_content_build_and_simultaneous_filename_queries -- --ignored --nocapture
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Discovery
```

The desktop test opens the matching fixture through the keyboard, simulates loss of readability with an exclusive file handle, and checks scope removal and catalog clearing. The unit suite uses four held-out paraphrases with competing documents, verifies duplicate byte counts and hard-link handling, and simulates another volume reusing a drive letter before reconnecting the original.

For the OCR tests, set `VELOCITY_OCR_FIXTURES` to a folder containing two images with the words “Reference Number”, one upright and one rotated 90°. For the bilingual test, set `VELOCITY_OCR_MIXED` to a separate folder containing an image with “Reference Number” and “परीक्षण”. Install both matching Windows OCR languages before running the bilingual test.

```powershell
cargo test --locked -p velocity-ui recognizes_upright_and_rotated_windows_fixtures -- --ignored --nocapture
cargo test --locked -p velocity-ui recognizes_two_languages_in_one_image -- --ignored --nocapture
```
