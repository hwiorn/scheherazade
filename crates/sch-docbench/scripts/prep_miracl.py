#!/usr/bin/env python3
"""Build a reproducible MIRACL subset for one language, streaming the official corpus.

usage: python3 -I prep_miracl.py <lang> <datadir> [max_queries=1000] [target_corpus=35000] [seed=42]

Reads <datadir>/{qrels,topics}.{dev,train}.tsv (already downloaded), picks up to max_queries
queries that have >=1 relevant passage (seeded shuffle), keeps every judged passage of those
queries (relevant AND judged-non-relevant = hard negatives), then fills the corpus with a seeded
reservoir sample of other corpus passages up to target_corpus. Writes in <datadir>:
queries.tsv (qid<TAB>query), qrels.tsv (qid<TAB>docid<TAB>rel), corpus.jsonl (docid,title,text).
"""
import gzip, json, os, random, subprocess, sys

lang, d = sys.argv[1], sys.argv[2]
max_q = int(sys.argv[3]) if len(sys.argv) > 3 else 1000
target = int(sys.argv[4]) if len(sys.argv) > 4 else 35000
seed = int(sys.argv[5]) if len(sys.argv) > 5 else 42


def rd(name):
    p = os.path.join(d, name)
    if not os.path.exists(p):
        return []
    with open(p, encoding="utf-8") as f:
        return [l.rstrip("\n").split("\t") for l in f if l.strip()]


topics = {}
for sp in ("dev", "train"):
    for r in rd(f"topics.{sp}.tsv"):
        topics[r[0]] = r[1]
judg = {}
for sp in ("dev", "train"):
    for r in rd(f"qrels.{sp}.tsv"):
        judg.setdefault(r[0], {})[r[2]] = int(r[3])
qids = sorted(q for q in judg if q in topics and any(v > 0 for v in judg[q].values()))
rng = random.Random(seed)
rng.shuffle(qids)
qids = sorted(qids[:max_q])
keep = set()
for q in qids:
    keep.update(judg[q])
print(f"{lang}: queries={len(qids)} judged_passages={len(keep)}", file=sys.stderr)

with open(os.path.join(d, "queries.tsv"), "w", encoding="utf-8") as f:
    for q in qids:
        f.write(f"{q}\t{topics[q]}\n")
with open(os.path.join(d, "qrels.tsv"), "w", encoding="utf-8") as f:
    for q in qids:
        for doc, rel in judg[q].items():
            f.write(f"{q}\t{doc}\t{rel}\n")

base = "https://huggingface.co"
tree = subprocess.run(
    ["curl", "-sfL", "-m", "60", f"{base}/api/datasets/miracl/miracl-corpus/tree/main/miracl-corpus-v1.0-{lang}"],
    capture_output=True, check=True).stdout
shards = sorted(x["path"] for x in json.loads(tree) if x["path"].endswith(".jsonl.gz"))
filler_k = max(0, target - len(keep))
found, reservoir, seen = {}, [], 0
for sh in shards:
    url = f"{base}/datasets/miracl/miracl-corpus/resolve/main/{sh}"
    p = subprocess.Popen(["curl", "-sfL", "--retry", "5", url], stdout=subprocess.PIPE)
    with gzip.open(p.stdout, "rt", encoding="utf-8") as g:
        for line in g:
            o = json.loads(line)
            did = o["docid"]
            if did in keep:
                found[did] = o
            else:
                seen += 1
                if len(reservoir) < filler_k:
                    reservoir.append(o)
                else:
                    j = rng.randrange(seen)
                    if j < filler_k:
                        reservoir[j] = o
    if p.wait() != 0:
        sys.exit(f"download failed: {sh}")
    print(f"{lang}: {sh} seen={seen} found={len(found)}", file=sys.stderr)
missing = len(keep) - len(found)
print(f"{lang}: judged missing from corpus={missing}", file=sys.stderr)
with open(os.path.join(d, "corpus.jsonl"), "w", encoding="utf-8") as f:
    for o in list(found.values()) + reservoir:
        f.write(json.dumps({"docid": o["docid"], "title": o["title"], "text": o["text"]}, ensure_ascii=False) + "\n")
with open(os.path.join(d, "STATS.json"), "w") as f:
    json.dump({"lang": lang, "queries": len(qids), "judged": len(keep), "judged_missing": missing,
               "filler": len(reservoir), "corpus": len(found) + len(reservoir), "corpus_total_seen": seen + len(found),
               "seed": seed}, f)
