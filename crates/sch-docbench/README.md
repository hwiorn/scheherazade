# sch-docbench

Multilingual retrieval benchmark for Scheherazade's document search. It compares tokenization
variants of the SQLite FTS5 index behind `Store::search_doc_sections` on public passage-retrieval
data. It is a workspace member but is not part of the shipped binary (`publish = false`, nothing
depends on it).

Honest scope: BM25 over public passage-retrieval sets (MIRACL) is a proxy for document search. It
says how well each tokenizer finds the passages a human judged relevant; it does not say how many
turns an LLM agent saves.

## Systems

All systems are SQLite FTS5 tables ranked by `bm25()` (ties by corpus position), queried in-process,
over the same corpus per language. Content = title, newline, text.

| name | what |
|---|---|
| A | the shipped implementation, driven through `sch_store::Store::commit_file_batch` and `search_doc_sections` (`unicode61`, identifier expansion, OR-ed terms, prefix match on 2+ character terms) |
| B | plain `unicode61`, query terms OR-ed |
| B_and | as B, every term required |
| B_pfx | B plus prefix match on 2+ character terms (A without identifier expansion) |
| B_marks | B with `categories 'L* N* Co M*'`: combining marks are token characters |
| B_rd0, B_rd2 | B with `remove_diacritics 0` / `2` (default is 1) |
| C | `trigram` tokenizer, whole terms of 3+ characters OR-ed (substring match) |
| C3 | `trigram`, the query decomposed into overlapping character trigrams OR-ed |
| D | `unicode61` plus Lucene-style CJK character bigrams injected at index and query time |
| DT | D plus Thai bigrams and `M*` token characters |
| S | ship candidate: A's identifier expansion and prefix matching, plus DT's bigrams and `M*` |
| E_* | reciprocal-rank fusion (k = 60) of the named components; fixed in advance, see `run.rs` |

References read before implementing:

- SQLite FTS5, section 4.3.1 "Unicode61 Tokenizer" (token characters are categories `L*`, `N*`, `Co`
  by default; `categories` and `remove_diacritics` options) and the trigram tokenizer, <https://sqlite.org/fts5.html>.
- Lucene `CJKBigramFilter` / `CJKAnalyzer` (`lucene/analysis/common/.../cjk/`). Behaviour reproduced:
  default flags are HAN | HIRAGANA | KATAKANA | HANGUL (`CJKBigramFilter(in)`), adjacent CJK tokens of
  any enabled type form overlapping bigrams (`ABC` -> `AB BC`), a lone CJK character is emitted as a
  unigram when `outputUnigrams` is false, non-CJK tokens pass through. Deviations: no `CJKWidthFilter`
  folding, and Hangul glued to Latin without a space is split (Lucene leaves such tokens whole).
- Reciprocal-rank fusion: Cormack, Clarke and Buettcher, SIGIR 2009 (k = 60).

## Metrics

Implemented from the definitions in `src/metrics.rs` and unit-tested on hand-computed cases:
reciprocal rank@10 (MRR@10, MS MARCO), nDCG@10 with binary gain and log2(rank + 1) discount over
`min(|R|, 10)` ideal gains (trec_eval `ndcg_cut`, as MIRACL and BEIR report it), Recall@10 and
Recall@100 (|relevant in top k| / |relevant|). Confidence intervals are percentile bootstrap over
queries (2000 resamples, fixed seed); system differences use a paired bootstrap.

## Run

```
cargo build --release -p sch-docbench
docbench run <dataset-dir> <result.json> <name> <work-dir>   # dataset-dir: queries.tsv qrels.tsv corpus.jsonl
docbench report <results-dir> <report.md>
docbench techdocs <out-dir> <n-generated> <seed> <file.md>...
```

Dataset files: `queries.tsv` (`qid<TAB>query`), `qrels.tsv` (`qid<TAB>docid<TAB>rel`),
`corpus.jsonl` (`{docid,title,text}`), as produced by the MIRACL subset script described in
`RESULTS.md`.
