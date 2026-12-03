# Portable Windows baseline · 3 December 2026

The M12 clean-VM sign-off applies to the `f5f1cb31d61e` ZIP. This follow-up compared that ZIP with the `230716209803` ZIP built from the source through roadmap step 2.3. Both builds used the native folder index on the development laptop with an unelevated Windows token, Windows build 26300, an Intel Core i7-13650HX, 16 GiB of RAM, and the `winit-femtovg` renderer.

| ZIP revision | SHA-256 |
| --- | --- |
| `f5f1cb31d61e` | `2D0BB105FAF7FE01FF4EE383B14FD684559632891B2F0153F4EFE85898A42917` |
| `230716209803` | `DCB0D60B02AC468169EC079BAC33D7D9AF56CF94F1A2BC968808B8AB31A1F8F5` |

The [fixture generator](../../tools/new-release-baseline-fixture.ps1) creates realistic text and image samples, duplicate filenames, Unicode, a ZIP with an expected member list, the 106-result pagination case, and an unavailable UNC root. For this smoke comparison each trial extracted into a fresh directory and copied the same fixture configuration beside the executable. The result limit was 100, with default name order and deferred metadata. The app indexed the small corpus at startup. The OS file cache was warm.

After the initial index was ready, the trial entered an exact synthetic filename, waited for a painted match, and pressed Enter. The trial ended when the Windows editor displayed the expected filename. The app log recorded one successful open of that exact fixture path for each trial. The starting build alternated across pairs. Extraction-to-open includes ZIP extraction and app startup. Query-to-open includes input automation and editor startup.

| ZIP revision | Extraction to correct open, p50 / p95 | Query to correct open, p50 / p95 | Wrong opens / failures |
| --- | ---: | ---: | ---: |
| `f5f1cb31d61e` | 2,302 / 3,047 ms | 756 / 1,280 ms | 0 / 0 |
| `230716209803` | 2,289 / 6,026 ms | 722 / 749 ms | 0 / 0 |

Five trials per build make p95 the slowest sample. An additional rerun stopped because the test window could not acquire foreground focus. Keep these numbers as a distribution smoke baseline. Use the [20-trial typing experiment](2026-12-03-typing-debounce.md) to evaluate the 30 ms delay. A broader timed discovery comparison and an installed-versus-portable comparison remain open. The repository currently produces a portable ZIP.

## Windows acceptance follow-up

| Check at `230716209803` | Evidence |
| --- | --- |
| Desktop NTFS rename | Passed. A disposable volume indexed through NTFS and the live query refreshed after both a directory rename and a file rename. |
| SMB disconnect and reconnect | Passed. A disposable share went offline and recovered its changes, including application downtime. An independent root remained searchable. |
| Access scope | Passed under two distinct Windows account SIDs. A temporary standard observer account could read public matches and could not see the restricted fixture. The observer account was removed after the test. The same-account ACL control also passed. |
| Direct Everything desktop comparison | Open. No working Everything desktop and IPC setup was verified for this run. |
| Narrator, high DPI and multiple monitors | Open. Two displays were detected. Narrated navigation, scaling and focus transitions still need a dedicated run. |
| Sustained battery workload | Open. The laptop was connected to AC power when checked. |

The [release verification](../standalone-search-verification.md) contains the clean-VM results and reproduction procedures for the scope, NTFS and SMB checks.
