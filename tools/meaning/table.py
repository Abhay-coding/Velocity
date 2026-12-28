"""Teach a table of word parts to agree with a sentence model, and pack it for Velocity.

    python table.py ../../ui/assets/meaning.bin plain.txt openings.txt
"""
import struct
import sys
import zlib

import numpy as np
import torch
import torch.nn.functional as F
from transformers import AutoModel, AutoTokenizer

TEACHER, SIZE, EPOCHS, BATCH = "BAAI/bge-small-en-v1.5", 128, 12, 2048
output, sources = sys.argv[1], sys.argv[2:]
tokens = AutoTokenizer.from_pretrained(TEACHER)
teacher = AutoModel.from_pretrained(TEACHER).cuda().eval()
names = tokens.convert_ids_to_tokens(range(30522))

# The starting point is what the teacher says about each word part on its own.
single = []
with torch.no_grad():
    for first in range(0, len(names), 1024):
        ids = torch.arange(first, min(len(names), first + 1024)).cuda()
        text = torch.stack([torch.full_like(ids, tokens.cls_token_id), ids, torch.full_like(ids, tokens.sep_token_id)], 1)
        single.append(teacher(input_ids=text, attention_mask=torch.ones_like(text)).last_hidden_state.mean(1).float())
single = torch.cat(single)
teacher = teacher.half()

# Requests are short, so parts of sentences and single words are taught as well.
lines = [line for path in sources for line in open(path, encoding="utf-8").read().split("\n") if len(line) > 8]
random, short = np.random.default_rng(1), []
for line in lines:
    words = [word for word in line.split() if word.isalpha()]
    if len(words) > 3:
        count = random.integers(1, 5)
        start = random.integers(0, len(words) - count + 1)
        short.append(" ".join(words[start:start + count]))
texts = lines + short + [word for word in names[1996:] if word and word.isalpha() and len(word) > 1] * 2
answers = np.zeros((len(texts), teacher.config.hidden_size), np.float32)
order = np.argsort([len(text) for text in texts])
with torch.no_grad():
    for first in range(0, len(order), 1024):
        rows = order[first:first + 1024]
        batch = tokens([texts[row] for row in rows], padding=True, truncation=True, max_length=128, return_tensors="pt").to("cuda")
        answers[rows] = F.normalize(teacher(**batch).last_hidden_state[:, 0].float(), dim=1).cpu().numpy()
answers = torch.tensor(answers)
answers = F.normalize(answers - answers.mean(0), dim=1).half().cuda()
ids = torch.zeros(len(texts), 48, dtype=torch.int32)
for row, found in enumerate(tokens(texts, add_special_tokens=False, truncation=True, max_length=48)["input_ids"]):
    ids[row, :len(found)] = torch.tensor(found)
ids = ids.cuda()

torch.manual_seed(0)
axes = torch.linalg.svd(answers[torch.randperm(len(texts))[:40000].cuda()].float(), full_matrices=False)[2][:SIZE]
wanted = F.normalize(answers.float() @ axes.T, dim=1)
centred = single - single[999:].mean(0)
rank = (torch.arange(len(names)).cuda() - 998).clamp(min=1).float()
share = 1 / (rank + 2.7)
weight = 1e-3 / (1e-3 + share / share.sum())  # Common words say less.
table = torch.nn.Parameter(centred @ axes.T * weight[:, None] * 3)
steps = EPOCHS * len(texts) // BATCH
optimizer = torch.optim.Adam([table])
schedule = torch.optim.lr_scheduler.OneCycleLR(optimizer, 6e-3, total_steps=steps + 1)
others = ~torch.eye(BATCH, dtype=torch.bool, device="cuda")
for step in range(steps):
    rows = torch.randint(0, len(texts), (BATCH,)).cuda()
    text = ids[rows].long()
    used = (text > 0).float()
    if step % 2:
        used = used * (torch.rand_like(used) > 0.1)
    found = F.normalize((table[text] * used[..., None]).sum(1) + 1e-6, dim=1)
    # Agree on each text, and on which texts are close to each other.
    right = answers[rows].float() @ answers[rows].float().T
    mine = found @ found.T
    loss = (1 - (found * wanted[rows]).sum(1)).mean() + 0.3 * F.kl_div(
        (mine / 0.05)[others].view(BATCH, -1).log_softmax(1), (right / 0.05)[others].view(BATCH, -1).softmax(1), reduction="batchmean")
    optimizer.zero_grad()
    loss.backward()
    optimizer.step()
    schedule.step()
print(len(texts), "texts, final loss", round(loss.item(), 4))

table = table.detach().cpu().numpy()
keep = [i for i in range(999, len(names)) if names[i] and names[i].isascii() and names[i].removeprefix("##").isalnum()]
keep.sort(key=lambda i: names[i].encode())
peak = np.abs(table).max(1)
scale = np.clip(np.round(peak / peak.max() * 65535), 1, 65535).astype("<u2")
rows = np.round(table / peak.clip(1e-9)[:, None] * 127).astype(np.int8)
text = "\n".join(names[i] for i in keep).encode()
raw = b"VMEAN001" + struct.pack("<III", len(keep), SIZE, len(text)) + text + scale[keep].tobytes() + rows[keep].tobytes()
with open(output, "wb") as file:
    file.write(struct.pack("<I", len(raw)) + zlib.compress(raw, 6))
