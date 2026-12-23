"""Write everyday sentences with a small language model, as training text for table.py.

    python sentences.py plain.txt 5
    python sentences.py openings.txt 6 --openings
"""
import sys
import time

import torch
from transformers import AutoModelForMaskedLM, AutoTokenizer

OPENINGS = [
    "i", "my", "we", "please", "your", "the client", "how to", "you should", "our team", "this", "the", "a", "she", "he",
    "it is", "if you", "thank you", "they", "to do :", "meeting :", "when", "she said", "order", "buy", "there are",
    "the company", "dear", "add", "the patient", "students",
]
BATCH = 768

output, minutes, openings = sys.argv[1], float(sys.argv[2]), "--openings" in sys.argv
tokens = AutoTokenizer.from_pretrained("BAAI/bge-small-en-v1.5")  # The same words as distilbert-base-uncased.
model = AutoModelForMaskedLM.from_pretrained("distilbert-base-uncased").cuda().half().eval()
torch.manual_seed(9 if openings else 5)
names = tokens.convert_ids_to_tokens(range(30522))
seeds = [i for i in range(1996, 30522) if names[i] and names[i].isalpha() and names[i].isascii() and len(names[i]) > 2]
seeds = torch.tensor(seeds[:16000] if openings else seeds).cuda()
starts = [tokens(text, add_special_tokens=False)["input_ids"][:3] for text in OPENINGS]
lines, begun = [], time.time()
with torch.no_grad():
    while time.time() - begun < minutes * 60:
        length = int(torch.randint(5, 26, (1,)))
        text = torch.full((BATCH, length + 2), tokens.mask_token_id).cuda()
        text[:, 0], text[:, -1] = tokens.cls_token_id, tokens.sep_token_id
        if torch.rand(1) < 0.7:
            text[:, -2] = tokens.convert_tokens_to_ids(".")
        count = max(1, length // 6)
        places = torch.rand(BATCH, length - 1).cuda().topk(count, 1).indices + 1
        fixed = torch.zeros_like(text, dtype=torch.bool)
        text.scatter_(1, places, seeds[(len(seeds) * torch.rand(BATCH, count).cuda() ** 1.6).long()])
        fixed.scatter_(1, places, True)
        if openings:
            for row, choice in enumerate(torch.randint(0, len(starts), (BATCH,)).tolist()):
                for place, token in enumerate(starts[choice]):
                    text[row, 1 + place], fixed[row, 1 + place] = token, True
        for _ in range(2):
            for place in torch.randperm(length) + 1:
                masked = text.clone()
                masked[~fixed[:, place], place] = tokens.mask_token_id
                scores = model(input_ids=masked).logits[:, place].float()
                scores[:, :999] = -1e4
                values, words = (scores / 0.9).topk(60, 1)
                chosen = words.gather(1, torch.multinomial(values.softmax(1), 1))[:, 0]
                text[:, place] = torch.where(fixed[:, place], text[:, place], chosen)
        lines += [line.replace("\n", " ") for line in tokens.batch_decode(text[:, 1:-1])]
with open(output, "w", encoding="utf-8") as file:
    file.write("\n".join(lines))
print(len(lines), "sentences")
