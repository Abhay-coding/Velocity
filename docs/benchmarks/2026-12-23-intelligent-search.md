# Search measurements

[Back to searching in Velocity](../intelligent-search.md)

Measured on 23 December 2026 with release builds on Windows 11, an Intel Core i7-13650HX, 16 GB of memory and an NVMe SSD. The test folders hold real generated files with names such as `budget-report-0001234.pdf` and dates spread over three years. Both engines ran on the same files, one after the other, with nothing else started on the PC.

“Before” is the engine in 0.6.0 and on `main` before this change. It read the date of every match from the disk to sort by newest. The index now holds dates and sizes, and searches read no files.

Times are milliseconds for one page of 100 results, newest first, including the exact count. **Cold** means Windows had taken the app’s memory back before each search. **Warm** means searches one after another. Cold searches ran 20 times and warm ones up to 100 times. Where a case was too slow for that, the number of runs is shown, and p95 is left out below five runs. CPU time is the average for each search. Windows counts it in steps of about 16 ms per process, so very small values are rough.

### 100,000 entries

| Search | State | Matches | Before p50 | Before p95 | Now p50 | Now p95 | CPU before | CPU now |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| One common word | cold | 4,952 | 374 (9 runs) | 1,340 | 2.2 | 2.7 | 417 | 2.3 |
| One common word | warm | 4,952 | 330 (12 runs) | 378 | 0.27 | 0.34 | 333 | 0.31 |
| Two words | cold | 141 | 20.1 | 20.9 | 0.94 | 1.0 | 19.5 | 0.78 |
| Two words | warm | 141 | 15.3 | 16.3 | 0.18 | 0.20 | 15.2 | 0.31 |
| Very common letters | cold | 39,784 | 7,046 (1 run) | – | 5.0 | 6.5 | 4,688 | 5.5 |
| Very common letters | warm | 39,784 | 3,683 (2 runs) | – | 1.1 | 1.3 | 3,680 | 1.1 |
| One exact file | cold | 1 | 10.1 | 10.8 | 0.62 | 0.69 | 10.9 | 0.00 |
| One exact file | warm | 1 | 5.1 | 6.1 | 0.07 | 0.08 | 4.8 | 0.16 |
| Type filter | cold | 321 | 30.9 | 33.5 | 1.1 | 1.3 | 31.2 | 1.6 |
| Type filter | warm | 321 | 26.5 | 28.2 | 0.20 | 0.22 | 26.6 | 0.16 |
| Date filter | cold | 1,621 | 606 (6 runs) | 999 | 2.4 | 2.7 | 628 | 1.6 |
| Date filter | warm | 1,621 | 600 (7 runs) | 619 | 0.28 | 0.34 | 594 | 0.31 |
| Page 50 | cold | 4,952 | 347 (12 runs) | 474 | 2.4 | 2.9 | 357 | 0.00 |
| Page 50 | warm | 4,952 | 357 (12 runs) | 415 | 0.44 | 0.51 | 358 | 0.47 |
| No match | cold | 0 | 16.9 | 19.0 | 3.6 | 3.8 | 16.4 | 3.9 |
| No match | warm | 0 | 12.8 | 14.6 | 3.0 | 3.2 | 12.5 | 3.0 |
| Typo | cold | 0 | 13.6 | 15.2 | 5.5 | 5.9 | 15.6 | 6.2 |
| Typo | warm | 0 | 8.0 | 9.9 | 4.8 | 5.1 | 8.0 | 4.7 |
| Typo everywhere | cold | 0 | 15.5 | 16.5 | 2.8 | 3.3 | 15.6 | 2.3 |
| Typo everywhere | warm | 0 | 10.2 | 12.1 | 0.71 | 0.82 | 10.3 | 0.62 |

### 1,000,000 entries

| Search | State | Matches | Before p50 | Before p95 | Now p50 | Now p95 | CPU before | CPU now |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| One common word | cold | 49,402 | 12,557 (1 run) | – | 25.7 | 26.6 | 6,906 | 23.4 |
| One common word | warm | 49,402 | 4,886 (1 run) | – | 6.6 | 7.1 | 4,875 | 6.4 |
| Two words | cold | 1,280 | 208 (18 runs) | 245 | 8.2 | 8.7 | 212 | 6.2 |
| Two words | warm | 1,280 | 167 | 173 | 2.2 | 2.5 | 167 | 2.2 |
| Very common letters | cold | 397,767 | 67,836 (1 run) | – | 72.3 | 74.0 | 45,719 | 70.3 |
| Very common letters | warm | 397,767 | 40,569 (1 run) | – | 41.8 | 42.4 | 39,703 | 41.7 |
| One exact file | cold | 1 | 113 | 117 | 6.4 | 6.7 | 115 | 7.0 |
| One exact file | warm | 1 | 68.9 | 72.5 | 1.4 | 1.8 | 68.3 | 1.4 |
| Type filter | cold | 3,082 | 334 (11 runs) | 517 | 9.7 | 10.2 | 344 | 9.4 |
| Type filter | warm | 3,082 | 292 (14 runs) | 308 | 2.7 | 3.0 | 290 | 2.7 |
| Date filter | cold | 16,295 | 10,441 (1 run) | – | 25.9 | 26.9 | 8,656 | 25.0 |
| Date filter | warm | 16,295 | 8,383 (1 run) | – | 7.0 | 7.4 | 8,266 | 7.0 |
| Page 50 | cold | 49,402 | 4,965 (1 run) | – | 27.7 | 28.6 | 4,969 | 26.6 |
| Page 50 | warm | 49,402 | 4,971 (1 run) | – | 6.8 | 8.0 | 4,922 | 6.9 |
| No match | cold | 0 | 224 (17 runs) | 241 | 39.2 | 40.0 | 224 | 40.6 |
| No match | warm | 0 | 181 | 198 | 33.4 | 34.4 | 181 | 33.6 |
| Typo | cold | 0 | 178 | 201 | 53.6 | 54.8 | 182 | 53.1 |
| Typo | warm | 0 | 132 | 139 | 47.8 | 49.0 | 132 | 47.2 |
| Typo everywhere | cold | 0 | 216 (18 runs) | 226 | 31.7 | 33.3 | 214 | 32.8 |
| Typo everywhere | warm | 0 | 177 | 189 | 11.9 | 12.7 | 175 | 11.9 |

“Very common letters” is a search for `re`. “Page 50” asks for results 5,000 to 5,100. In “Typo everywhere” most names are ruled out by their letters.

## Memory and indexing

| | 100,000 before | 100,000 now | 1,000,000 before | 1,000,000 now |
| :--- | ---: | ---: | ---: | ---: |
| Private memory after indexing | 25.5 MB | 26.3 MB | 229.6 MB | 231.8 MB |
| Private memory after all searches | 26.8 MB | 26.8 MB | 234.7 MB | 231.8 MB |
| Peak | 30.1 MB | 28.1 MB | 255.0 MB | 245.9 MB |
| Time to index | 0.21 s | 1.71 s | 19.0 s | 16.3 s |
| CPU to index | 0.20 s | 0.61 s | 5.6 s | 4.0 s |

Indexing time depends mostly on what Windows has cached. Each value is one run, and the two 100,000-entry runs are not comparable: the later one found the folder list in memory.

## Search inside files

20,000 generated text files, 27.8 MB in total, indexed through the same background worker as in the app.

| | |
| :--- | ---: |
| Time to index, at background priority | 254 s |
| CPU to index | 21.6 s |
| Index in memory | 20.1 MB |
| Index on disk | 18.9 MB |
| Peak private memory of the process | 110.5 MB |

| Search | Files found | p50 | p95 |
| :--- | ---: | ---: | ---: |
| A phrase in 50 files | 50 | 0.02 ms | 0.02 ms |
| A word in 458 files | 458 | 0.06 ms | 0.07 ms |
| A word in nearly every file | 19,620 | 4.1 ms | 4.6 ms |
| Three very common words in order | 9 | 12.1 ms | 13.2 ms |
| The same three words with Related words | 16,876 | 23.5 ms | 25.9 ms |

Related words looks for the words in any order. After content search was turned off, the stored index was gone, searches inside files returned nothing and private memory fell from 34.3 MB or more to 11.8 MB.

## Related words

Sixteen requests were compared with a document that says the same thing in other words, such as “vendor costs” and “Supplier expenses for March”. Without Related words none were found. With it, six were found and no wrong document was returned. All six use words from the built-in list. The other ten, such as “car repair” and “The automobile was fixed by the mechanic”, were missed.

No neural language model is included. One would have to be downloaded, and none has been measured here.

## Repeat the measurements

```powershell
cargo run --release -p velocity-native --example discovery_bench -- prepare D:\bench\100k 100000
cargo run --release -p velocity-native --example discovery_bench -- run D:\bench\100k 100000
cargo test --release -p velocity-ui measure_content -- --ignored --nocapture
```
