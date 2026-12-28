# The meaning table

`ui/assets/meaning.bin` holds 128 numbers for each of 27,558 English word parts. **By meaning** search averages them, so the app needs no language model, no graphics card and no network. The executable stores a losslessly compressed copy and expands it on first use. If you intentionally regenerate the learned vectors, update the checksum in the table round-trip test.

The table was made once on a developer’s PC:

1. `sentences.py` writes everyday sentences with the DistilBERT language model. No documents, filenames or searches of any person are used.
2. `table.py` asks the sentence model `BAAI/bge-small-en-v1.5` how it reads each sentence and teaches the table to agree with it.

```powershell
python sentences.py plain.txt 5
python sentences.py openings.txt 6 --openings
python table.py ../../ui/assets/meaning.bin plain.txt openings.txt
```

This needs an NVIDIA graphics card, PyTorch, Transformers and both models, and takes about 15 minutes. The number of sentences depends on the speed of the card, so a new table is similar but not identical.

`finds_reworded_documents` in `ui/src/content_index/meaning.rs` checks a table against 40 requests. Do not use `meaning_pairs.txt` for training or for choosing limits.
