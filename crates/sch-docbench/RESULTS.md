# Document-search tokenization benchmark: results

Branch `doc-bench`, crate `sch-docbench`. Everything below was produced by the code in this crate
(`cargo test -p sch-docbench` covers the metrics, the bootstrap, the tokenizer transforms, the FTS5
variants and the report). Nothing in `sch-store` or `sch-docs` was changed.

## What this does and does not measure

BM25 over public passage-retrieval judgments is a proxy for document search. It measures how well
each tokenization finds the passages a human judged relevant to a question. It does not measure how
many turns an LLM agent saves, how the index behaves on a code-and-docs repository, or the effect of
ranking signals other than bm25. The production corpus (one repository's docs) is far smaller than
35,000 passages, so absolute latencies here are pessimistic; compare systems with each other only.

## Data

All data is public and was downloaded from the Hugging Face hub without an account.

- MIRACL v1.0 (Zhang et al., "MIRACL: A Multilingual Retrieval Dataset Covering 18 Diverse
  Languages", TACL 2023, arXiv:2210.09984). Topics and relevance judgments from `miracl/miracl`,
  passages from `miracl/miracl-corpus`. License: both dataset cards declare `apache-2.0`. The passages
  are Wikipedia text (CC BY-SA); passage text was not committed. MIRACL query text (apache-2.0) and Wikipedia
  titles are committed in `results/segment-eval/raw`.
- Languages: en, ko, ja, zh, ar, ru, es, de, fr, hi, th.
- Subset (script: `scripts/prep_miracl.py`, seed 42): queries come from the dev and train topic files
  (nothing is trained, so train topics are fair game) and need at least one relevant judgment; a seeded
  shuffle keeps up to 1000. The corpus holds every judged passage of those queries (relevant and
  judged non-relevant, which are the hard negatives) plus a seeded reservoir sample of the rest of the
  language's corpus, 35,000 passages in total. German has only 305 dev queries.

| lang | queries | judged passages (relevant + judged non-relevant) | filler passages | corpus | passages in the full MIRACL corpus |
|---|---|---|---|---|---|
| ar | 1000 | 8105 | 26895 | 35000 | 2,061,414 |
| de | 305 | 3103 | 31897 | 35000 | 15,866,222 |
| en | 1000 | 9719 | 25281 | 35000 | 32,893,221 |
| es | 1000 | 9833 | 25167 | 35000 | 10,373,953 |
| fr | 1000 | 9754 | 25246 | 35000 | 14,636,953 |
| hi | 1000 | 9254 | 25746 | 35000 | 506,264 |
| ja | 1000 | 9476 | 25524 | 35000 | 6,953,614 |
| ko | 1000 | 11864 | 23136 | 35000 | 1,486,752 |
| ru | 1000 | 7580 | 27420 | 35000 | 9,543,918 |
| th | 1000 | 6803 | 28197 | 35000 | 542,166 |
| zh | 1000 | 9264 | 25736 | 35000 | 4,934,368 |

Caveats of the subset: the corpus is 15 to 940 times smaller than the full MIRACL corpus, so absolute
scores are not comparable with published numbers (they are higher); relative comparisons between
lexical systems on identical data are what this is for. Filler passages that happen to be relevant but
unjudged count against every system equally. Only n >= 100 languages are used without a flag; every
language here has n >= 305.

Technical-docs set (not committed, kept outside git because it contains private project text): the
Scheherazade README plus the top-level Markdown files of a private docs folder, split into heading
sections by the production extractor (4,019 sections, Korean and English with many code identifiers).
Queries: 300 sentences taken verbatim from random sections (easy lexical-copy queries), and 28 Korean
and 28 English hand-written paraphrase questions with hand-picked gold sections. n = 28 is LOW
CONFIDENCE; the hand-written gold lists may miss other sections that also answer the question.

## Systems

See `README.md` for the full list. A is the shipped implementation driven through
`sch_store::Store`. B is plain `unicode61` with the query split into terms by the benchmark (OR); B_nat
hands whole whitespace-delimited words to FTS5, which is what a developer writing the obvious query
would get (a word that FTS5 splits into several tokens becomes a phrase). B_nat is the fair "plain
FTS5" baseline; B is kept because it isolates the effect of splitting terms yourself. C and C3 are the
trigram tokenizer. D is the Lucene `CJKBigramFilter` approach; DT adds Thai and token-character marks;
S is A plus DT's transforms; S2 is S with identifier expansion restricted to all-ASCII tokens.
E_* are reciprocal-rank fusions.

Metrics: MRR@10, nDCG@10 (binary gain), Recall@10, Recall@100, implemented from the definitions in
`src/metrics.rs` and checked on hand-computed cases (nDCG for relevant passages at ranks 2 and 4 with two
relevant in total = 1.0616063 / 1.6309298 = 0.6509209). Intervals are 95% percentile bootstrap over
queries (2,000 resamples, fixed seed); "Δ vs A" is the paired bootstrap of the difference and `*` marks an
interval that excludes zero.

## Headline

Macro average over the 11 languages (each language weighs the same):

Mean of the per-language means (each language weighs the same).

| system | MRR@10 | nDCG@10 | Recall@10 | Recall@100 |
|---|---|---|---|---|
| A | 0.425 | 0.432 | 0.584 | 0.743 |
| B | 0.402 | 0.402 | 0.539 | 0.707 |
| B_nat | 0.406 | 0.405 | 0.539 | 0.688 |
| B_and | 0.037 | 0.023 | 0.022 | 0.025 |
| B_pfx | 0.412 | 0.418 | 0.565 | 0.727 |
| B_marks | 0.418 | 0.420 | 0.563 | 0.714 |
| B_rd0 | 0.400 | 0.400 | 0.536 | 0.706 |
| B_rd2 | 0.402 | 0.402 | 0.539 | 0.707 |
| C | 0.405 | 0.412 | 0.562 | 0.711 |
| C3 | 0.508 | 0.517 | 0.700 | 0.899 |
| D | 0.482 | 0.488 | 0.660 | 0.870 |
| DT | 0.519 | 0.527 | 0.711 | 0.915 |
| S | 0.516 | 0.529 | 0.719 | 0.922 |
| S2 | 0.522 | 0.536 | 0.728 | 0.926 |
| E_A+DT | 0.521 | 0.528 | 0.714 | 0.930 |
| E_A+C3 | 0.513 | 0.521 | 0.707 | 0.921 |
| E_DT+C3 | 0.528 | 0.537 | 0.725 | 0.952 |
| E_A+DT+C3 | 0.522 | 0.535 | 0.727 | 0.951 |
| E_S+C3 | 0.527 | 0.537 | 0.724 | 0.950 |
| E_S2+C3 | 0.528 | 0.539 | 0.728 | 0.953 |

The shipped tokenizer (A) fails for Chinese and Japanese, loses a fifth to a quarter of the achievable score in
Korean and Thai, trails in Hindi, and is fine for the space-delimited alphabetic languages. S2 repairs
all of the failures without hurting any language:

Paired differences in nDCG@10 and Recall@100; `*` = interval excludes zero.

| language | comparison | Δ nDCG@10 | Δ Recall@100 |
|---|---|---|---|
| ar | S2 vs A | +0.002 [-0.001, +0.005] | +0.000 [-0.003, +0.003] |
| ar | E_S2+C3 vs S2 | +0.042 [+0.032, +0.051] * | +0.059 [+0.046, +0.072] * |
| ar | E_S2+C3 vs A | +0.044 [+0.034, +0.053] * | +0.059 [+0.047, +0.072] * |
| de | S2 vs A | +0.000 [-0.003, +0.004] | -0.000 [-0.005, +0.005] |
| de | E_S2+C3 vs S2 | +0.036 [+0.017, +0.055] * | +0.041 [+0.017, +0.067] * |
| de | E_S2+C3 vs A | +0.036 [+0.017, +0.055] * | +0.041 [+0.018, +0.066] * |
| en | S2 vs A | +0.001 [-0.001, +0.002] | -0.000 [-0.001, +0.000] |
| en | E_S2+C3 vs S2 | +0.002 [-0.007, +0.012] | +0.006 [+0.002, +0.012] * |
| en | E_S2+C3 vs A | +0.003 [-0.006, +0.012] | +0.006 [+0.001, +0.012] * |
| es | S2 vs A | +0.000 [-0.001, +0.001] | -0.000 [-0.001, +0.001] |
| es | E_S2+C3 vs S2 | +0.016 [+0.006, +0.025] * | +0.038 [+0.028, +0.048] * |
| es | E_S2+C3 vs A | +0.016 [+0.006, +0.026] * | +0.038 [+0.028, +0.047] * |
| fr | S2 vs A | +0.002 [-0.000, +0.005] | +0.001 [+0.000, +0.003] |
| fr | E_S2+C3 vs S2 | +0.012 [+0.002, +0.022] * | +0.033 [+0.023, +0.044] * |
| fr | E_S2+C3 vs A | +0.014 [+0.004, +0.025] * | +0.034 [+0.025, +0.045] * |
| hi | S2 vs A | +0.060 [+0.042, +0.079] * | +0.047 [+0.029, +0.064] * |
| hi | E_S2+C3 vs S2 | +0.019 [+0.010, +0.029] * | +0.029 [+0.019, +0.040] * |
| hi | E_S2+C3 vs A | +0.079 [+0.061, +0.097] * | +0.076 [+0.060, +0.092] * |
| ja | S2 vs A | +0.438 [+0.415, +0.460] * | +0.673 [+0.642, +0.702] * |
| ja | E_S2+C3 vs S2 | -0.044 [-0.055, -0.034] * | -0.002 [-0.007, +0.003] |
| ja | E_S2+C3 vs A | +0.393 [+0.369, +0.416] * | +0.671 [+0.641, +0.701] * |
| ko | S2 vs A | +0.127 [+0.109, +0.145] * | +0.240 [+0.217, +0.266] * |
| ko | E_S2+C3 vs S2 | -0.062 [-0.073, -0.050] * | -0.007 [-0.013, -0.001] * |
| ko | E_S2+C3 vs A | +0.065 [+0.047, +0.083] * | +0.233 [+0.210, +0.259] * |
| ru | S2 vs A | +0.013 [+0.004, +0.023] * | +0.002 [-0.005, +0.009] |
| ru | E_S2+C3 vs S2 | +0.028 [+0.017, +0.039] * | +0.072 [+0.058, +0.086] * |
| ru | E_S2+C3 vs A | +0.041 [+0.029, +0.054] * | +0.074 [+0.060, +0.088] * |
| th | S2 vs A | +0.127 [+0.103, +0.151] * | +0.208 [+0.182, +0.236] * |
| th | E_S2+C3 vs S2 | +0.044 [+0.036, +0.053] * | +0.029 [+0.019, +0.040] * |
| th | E_S2+C3 vs A | +0.171 [+0.149, +0.194] * | +0.237 [+0.213, +0.263] * |
| zh | S2 vs A | +0.377 [+0.357, +0.398] * | +0.844 [+0.823, +0.864] * |
| zh | E_S2+C3 vs S2 | -0.059 [-0.069, -0.050] * | -0.004 [-0.008, -0.001] * |
| zh | E_S2+C3 vs A | +0.318 [+0.298, +0.340] * | +0.840 [+0.818, +0.860] * |

## Per-metric tables, per language

Cells are mean [95% CI]. Full tables for every system, with the paired deltas, are in
`results/miracl-report.md`.

#### MRR@10

| lang | n | A | B | B_nat | C | C3 | D | S2 | E_S2+C3 |
|---|---|---|---|---|---|---|---|---|---|
| ar | 1000 | 0.609 [0.585, 0.635] | 0.614 [0.589, 0.639] | 0.614 [0.589, 0.640] | 0.620 [0.595, 0.645] | 0.648 [0.624, 0.671] | 0.614 [0.589, 0.639] | 0.613 [0.589, 0.640] | 0.651 [0.626, 0.676] |
| de | 305 | 0.454 [0.413, 0.497] | 0.439 [0.397, 0.480] | 0.430 [0.388, 0.472] | 0.460 [0.418, 0.502] | 0.497 [0.454, 0.540] | 0.439 [0.397, 0.480] | 0.455 [0.414, 0.498] | 0.497 [0.454, 0.540] |
| en | 1000 | 0.547 [0.525, 0.572] | 0.543 [0.520, 0.566] | 0.542 [0.519, 0.566] | 0.536 [0.513, 0.560] | 0.537 [0.514, 0.562] | 0.543 [0.520, 0.566] | 0.546 [0.524, 0.570] | 0.556 [0.534, 0.580] |
| es | 1000 | 0.649 [0.626, 0.673] | 0.645 [0.621, 0.668] | 0.645 [0.621, 0.668] | 0.636 [0.611, 0.660] | 0.634 [0.609, 0.658] | 0.645 [0.621, 0.668] | 0.649 [0.625, 0.673] | 0.670 [0.647, 0.693] |
| fr | 1000 | 0.387 [0.365, 0.410] | 0.390 [0.369, 0.413] | 0.387 [0.365, 0.409] | 0.383 [0.361, 0.406] | 0.387 [0.365, 0.411] | 0.390 [0.369, 0.413] | 0.390 [0.368, 0.412] | 0.408 [0.385, 0.430] |
| hi | 1000 | 0.475 [0.451, 0.501] | 0.249 [0.226, 0.271] | 0.509 [0.483, 0.535] | 0.520 [0.495, 0.546] | 0.544 [0.519, 0.571] | 0.249 [0.226, 0.271] | 0.529 [0.503, 0.554] | 0.553 [0.528, 0.579] |
| ja | 1000 | 0.122 [0.105, 0.140] | 0.130 [0.112, 0.148] | 0.020 [0.013, 0.029] | 0.102 [0.086, 0.118] | 0.461 [0.436, 0.485] | 0.536 [0.511, 0.560] | 0.536 [0.511, 0.559] | 0.495 [0.470, 0.519] |
| ko | 1000 | 0.413 [0.385, 0.440] | 0.405 [0.378, 0.433] | 0.404 [0.378, 0.432] | 0.369 [0.342, 0.395] | 0.395 [0.369, 0.421] | 0.516 [0.489, 0.542] | 0.516 [0.489, 0.542] | 0.454 [0.427, 0.481] |
| ru | 1000 | 0.569 [0.542, 0.594] | 0.482 [0.457, 0.510] | 0.578 [0.552, 0.604] | 0.510 [0.482, 0.536] | 0.593 [0.567, 0.618] | 0.482 [0.457, 0.510] | 0.584 [0.557, 0.609] | 0.606 [0.580, 0.631] |
| th | 1000 | 0.436 [0.411, 0.463] | 0.518 [0.493, 0.545] | 0.333 [0.309, 0.360] | 0.305 [0.282, 0.330] | 0.595 [0.570, 0.620] | 0.517 [0.492, 0.545] | 0.555 [0.531, 0.581] | 0.598 [0.574, 0.623] |
| zh | 1000 | 0.012 [0.007, 0.018] | 0.012 [0.007, 0.018] | 0.003 [0.000, 0.006] | 0.009 [0.004, 0.014] | 0.293 [0.270, 0.318] | 0.371 [0.348, 0.396] | 0.371 [0.348, 0.395] | 0.326 [0.303, 0.350] |

#### nDCG@10

| lang | n | A | B | B_nat | C | C3 | D | S2 | E_S2+C3 |
|---|---|---|---|---|---|---|---|---|---|
| ar | 1000 | 0.623 [0.601, 0.645] | 0.621 [0.599, 0.643] | 0.621 [0.600, 0.643] | 0.637 [0.616, 0.659] | 0.678 [0.658, 0.697] | 0.621 [0.599, 0.643] | 0.625 [0.603, 0.647] | 0.667 [0.646, 0.687] |
| de | 305 | 0.473 [0.440, 0.505] | 0.434 [0.399, 0.467] | 0.427 [0.391, 0.460] | 0.483 [0.448, 0.514] | 0.502 [0.469, 0.535] | 0.434 [0.399, 0.467] | 0.473 [0.440, 0.506] | 0.510 [0.477, 0.541] |
| en | 1000 | 0.579 [0.562, 0.598] | 0.574 [0.555, 0.592] | 0.571 [0.553, 0.589] | 0.569 [0.551, 0.588] | 0.559 [0.540, 0.578] | 0.574 [0.555, 0.592] | 0.580 [0.562, 0.598] | 0.582 [0.564, 0.601] |
| es | 1000 | 0.617 [0.599, 0.636] | 0.600 [0.581, 0.618] | 0.600 [0.581, 0.618] | 0.600 [0.580, 0.619] | 0.585 [0.567, 0.605] | 0.600 [0.581, 0.618] | 0.617 [0.599, 0.636] | 0.633 [0.616, 0.652] |
| fr | 1000 | 0.442 [0.424, 0.460] | 0.434 [0.416, 0.452] | 0.427 [0.409, 0.445] | 0.434 [0.416, 0.453] | 0.430 [0.413, 0.450] | 0.434 [0.416, 0.452] | 0.444 [0.426, 0.463] | 0.456 [0.438, 0.474] |
| hi | 1000 | 0.474 [0.453, 0.497] | 0.241 [0.221, 0.261] | 0.516 [0.494, 0.537] | 0.528 [0.506, 0.549] | 0.544 [0.522, 0.565] | 0.241 [0.221, 0.261] | 0.535 [0.514, 0.557] | 0.554 [0.532, 0.575] |
| ja | 1000 | 0.134 [0.117, 0.152] | 0.142 [0.125, 0.160] | 0.021 [0.014, 0.029] | 0.112 [0.097, 0.129] | 0.493 [0.472, 0.514] | 0.572 [0.551, 0.591] | 0.571 [0.551, 0.591] | 0.527 [0.506, 0.548] |
| ko | 1000 | 0.381 [0.357, 0.405] | 0.374 [0.350, 0.398] | 0.373 [0.349, 0.398] | 0.342 [0.318, 0.366] | 0.387 [0.362, 0.410] | 0.508 [0.485, 0.532] | 0.508 [0.485, 0.532] | 0.446 [0.422, 0.470] |
| ru | 1000 | 0.559 [0.537, 0.581] | 0.461 [0.437, 0.485] | 0.558 [0.536, 0.581] | 0.486 [0.463, 0.509] | 0.600 [0.578, 0.622] | 0.461 [0.437, 0.485] | 0.573 [0.550, 0.595] | 0.600 [0.578, 0.622] |
| th | 1000 | 0.451 [0.427, 0.476] | 0.531 [0.508, 0.556] | 0.342 [0.320, 0.367] | 0.331 [0.309, 0.355] | 0.622 [0.601, 0.643] | 0.531 [0.508, 0.556] | 0.578 [0.556, 0.600] | 0.622 [0.601, 0.643] |
| zh | 1000 | 0.014 [0.009, 0.020] | 0.015 [0.010, 0.021] | 0.003 [0.000, 0.006] | 0.011 [0.006, 0.016] | 0.288 [0.269, 0.309] | 0.391 [0.371, 0.412] | 0.391 [0.371, 0.412] | 0.332 [0.312, 0.354] |

#### Recall@10

| lang | n | A | B | B_nat | C | C3 | D | S2 | E_S2+C3 |
|---|---|---|---|---|---|---|---|---|---|
| ar | 1000 | 0.789 [0.766, 0.812] | 0.779 [0.755, 0.802] | 0.779 [0.756, 0.802] | 0.813 [0.791, 0.835] | 0.876 [0.858, 0.893] | 0.779 [0.755, 0.802] | 0.788 [0.766, 0.811] | 0.845 [0.825, 0.865] |
| de | 305 | 0.702 [0.659, 0.742] | 0.629 [0.585, 0.671] | 0.616 [0.571, 0.661] | 0.709 [0.667, 0.748] | 0.712 [0.671, 0.753] | 0.629 [0.585, 0.671] | 0.701 [0.658, 0.741] | 0.737 [0.697, 0.775] |
| en | 1000 | 0.823 [0.804, 0.842] | 0.814 [0.794, 0.833] | 0.807 [0.787, 0.827] | 0.808 [0.787, 0.828] | 0.788 [0.768, 0.809] | 0.814 [0.794, 0.833] | 0.826 [0.806, 0.844] | 0.820 [0.802, 0.839] |
| es | 1000 | 0.759 [0.739, 0.777] | 0.728 [0.708, 0.748] | 0.728 [0.708, 0.747] | 0.734 [0.715, 0.754] | 0.712 [0.692, 0.733] | 0.728 [0.708, 0.748] | 0.760 [0.740, 0.778] | 0.772 [0.754, 0.791] |
| fr | 1000 | 0.727 [0.703, 0.750] | 0.701 [0.677, 0.725] | 0.683 [0.658, 0.708] | 0.718 [0.693, 0.742] | 0.685 [0.661, 0.710] | 0.701 [0.677, 0.724] | 0.727 [0.703, 0.750] | 0.736 [0.712, 0.759] |
| hi | 1000 | 0.636 [0.610, 0.662] | 0.333 [0.307, 0.360] | 0.699 [0.674, 0.724] | 0.716 [0.691, 0.740] | 0.720 [0.694, 0.744] | 0.333 [0.307, 0.360] | 0.722 [0.698, 0.746] | 0.734 [0.709, 0.757] |
| ja | 1000 | 0.207 [0.182, 0.231] | 0.214 [0.190, 0.240] | 0.029 [0.020, 0.041] | 0.172 [0.148, 0.196] | 0.722 [0.696, 0.746] | 0.807 [0.786, 0.827] | 0.807 [0.786, 0.827] | 0.757 [0.733, 0.780] |
| ko | 1000 | 0.462 [0.434, 0.490] | 0.453 [0.425, 0.481] | 0.451 [0.424, 0.479] | 0.424 [0.396, 0.451] | 0.486 [0.457, 0.513] | 0.631 [0.605, 0.657] | 0.631 [0.605, 0.657] | 0.562 [0.533, 0.588] |
| ru | 1000 | 0.704 [0.680, 0.729] | 0.570 [0.543, 0.597] | 0.682 [0.657, 0.708] | 0.604 [0.577, 0.630] | 0.765 [0.743, 0.787] | 0.570 [0.543, 0.597] | 0.712 [0.688, 0.736] | 0.752 [0.729, 0.774] |
| th | 1000 | 0.592 [0.565, 0.621] | 0.682 [0.656, 0.709] | 0.450 [0.421, 0.480] | 0.470 [0.441, 0.499] | 0.807 [0.785, 0.829] | 0.682 [0.656, 0.709] | 0.747 [0.723, 0.771] | 0.800 [0.777, 0.822] |
| zh | 1000 | 0.022 [0.014, 0.031] | 0.025 [0.016, 0.035] | 0.004 [0.001, 0.008] | 0.017 [0.010, 0.026] | 0.423 [0.396, 0.451] | 0.589 [0.562, 0.616] | 0.590 [0.563, 0.616] | 0.498 [0.471, 0.525] |

#### Recall@100

| lang | n | A | B | B_nat | C | C3 | D | S2 | E_S2+C3 |
|---|---|---|---|---|---|---|---|---|---|
| ar | 1000 | 0.919 [0.903, 0.934] | 0.914 [0.898, 0.929] | 0.914 [0.898, 0.929] | 0.928 [0.913, 0.943] | 0.972 [0.962, 0.982] | 0.914 [0.898, 0.929] | 0.919 [0.904, 0.934] | 0.978 [0.969, 0.986] |
| de | 305 | 0.893 [0.861, 0.919] | 0.842 [0.806, 0.877] | 0.837 [0.799, 0.872] | 0.890 [0.859, 0.917] | 0.900 [0.871, 0.930] | 0.842 [0.806, 0.877] | 0.892 [0.862, 0.919] | 0.933 [0.909, 0.957] |
| en | 1000 | 0.967 [0.956, 0.976] | 0.963 [0.952, 0.973] | 0.960 [0.949, 0.970] | 0.961 [0.950, 0.971] | 0.949 [0.937, 0.961] | 0.963 [0.952, 0.973] | 0.966 [0.956, 0.976] | 0.973 [0.963, 0.981] |
| es | 1000 | 0.932 [0.920, 0.943] | 0.912 [0.899, 0.925] | 0.912 [0.898, 0.925] | 0.919 [0.906, 0.932] | 0.936 [0.925, 0.947] | 0.912 [0.899, 0.925] | 0.932 [0.919, 0.943] | 0.969 [0.962, 0.976] |
| fr | 1000 | 0.938 [0.924, 0.950] | 0.918 [0.902, 0.931] | 0.898 [0.881, 0.913] | 0.924 [0.909, 0.938] | 0.929 [0.914, 0.943] | 0.918 [0.902, 0.931] | 0.939 [0.925, 0.951] | 0.972 [0.963, 0.980] |
| hi | 1000 | 0.880 [0.862, 0.899] | 0.584 [0.556, 0.613] | 0.912 [0.896, 0.928] | 0.915 [0.900, 0.931] | 0.934 [0.920, 0.948] | 0.584 [0.556, 0.613] | 0.927 [0.912, 0.942] | 0.956 [0.945, 0.968] |
| ja | 1000 | 0.291 [0.262, 0.320] | 0.269 [0.241, 0.299] | 0.033 [0.023, 0.045] | 0.248 [0.220, 0.278] | 0.893 [0.874, 0.910] | 0.963 [0.953, 0.972] | 0.963 [0.953, 0.973] | 0.962 [0.951, 0.971] |
| ko | 1000 | 0.704 [0.676, 0.728] | 0.686 [0.660, 0.711] | 0.683 [0.657, 0.709] | 0.637 [0.609, 0.665] | 0.817 [0.795, 0.838] | 0.944 [0.931, 0.957] | 0.944 [0.931, 0.956] | 0.937 [0.923, 0.950] |
| ru | 1000 | 0.889 [0.872, 0.906] | 0.777 [0.754, 0.801] | 0.874 [0.855, 0.891] | 0.796 [0.774, 0.818] | 0.936 [0.922, 0.949] | 0.777 [0.754, 0.801] | 0.891 [0.874, 0.908] | 0.963 [0.951, 0.973] |
| th | 1000 | 0.737 [0.711, 0.762] | 0.882 [0.863, 0.900] | 0.542 [0.512, 0.573] | 0.587 [0.557, 0.617] | 0.970 [0.960, 0.980] | 0.882 [0.863, 0.900] | 0.945 [0.930, 0.958] | 0.974 [0.965, 0.983] |
| zh | 1000 | 0.029 [0.020, 0.040] | 0.028 [0.018, 0.038] | 0.004 [0.001, 0.008] | 0.020 [0.012, 0.030] | 0.654 [0.626, 0.683] | 0.873 [0.855, 0.892] | 0.873 [0.855, 0.891] | 0.869 [0.850, 0.888] |

#### Share of queries with no relevant passage in the top 100

| lang | A | B_nat | C3 | S2 | E_S2+C3 |
|---|---|---|---|---|---|
| ar | 5.2% | 5.5% | 2.3% | 5.3% | 1.6% |
| de | 5.2% | 8.9% | 5.2% | 5.2% | 3.0% |
| en | 2.1% | 2.3% | 3.0% | 2.1% | 1.6% |
| es | 1.6% | 2.3% | 1.5% | 1.6% | 0.4% |
| fr | 3.4% | 6.0% | 4.5% | 3.3% | 1.3% |
| hi | 7.8% | 6.4% | 4.4% | 4.6% | 2.9% |
| ja | 70.4% | 96.5% | 7.8% | 2.3% | 2.3% |
| ko | 19.8% | 20.6% | 12.1% | 3.6% | 3.7% |
| ru | 6.6% | 7.7% | 4.3% | 6.7% | 2.4% |
| th | 22.6% | 42.4% | 2.3% | 4.0% | 1.9% |
| zh | 97.1% | 99.6% | 27.8% | 8.0% | 8.4% |


## How A fails, by language family

Reproduced in unit tests (`systems.rs`): with the shipped index, `东京是日本的首都` is found by the whole
run and by its first word (prefix matching rescues a word that starts the run: `东京`), but a word that
is not at the start of the run (`首都`, `日本`) returns nothing. The same holds for Japanese
(`東京は日本の首都です`) and Thai (`เมืองหลวง`, `ประเทศไทย` inside `กรุงเทพเป็นเมืองหลวงของประเทศไทย`).
`unicode61` has no word segmentation: a run of Han, kana or Thai letters is one token.

- Chinese, Japanese (unsegmented scripts): A finds no relevant passage in the top 100 for 97.1% (zh)
  and 70.4% (ja) of queries. nDCG@10 0.014 (zh) and 0.134 (ja) against 0.391 and 0.571 for S2.
  Plain unicode61 and B_nat are equally broken; only a character-bigram or trigram index works.
  Example misses (MIRACL queries): `台湾有哪些电视台？`, `北洋军阀的领袖有谁？`, `云南有哪些特有鸟类？`,
  `ポケモンGOを開発した会社は何？`, `日本ボクシングコミッションが設立したのはいつ`.
- Korean (agglutinative, space-delimited): `수도` does not match `수도입니다` without a prefix; A has prefix
  matching so it is not broken, but a suffix or an infix word is still unreachable. A misses 19.8% of
  queries entirely (S2: 3.6%); nDCG@10 0.381 against 0.508. Prefix matching alone (B_pfx) adds only
  +0.008 over plain; the gain is from bigrams. Examples: `e스포츠란?`, `영양실조의 증상은?`.
- Thai (no spaces, combining tone marks): A is worse than plain unicode61 (0.451 vs 0.531 for B) and
  misses 22.6% of queries. Two causes. `unicode61` treats Thai vowel and tone marks (category Mn) as
  separators, so words shatter into fragments; and `expand_identifiers` appends further mark-split
  fragments to Thai tokens (pinned by a test; S, which differs from S2 only by the ASCII restriction,
  is 0.022 nDCG@10 below S2 in Thai). Bigrams plus `categories 'L* N* Co M*'` give 0.578.
- Hindi (Devanagari, combining vowel signs): the default tokenizer splits words at the signs (B: 0.241),
  and A is rescued by treating whole words as phrases (0.474); plain whole-word phrases already do
  better (B_nat 0.516), and S2 reaches 0.535. Examples A misses: `साइकिलिंग का खेल परिसर क्या कहलाता है?`.
- Cyrillic: 486 combining acute accents (stress marks) occur inside the Russian queries. A query split
  at the mark loses the word (B 0.461 vs B_nat 0.558); A survives because its prefix match rescues the first
  fragment (0.559), S2 0.573.
- Arabic, German, French, Spanish, English (Latin/Arabic scripts with spaces): A is fine, within +-0.003
  nDCG@10 of S2. Prefix matching in A is a real gain over plain whole words:
  nDCG@10 over B_nat: de +0.046, es +0.017, fr +0.015, none in ru (0.558 vs 0.559). Trigrams help
  morphologically rich languages (ar +0.054, ru +0.041, hi +0.070 over A; de +0.028 is not significant)
  and hurt English (-0.020) and Spanish (-0.031).

`remove_diacritics` (SQLite default 1) matters little but never hurts: against the default,
`remove_diacritics 0` loses 0.006 to 0.011 nDCG@10 in es, fr and ru and is neutral in de, ar and the
non-Latin languages; level 2 is identical to level 1 on this data (it differs only for rare
codepoints with several stacked diacritics). Keep the default. Marks as token characters (`B_marks`)
matter for Hindi and Thai and are catastrophic for Thai without bigrams (0.331), so they must only be
used together with the bigram transform:

Paired difference of each variant minus B (default `remove_diacritics 1`, no prefix, default token categories); `*` = interval excludes zero.

| language | variant | Δ nDCG@10 | Δ Recall@100 |
|---|---|---|---|
| ar | B_nat | +0.000 [-0.001, +0.002] | -0.000 [-0.002, +0.001] |
| ar | B_pfx | +0.005 [-0.003, +0.013] | +0.007 [+0.000, +0.014] * |
| ar | B_marks | +0.003 [-0.001, +0.007] | -0.001 [-0.003, +0.001] |
| ar | B_rd0 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| ar | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| de | B_nat | -0.008 [-0.018, +0.000] | -0.006 [-0.012, -0.001] * |
| de | B_pfx | +0.043 [+0.021, +0.064] * | +0.049 [+0.024, +0.077] * |
| de | B_marks | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| de | B_rd0 | -0.000 [-0.004, +0.003] | +0.000 [+0.000, +0.000] |
| de | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| en | B_nat | -0.003 [-0.007, +0.001] | -0.003 [-0.006, -0.000] * |
| en | B_pfx | +0.007 [-0.001, +0.016] | +0.002 [-0.004, +0.007] |
| en | B_marks | -0.000 [-0.001, +0.000] | +0.000 [+0.000, +0.000] |
| en | B_rd0 | -0.000 [-0.001, +0.000] | +0.000 [+0.000, +0.000] |
| en | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| es | B_nat | -0.000 [-0.001, +0.000] | -0.000 [-0.001, +0.000] |
| es | B_pfx | +0.018 [+0.010, +0.026] * | +0.019 [+0.010, +0.027] * |
| es | B_marks | +0.000 [-0.000, +0.001] | +0.000 [+0.000, +0.000] |
| es | B_rd0 | -0.010 [-0.015, -0.006] * | -0.002 [-0.006, +0.003] |
| es | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| fr | B_nat | -0.007 [-0.014, -0.000] * | -0.020 [-0.029, -0.011] * |
| fr | B_pfx | +0.011 [+0.001, +0.020] * | +0.020 [+0.010, +0.031] * |
| fr | B_marks | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| fr | B_rd0 | -0.006 [-0.011, -0.002] * | -0.007 [-0.012, -0.003] * |
| fr | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| hi | B_nat | +0.275 [+0.253, +0.297] * | +0.328 [+0.298, +0.357] * |
| hi | B_pfx | -0.011 [-0.017, -0.004] * | -0.020 [-0.031, -0.010] * |
| hi | B_marks | +0.284 [+0.260, +0.307] * | +0.325 [+0.294, +0.352] * |
| hi | B_rd0 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| hi | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| ja | B_nat | -0.121 [-0.138, -0.105] * | -0.236 [-0.264, -0.210] * |
| ja | B_pfx | -0.007 [-0.014, +0.000] | +0.020 [+0.010, +0.031] * |
| ja | B_marks | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| ja | B_rd0 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| ja | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| ko | B_nat | -0.001 [-0.002, -0.000] * | -0.003 [-0.006, -0.001] * |
| ko | B_pfx | +0.008 [+0.001, +0.015] * | +0.020 [+0.011, +0.030] * |
| ko | B_marks | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| ko | B_rd0 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| ko | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| ru | B_nat | +0.098 [+0.081, +0.115] * | +0.096 [+0.077, +0.116] * |
| ru | B_pfx | +0.103 [+0.085, +0.121] * | +0.110 [+0.090, +0.131] * |
| ru | B_marks | +0.102 [+0.087, +0.119] * | +0.105 [+0.087, +0.124] * |
| ru | B_rd0 | -0.011 [-0.016, -0.007] * | -0.005 [-0.009, -0.001] * |
| ru | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| th | B_nat | -0.189 [-0.212, -0.166] * | -0.340 [-0.368, -0.310] * |
| th | B_pfx | -0.004 [-0.012, +0.004] | -0.005 [-0.014, +0.003] |
| th | B_marks | -0.200 [-0.224, -0.177] * | -0.347 [-0.376, -0.317] * |
| th | B_rd0 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| th | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| zh | B_nat | -0.012 [-0.018, -0.007] * | -0.024 [-0.034, -0.015] * |
| zh | B_pfx | -0.001 [-0.003, +0.002] | +0.002 [+0.000, +0.004] |
| zh | B_marks | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| zh | B_rd0 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |
| zh | B_rd2 | +0.000 [+0.000, +0.000] | +0.000 [+0.000, +0.000] |

## Cost

CPU time of the benchmark thread (`CLOCK_THREAD_CPUTIME_ID`), not wall clock: the host was running at a
load average above 30 on 4 cores, which made wall times meaningless. "FTS5 tables" is the size of the
FTS5 shadow tables from `dbstat`; A's whole database is larger because `Store` also keeps the section
text, the line table and the other indexes (compare the FTS5 column). Latency is per query for the top
100 results; A's figures include the snippet it builds for each hit. Fusion rows sum their components.
The 35,000-passage corpus and long natural-language questions (every non-stopword is OR-ed) make
these latencies much larger than a repository-sized docs index would see.

| lang | system | build s (CPU) | db MB | FTS5 tables MB | p50 ms | p95 ms |
|---|---|---|---|---|---|---|
| ar | A | 5.8 | 107 | 42 | 32.89 | 78.69 |
| ar | B_nat | 2.6 | 41 | 41 | 9.01 | 33.74 |
| ar | C3 | 3.2 | 75 | 75 | 26.20 | 68.63 |
| ar | DT | 3.7 | 41 | 41 | 9.70 | 42.15 |
| ar | S2 | 4.1 | 41 | 41 | 20.56 | 58.98 |
| ar | E_S2+C3 | 7.3 | 116 | 116 | 49.31 | 113.68 |
| de | A | 6.3 | 68 | 28 | 55.40 | 91.02 |
| de | B_nat | 0.9 | 27 | 27 | 24.91 | 42.53 |
| de | C3 | 4.4 | 67 | 64 | 117.89 | 274.62 |
| de | DT | 1.9 | 27 | 27 | 33.62 | 69.72 |
| de | S2 | 4.1 | 28 | 28 | 56.15 | 105.10 |
| de | E_S2+C3 | 8.5 | 95 | 92 | 177.32 | 356.15 |
| en | A | 4.4 | 76 | 30 | 58.12 | 93.60 |
| en | B_nat | 1.0 | 31 | 30 | 26.58 | 40.83 |
| en | C3 | 3.3 | 74 | 73 | 51.10 | 97.72 |
| en | DT | 1.0 | 31 | 30 | 27.84 | 41.34 |
| en | S2 | 2.9 | 31 | 31 | 43.82 | 77.61 |
| en | E_S2+C3 | 6.2 | 106 | 103 | 97.64 | 160.97 |
| es | A | 3.8 | 71 | 28 | 90.08 | 165.28 |
| es | B_nat | 0.9 | 29 | 28 | 33.08 | 48.10 |
| es | C3 | 4.3 | 70 | 68 | 92.59 | 206.34 |
| es | DT | 2.0 | 29 | 28 | 41.59 | 65.74 |
| es | S2 | 3.8 | 29 | 28 | 83.49 | 154.84 |
| es | E_S2+C3 | 8.1 | 99 | 96 | 185.81 | 315.39 |
| fr | A | 6.7 | 64 | 25 | 95.78 | 182.24 |
| fr | B_nat | 0.8 | 25 | 25 | 32.18 | 49.99 |
| fr | C3 | 3.3 | 62 | 59 | 73.69 | 137.15 |
| fr | DT | 1.4 | 25 | 25 | 44.29 | 70.33 |
| fr | S2 | 2.8 | 25 | 25 | 57.46 | 114.51 |
| fr | E_S2+C3 | 6.1 | 87 | 84 | 136.02 | 222.23 |
| hi | A | 5.6 | 179 | 77 | 475.88 | 1051.92 |
| hi | B_nat | 1.4 | 57 | 57 | 110.19 | 210.03 |
| hi | C3 | 4.0 | 95 | 94 | 41.04 | 81.82 |
| hi | DT | 2.2 | 58 | 57 | 36.19 | 57.71 |
| hi | S2 | 4.3 | 58 | 58 | 55.04 | 93.83 |
| hi | E_S2+C3 | 8.2 | 153 | 152 | 96.70 | 164.56 |
| ja | A | 3.7 | 107 | 60 | 0.09 | 2.02 |
| ja | B_nat | 1.2 | 39 | 37 | 0.03 | 0.08 |
| ja | C3 | 5.3 | 63 | 62 | 3.00 | 14.85 |
| ja | DT | 3.4 | 66 | 66 | 15.22 | 32.28 |
| ja | S2 | 3.8 | 66 | 66 | 17.80 | 37.94 |
| ja | E_S2+C3 | 9.0 | 129 | 128 | 20.76 | 51.97 |
| ko | A | 4.9 | 78 | 32 | 3.21 | 14.22 |
| ko | B_nat | 1.2 | 31 | 31 | 0.66 | 4.29 |
| ko | C3 | 5.1 | 58 | 56 | 0.79 | 3.73 |
| ko | DT | 2.7 | 44 | 43 | 6.09 | 27.50 |
| ko | S2 | 3.8 | 44 | 43 | 6.67 | 27.87 |
| ko | E_S2+C3 | 8.9 | 102 | 100 | 7.52 | 31.95 |
| ru | A | 6.3 | 113 | 43 | 46.20 | 94.14 |
| ru | B_nat | 1.8 | 42 | 42 | 5.37 | 22.78 |
| ru | C3 | 3.7 | 81 | 80 | 72.62 | 159.46 |
| ru | DT | 2.5 | 42 | 42 | 7.73 | 33.42 |
| ru | S2 | 3.3 | 42 | 42 | 16.76 | 51.88 |
| ru | E_S2+C3 | 7.0 | 124 | 123 | 91.83 | 186.43 |
| th | A | 9.1 | 209 | 106 | 43.67 | 153.18 |
| th | B_nat | 1.9 | 64 | 63 | 0.72 | 3.89 |
| th | C3 | 6.0 | 97 | 97 | 72.34 | 161.88 |
| th | DT | 6.5 | 139 | 138 | 219.76 | 525.29 |
| th | S2 | 6.0 | 139 | 138 | 203.30 | 476.51 |
| th | E_S2+C3 | 12.0 | 236 | 234 | 276.42 | 610.29 |
| zh | A | 2.6 | 76 | 42 | 0.05 | 0.07 |
| zh | B_nat | 0.9 | 28 | 27 | 0.03 | 0.07 |
| zh | C3 | 4.2 | 55 | 54 | 0.43 | 1.15 |
| zh | DT | 3.1 | 48 | 48 | 1.90 | 5.49 |
| zh | S2 | 3.2 | 48 | 48 | 2.99 | 6.69 |
| zh | E_S2+C3 | 7.5 | 103 | 102 | 3.48 | 7.84 |


Thai is the cost outlier: bigrams of a script with no spaces are extremely common, so a query OR-ing
many of them touches almost every passage (S2 p50 about 200 ms against 44 ms for A on 35,000
passages). Korean costs about 2x A's latency per query (6.7 vs 3.2 ms p50) and Chinese and Japanese
cost more only because A returns almost nothing (S2 p50: 3.0 ms zh, 17.8 ms ja). For the other
languages S2's p50 is 0.1x to 1.0x A's, and its index build CPU time is 0.4x to 1.2x A's.

## Recommendation

Ship S2: one index, three changes, no fusion. (Shipped in 0.6.0; see "Shipped code path" at the end.)

1. Index and query text go through a bigram pass: every run of Han, Hiragana, Katakana, Hangul or Thai
   characters is replaced by its overlapping bigrams (`ABC` -> `AB BC`, a lone character stays a
   unigram), exactly as Lucene's `CJKBigramFilter` does (`crates/sch-docs/src/scripts.rs`, `bigram_runs`; the file was `src/tokenize.rs` of this crate when the numbers below were measured). Query terms
   keep the existing OR and 2+ character prefix matching.
2. Declare the table `tokenize = "unicode61 categories 'L* N* Co M*'"` (`crates/sch-store/src/docs.rs:32`;
   a schema version bump and a reindex are needed because `CREATE VIRTUAL TABLE IF NOT EXISTS` will not
   change an existing table) and make `query_terms` keep combining marks inside terms
   (`crates/sch-docs/src/tokens.rs:25-27` and the `!c.is_alphanumeric()` split at line 63): the marks option
   is only safe together with step 1, because without bigrams Thai becomes one token per run.
3. Apply `expand_identifiers` only to whitespace tokens that are entirely ASCII
   (`crates/sch-docs/src/tokens.rs:7-21`): code identifiers and paths are ASCII; for Thai and Devanagari
   the function currently appends mark-split fragments that pollute the index.

Expected effect on nDCG@10 (S2 minus A, 95% CI, from the table above): ja +0.438, zh +0.377, th +0.127,
ko +0.127, hi +0.060, ru +0.013, ar +0.002, de 0.000, en +0.001, es 0.000, fr +0.002; recall@100
gains of +0.67 (ja), +0.84 (zh), +0.24 (ko), +0.21 (th), +0.05 (hi). The alphabetic languages do not move
because S2 equals A there up to the marks option. Macro nDCG@10 0.432 -> 0.536.

Not recommended as the default: fusing S2 with a trigram index (E_S2+C3). It adds +0.012 to +0.044
nDCG@10 and +0.03 to +0.07 recall@100 in ar, de, es, fr, ru, hi and th, but it loses 0.044 to 0.062
nDCG@10 in ja, ko and zh (recall@100 unchanged), doubles the index and roughly doubles latency. If
recall in alphabetic languages matters more than the cost, enable it only for corpora without
CJK/Thai text; the benchmark does not justify a per-language switch beyond that.

## What could not be measured

- LLM turn counts or any end-to-end agent behaviour; only passage retrieval with bm25.
- Code-and-docs mixtures at repository scale; the technical-docs set is one repository, 4,019
  sections, with n = 28 hand-written queries per language (LOW CONFIDENCE), and its gold lists are
  incomplete.
- Vocalized Arabic (MIRACL's Arabic text is unvocalized, so `remove_diacritics`/marks effects on harakat
  are untested), languages outside the 11, and Chinese script variants (traditional vs simplified).
- Wall-clock latency on a quiet machine (thread CPU time is reported instead), and query behaviour for
  corpora far larger or smaller than 35,000 passages.
- A query-time limit on the number of OR-ed bigram terms (a likely fix for Thai latency) was not tried.

## Failing queries for A (MIRACL public queries)

A found no relevant passage in its top 100; the other column shows the best rank another system gave (up to 3 per language, in file order).

### ar

- `أين تقع اوتاوا؟` — A: not in top 100; C3: rank 3
- `متى تأسست شركة الفابيت؟` — A: not in top 100; C3: rank 1
- `كم ع المسيحيون في الولايات المتحدة عام 2010؟` — A: not in top 100; C3: rank 3

A misses 52 of 1000 queries entirely (no relevant passage in the top 100).

### de

- `Wer hatte die Idee eines Aquädukts?` — A: not in top 100; C3: rank 7
- `Wie lange hält eine Skulptur an die aus Eis gemacht wurde?` — A: not in top 100; C3: rank 2
- `Wie lange lebt ein Kaktus?` — A: not in top 100; C3: rank 2

A misses 16 of 305 queries entirely (no relevant passage in the top 100).

### en

- `What type of government does Kazakhastan have?` — A: not in top 100; C3: rank 4
- `Where are Porsches manufactured?` — A: not in top 100; C3: rank 8
- `How big can tornados get?` — A: not in top 100; C3: rank 3

A misses 21 of 1000 queries entirely (no relevant passage in the top 100).

### es

- `¿Cuál es la situación de la industria cinematográfica en Sudamérica?` — A: not in top 100; C3: rank 2
- `¿Qué significan los términos botánicos cartáceos y glabros?` — A: not in top 100; C3: rank 1
- `¿Cómo se grababan las cintas de cassettes?` — A: not in top 100; C3: rank 1

A misses 16 of 1000 queries entirely (no relevant passage in the top 100).

### fr

- `Comment cultiver des agaves?` — A: not in top 100; C3: rank 3
- `Comment se forment les orages magnétiques terrestres?` — A: not in top 100; C3: rank 2
- `Quel pays du monde a le plus d’or?` — A: not in top 100; B_rd0: rank 9

A misses 34 of 1000 queries entirely (no relevant passage in the top 100).

### hi

- `साइकिलिंग का खेल परिसर क्या कहलाता है?` — A: not in top 100; C3: rank 1
- `मोटर-कार के निर्वातक में कौन-सी अविषी गैस रहती है?` — A: not in top 100; S: rank 2
- `सिक्किम भारत का अभिन्न अंग कब बना?` — A: not in top 100; B_marks: rank 5

A misses 78 of 1000 queries entirely (no relevant passage in the top 100).

### ja

- `発見された中で最大のクロトガリザメの大きさは？` — A: not in top 100; C3: rank 3
- `日本ボクシングコミッションが設立したのはいつ` — A: not in top 100; D: rank 1
- `ポケモンGOを開発した会社は何？` — A: not in top 100; D: rank 2

A misses 704 of 1000 queries entirely (no relevant passage in the top 100).

### ko

- `우크라이나에서 가장 큰 도시는 어디인가?` — A: not in top 100; S: rank 10
- `e스포츠란?` — A: not in top 100; S: rank 3
- `영양실조의 증상은?` — A: not in top 100; C3: rank 2

A misses 198 of 1000 queries entirely (no relevant passage in the top 100).

### ru

- `Сколько сезонов в сериале «У́лица» на март 2019?` — A: not in top 100; C3: rank 3
- `Сколько глаз было у мифического Циклопа?` — A: not in top 100; C3: rank 5
- `Какая протяженность Африки?` — A: not in top 100; C3: rank 1

A misses 66 of 1000 queries entirely (no relevant passage in the top 100).

### th

- `แนวโชเน็น คือแนวแบบใด ?` — A: not in top 100; C3: rank 1
- `กฎหมายรัฐธรรมนูญหมายถึงอะไร?` — A: not in top 100; B: rank 1
- `ประเทศไทย มีสถานที่ ที่ได้รับการขึ้นทะเบียนเป็นมรดกโลกกี่แห่ง?` — A: not in top 100; DT: rank 3

A misses 226 of 1000 queries entirely (no relevant passage in the top 100).

### zh

- `台湾有哪些电视台？` — A: not in top 100; D: rank 4
- `北洋军阀的领袖有谁？` — A: not in top 100; S: rank 1
- `云南有哪些特有鸟类？` — A: not in top 100; C3: rank 7

A misses 971 of 1000 queries entirely (no relevant passage in the top 100).

## Technical-docs set (numbers only)

nDCG@10 mean [95% CI]; the corpus and queries are not committed. n = 28 sets are LOW CONFIDENCE. "gen" queries are verbatim sentences of their gold section; "ko" and "en" are hand-written paraphrases.

| set | n | A | B | B_nat | B_pfx | C3 | D | S2 | E_S2+C3 |
|---|---|---|---|---|---|---|---|---|---|
| tech-en | 28 | 0.437 [0.278, 0.595] | 0.423 [0.268, 0.574] | 0.424 [0.262, 0.575] | 0.443 [0.284, 0.605] | 0.374 [0.235, 0.514] | 0.398 [0.239, 0.556] | 0.427 [0.270, 0.580] | 0.430 [0.271, 0.583] |
| tech-gen | 300 | 0.920 [0.893, 0.944] | 0.937 [0.913, 0.958] | 0.937 [0.914, 0.958] | 0.927 [0.901, 0.950] | 0.896 [0.869, 0.922] | 0.939 [0.915, 0.960] | 0.920 [0.894, 0.945] | 0.911 [0.884, 0.936] |
| tech-ko | 28 | 0.351 [0.200, 0.517] | 0.306 [0.168, 0.457] | 0.306 [0.168, 0.457] | 0.338 [0.187, 0.507] | 0.204 [0.071, 0.357] | 0.365 [0.218, 0.528] | 0.361 [0.208, 0.525] | 0.229 [0.099, 0.385] |

On the 300 lexical-copy queries S2 equals A (0.920 and 0.920); trigrams are lower (C3 0.896, -0.024 vs A, interval
excludes zero) and plain whole words or bigram-only D are slightly higher (D +0.019 vs A, interval excludes zero).
On the 28 hand-written Korean paraphrases S2 is +0.010 above A and C3 is far lower (0.204 against 0.351), the same
direction as MIRACL ko; on the 28 English paraphrases S2 is 0.010 below A. The 28-query differences are
all within noise (every paired nDCG@10 interval of S2, D and C3 against A contains zero). The technical-docs set therefore
shows no loss for S2 and no demonstrated gain; the evidence for S2 rests on MIRACL.

## Shipped code path (0.6.0)

S2 ships, with three differences from the frozen S2 system measured above:

1. Identifier expansion runs after the bigram pass (`prepare` in `crates/sch-docs/src/tokens.rs`), so an
   identifier written against CJK/Hangul/Thai text (`getUserName`을, 调用Store::open) is still split into
   its words; the frozen S2 expands first and loses them. MIRACL has almost no such text.
2. A query keeps at most 64 distinct bigram terms (the first ones, in query order).
3. Decomposed kana and other characters followed by combining marks of script Inherited stay one unit of a
   bigram run. Bigram terms get no prefix star (they are whole index tokens), and a lone CJK/Thai character
   is a prefix only when it is the entire query: starring lone characters inside a sentence (Korean
   particles) lowered Korean nDCG@10 from 0.5078 to 0.5013 and was reverted before this table was made.

The text transforms are `sch_docs::tokens` and `sch_docs::scripts`, used by `Store::commit_file_batch` and
`Store::search_doc_sections`; the frozen S2 system here still calls the old order through the same
functions (`expand_tokens`, `bigram_runs`), so A (shipped) and S2 (frozen) are no longer expected to
agree query by query. To check the production path rather than the benchmark's own FTS table, the MIRACL
subsets for en, ru, ja, zh, ko and th were downloaded again with `scripts/prep_miracl.py` (seed 42, 35,000
passages and 1000 queries per language) and `docbench run <dir> <out.json> <lang> <work> A` was run on the
final code. Means match the first-run S2 numbers within 0.001 in every language (ja +0.0002, ko +0.0008, th -0.0006, zh +0.0005, en -0.0006; ru, not re-run after the last change, 0.0000). The last change, applying the ASCII guard per word segment so identifiers next to full-width or typographic punctuation are expanded, moved nDCG@10 by +0.0006 ko, -0.0004 th, +0.0009 ja, +0.0003 zh, -0.0007 en (2 to 74 queries changed per language).

| lang | nDCG@10 0.5.0 | S2 in this file | shipped 0.6.0 | index CPU s 0.5.0 -> now | FTS MB 0.5.0 -> now | p50 ms 0.5.0 -> now | p95 ms 0.5.0 -> now |
|---|---|---|---|---|---|---|---|
| en | 0.579 | 0.580 | 0.579 | 4.4 -> 3.5 (0.79x) | 30 -> 30 | 58.1 -> 50.1 | 93.6 -> 78.7 |
| ru | 0.559 | 0.573 | 0.573 | 6.3 -> 3.5 (0.56x) | 43 -> 42 | 46.2 -> 28.8 | 94.1 -> 58.4 |
| ja | 0.134 | 0.571 | 0.572 | 3.7 -> 6.8 (1.86x) | 60 -> 65 | 0.1 -> 25.2 | 2.0 -> 41.8 |
| zh | 0.014 | 0.391 | 0.392 | 2.6 -> 4.7 (1.76x) | 42 -> 47 | 0.0 -> 4.5 | 0.1 -> 9.9 |
| ko | 0.381 | 0.508 | 0.509 | 4.9 -> 5.0 (1.00x) | 32 -> 43 | 3.2 -> 11.0 | 14.2 -> 32.2 |
| th | 0.451 | 0.578 | 0.577 | 9.1 -> 8.8 (0.96x) | 106 -> 138 | 43.7 -> 166.8 | 153.2 -> 317.6 |

The 0.5.0 and the 0.6.0 columns were measured hours apart on a shared host (load average 17 to 22), so cost
carries roughly +-30% noise (English and Russian, which the change should not move, differ by 0.73x and
0.51x in index CPU time for that reason). Query latency for ja, zh, ko and th rises because a bigram query
matches many more passages than the old query that matched almost none. hi, ar, de, es and fr were not
re-run; their numbers rest on the first run.

## Heading weight in the FTS ranking (measured, not shipped)

Question: does ranking a match in the heading path above a match in the body improve `search_documents`?
The FTS table holds one column, `content`, the identifier-expanded heading path followed by the body. The
candidate split it into `heading` and `body` and ranked with `bm25(fts_doc_sections, w, 1.0)`. This is my own
inference, not a port: KAG chunks carry a title field, and that is all the idea rests on; no KAG file
was read for a weight, and this crate does not claim KAG weights its title.

Method. A throwaway prototype (not committed; `index_columns` in `sch_docs::tokens`, a two-column table, `w` read
from an environment variable at query time) ran system A, the shipped path through
`Store::commit_file_batch` and `search_doc_sections`, over the MIRACL subsets of all 11 languages (prepared again with
`scripts/prep_miracl.py`, seed 42; the judged-passage counts match the table under "Data") and over two
technical-docs sets, for `w` in {1, 1.5, 2, 3, 5}. `w = 1` was run next to the unchanged 0.6.0 code on 7 of the 11
MIRACL sets (ar, en, hi, ja, ko, th, zh) and on the 2 technical-docs sets (9 sets; de, es, fr and ru were not): the per-query nDCG@10, MRR@10, Recall@10 and
Recall@100 are identical, so the split with `w = 1` is the shipped ranking. Differences against `w = 1` are paired,
per query; the interval is the 95% percentile bootstrap (2000 resamples, seed 20260) of the mean difference, computed
by a separate script that implements the same definitions as `docbench report`. `1.5` was added after seeing that
Hindi fell at 2 and was not in the set fixed in advance; treat it as exploratory.

The benchmark puts the passage title into `heading_path` (`systems.rs`, `item_for`), as the indexer does for a real
heading, with one difference that limits what MIRACL can say: a MIRACL title is a one-level Wikipedia article name
shared by every passage of that article, while a real `heading_path` is a chain (`Guide > Setup > Install`) whose
last element is specific to its section. Technical-docs sets (rebuilt for this run; not committed, they contain
private project text): 2,533 heading sections of the Scheherazade README, this file and the top-level Markdown files
of a private docs folder (Korean and English, many identifiers). `tech-gen`: 300 verbatim sentences of random sections,
gold = that section; these copy body text and so favour the body. `tech-title`: 300 queries equal to the last
heading element of a section whose title is unique, gold = that section; these favour the heading, are nearly
saturated (0.97) and are an upper bound for the benefit. Neither is a sample of real agent queries.

nDCG@10 at `w = 1`, then the paired difference (95% interval) at each weight; `*` marks an interval entirely below zero.

| set | n | w=1 | w=1.5 | w=2 | w=3 | w=5 |
|---|---|---|---|---|---|---|
| ar | 1000 | 0.6250 | +0.0014 [-0.0030,+0.0061] | +0.0028 [-0.0031,+0.0090] | +0.0047 [-0.0035,+0.0129] | +0.0003 [-0.0091,+0.0097] |
| de | 305 | 0.4743 | +0.0004 [-0.0069,+0.0075] | -0.0010 [-0.0100,+0.0085] | +0.0007 [-0.0103,+0.0120] | +0.0010 [-0.0126,+0.0142] |
| en | 1000 | 0.5792 | +0.0023 [-0.0015,+0.0062] | +0.0038 [-0.0020,+0.0091] | +0.0042 [-0.0033,+0.0112] | -0.0006 [-0.0101,+0.0084] |
| es | 1000 | 0.6171 | +0.0068 [+0.0032,+0.0106] | +0.0076 [+0.0027,+0.0124] | +0.0089 [+0.0023,+0.0151] | +0.0076 [-0.0006,+0.0158] |
| fr | 1000 | 0.4430 | +0.0000 [-0.0048,+0.0051] | +0.0009 [-0.0053,+0.0077] | +0.0002 [-0.0083,+0.0087] | -0.0053 [-0.0151,+0.0049] |
| hi | 1000 | 0.5348 | -0.0040 [-0.0076,-0.0006] * | -0.0071 [-0.0123,-0.0021] * | -0.0110 [-0.0174,-0.0044] * | -0.0168 [-0.0245,-0.0090] * |
| ja | 1000 | 0.5716 | +0.0144 [+0.0090,+0.0197] | +0.0189 [+0.0117,+0.0260] | +0.0253 [+0.0161,+0.0342] | +0.0299 [+0.0195,+0.0396] |
| ko | 1000 | 0.5086 | -0.0009 [-0.0046,+0.0028] | -0.0046 [-0.0094,+0.0002] | -0.0060 [-0.0119,+0.0006] | -0.0149 [-0.0227,-0.0068] * |
| ru | 1000 | 0.5731 | +0.0094 [+0.0047,+0.0146] | +0.0154 [+0.0093,+0.0218] | +0.0145 [+0.0066,+0.0223] | +0.0170 [+0.0072,+0.0265] |
| th | 1000 | 0.5770 | +0.0121 [+0.0076,+0.0167] | +0.0144 [+0.0079,+0.0210] | +0.0211 [+0.0123,+0.0297] | +0.0188 [+0.0083,+0.0298] |
| zh | 1000 | 0.3918 | +0.0023 [-0.0015,+0.0063] | +0.0050 [+0.0001,+0.0102] | +0.0073 [+0.0004,+0.0146] | +0.0095 [+0.0009,+0.0183] |
| tech-gen | 300 | 0.9426 | -0.0037 [-0.0077,-0.0007] * | -0.0066 [-0.0134,-0.0014] * | -0.0100 [-0.0191,-0.0030] * | -0.0132 [-0.0232,-0.0050] * |
| tech-title | 300 | 0.9695 | +0.0050 [-0.0009,+0.0120] | +0.0077 [-0.0004,+0.0167] | +0.0084 [-0.0026,+0.0202] | +0.0089 [-0.0025,+0.0215] |

Mean difference over the 11 MIRACL languages (nDCG@10 / MRR@10 / Recall@10 / Recall@100): `w = 1.5` +0.0040 / +0.0016 /
+0.0080 / +0.0026; `w = 2` +0.0051 / +0.0011 / +0.0109 / +0.0039; `w = 3` +0.0064 / +0.0017 / +0.0142 / +0.0049;
`w = 5` +0.0042 / 0.0000 / +0.0115 / +0.0050. nDCG@10 and MRR@10 fall beyond noise for Hindi and `tech-gen` at every
weight above 1, and for Korean at `w = 5`; Recall@10 and Recall@100 have no such set.

Decision: not shipped. The rule fixed in advance was to adopt a weight only if no language regresses beyond noise and
the mean improves. The mean improves at every weight, but every weight above 1 loses beyond noise on Hindi and on the
lexical-copy technical queries, and the split with `w = 1` ranks exactly as the single column does while costing a
schema change that an older 0.6.0 binary cannot write into (it inserts into `content`). The gain concentrates in
Japanese, Thai, Russian and Spanish (up to +0.030 at `w = 5` in Japanese), where the Wikipedia title is the best
single signal; whether real project docs behave like that is not shown: `tech-title`, the set built to favour
headings, gains +0.005 to +0.009 and its intervals contain zero. A per-script weight would be fitted to these sets
and was not tried. Not measured: real agent queries over project docs (no such set exists here), the effect of a
weight below 1, latency (the host was at load average 45 to 95 during the runs).

## Word segmentation study (merged from branch `segment-eval`)

Historical, measured before 0.7.0, against 0.6.0 (S2 bigrams). 0.7.0 adopted ICU words for Han, Kana and Thai
with the Thai LSTM model (`WordSegmenter::new_auto`) and a 64+64 term cap (64 bigram terms and 64 word terms),
and did not adopt lindera ko-dic or charabia; see the repository `README.md`, "Words beside the bigrams" (this
file has no separate ICU section). 0.7.0 does not ship this study's `icu-dict+bi` arm for Thai: it ships the LSTM
there, because short title lookups are what an agent types (`README.md`, "Why the Thai LSTM and not the
dictionary"). Where a recommendation below differs, the repository `README.md` is authoritative. Recommendations
that 0.7.0 did not follow carry the tag "(superseded in 0.7.0)"; no measured number below was altered.

Question: do dictionary-based word segmenters beat the overlapping character bigrams of S2 for Han, Kana,
Hangul and Thai text, per language, and at what cost? Hypothesis under test: zh and th score low because
bigrams do not know word boundaries. Everything below was produced by `segeval` (`src/bin/segeval.rs`,
`src/arms.rs`, `src/segrun.rs`, `src/segreport.rs`) on MIRACL v1.0 subsets re-prepared for this study
(`scripts/prep_miracl.py`, seed 42, 1000 queries and 35,000 passages per language, 305 queries for de).
Nothing in `sch-docs`, `sch-store`, `sch-cli` or `sch-core` was changed by the study itself (superseded in 0.7.0:
the 0.7.0 release changed `sch-docs` and `sch-store` to ship ICU words).

### Verdicts (the rest of the section is the evidence)

| language | verdict | arm | nDCG@10 gain over the shipped S2 text path (paired 95% interval) | what it costs |
|---|---|---|---|---|
| zh | adopt | `icu-dict+bi` (ICU4X dictionary words UNION the shipped bigrams) | +0.017 [+0.011, +0.025] on MIRACL questions, +0.004 [+0.000, +0.007] on short title lookups (lookup run used `icu-auto+bi`; `icu-auto` and `icu-dict` give identical zh and ja numbers on questions) | +3.3 MiB binary, Unicode-3.0 data in the crate, no network |
| ja | adopt | `icu-dict+bi` (same arm as zh) | +0.015 [+0.007, +0.022] questions, +0.007 [+0.002, +0.012] short lookups | same crate, no extra dictionary; the best specialised dictionary (unidic lemma, +0.035) costs +190 MiB |
| th | adopt (superseded in 0.7.0: ships the Thai LSTM, not `icu-dict+bi`) | `icu-dict+bi` | +0.063 [+0.053, +0.074] questions (words only: +0.064 [+0.047, +0.080]) | same crate; short-lookup run for dict+bi is missing (see Not verified) |
| ko | adopt (superseded in 0.7.0: not adopted, +82 MiB and a build-time download) | `lindera-ko-nori+bi` (mecab-ko-dic morphemes, Nori stop tags, UNION bigrams) | +0.027 [+0.019, +0.034] questions, +0.015 [+0.010, +0.021] short lookups; words-only nori is +0.067 [+0.051, +0.083] on questions but -0.021 [-0.032, -0.010] on lookups | +82 MiB binary (15.7 MB if the dictionary is shipped zstd-compressed), Apache-2.0 data, build downloads the dictionary |
| en ru de es fr ar hi | keep S2 | none of the CJK/Thai arms touches them (`changed passages` column) | 0.000 within 0.002 for every arm of icu, jieba, lindera; charabia moves ar +0.038, ru +0.005, hi +0.004 (normalisation, not segmentation; not adopted here) | none |

Where the data says no: `jieba-rs` plain `cut` does not beat bigrams in zh (-0.002 [-0.016, +0.014]); `charabia`
is the best words-only arm in zh (+0.052) and a good one in th and ko, but it collapses on short Han-only queries
(ja title lookups -0.386 [-0.415, -0.357]) because its language detection sends a kana-free query to the Chinese
segmenter while the Japanese passages were cut by the Japanese one; lindera `ipadic-neologd` and `sudachidict` are
worse than S2 in recall (R@100 -0.031 and -0.023, both excluding zero).

The "unproven hypothesis" is partly right and partly wrong. Word boundaries help (zh +0.039 with ICU words only, th
+0.064), but not every word segmenter helps (jieba `cut` +0.000), and words alone lose recall and short queries, so
the winning shape is words UNION bigrams (arm E in the brief), not words only.

### Arms (name -> crate, feature, data)

Every arm uses the same FTS5 declaration as S2 (`unicode61 categories 'L* N* Co M*'`), the same OR-ed MATCH
expression, the same bm25 ranking and depth 100. Index text and query text come from ONE function (`Arm::prepare`).
Run-based arms cut each maximal run of Han/Kana/Hangul/Thai into script-class pieces (ideographic+kana, Hangul, Thai);
a piece whose class the segmenter targets becomes the segmenter's words (plus the shipped bigrams of the same piece for
`+bi`), every other piece and every other script goes through the real `sch_docs::scripts::bigram_runs`, then the real
`sch_docs::tokens::expand_identifiers` runs (so an identifier glued to CJK text still splits, the 0.6.0 guarantee).
`charabia` arms replace the whole text by charabia lemma tokens for every language.

| arm | what | crate / feature / data |
|---|---|---|
| `S2ship` | the 0.6.0 shipped text path: real `bigram_runs` then `expand_identifiers` (BASELINE of every delta below) | `sch_docs` |
| `S2` | the frozen S2 system of the tables above (expand first, then bigrams); differs from `S2ship` in some passages (column "differs from S2") but not in nDCG beyond 0.002 | `sch_docs` |
| `icu-auto`, `icu-dict`, `icu-lstm` | `WordSegmenter::new_auto` / `new_dictionary` / `new_lstm` on Han+Kana and Thai pieces | `icu_segmenter` 2.4.0, feature `icu`; data crate `icu_segmenter_data` 2.4.0 |
| `jieba-cut`, `jieba-search` | `Jieba::cut(.., hmm = true)` / `cut_for_search` on Han+Kana pieces | `jieba-rs` 0.12.1, feature `jieba` |
| `lindera-ipadic[-search][-base]` | normal / `Mode::Decompose` / dictionary base form (detail 6) | `lindera` 7.4.2, features `lindera-ipadic` (embedded) or `lindera-fs` |
| `lindera-unidic[-search][-base]`, `-cwj`, `-csj` | unidic 2.1.2 / unidic-cwj 202512 / unidic-csj 202512 (base form = detail 7) | same |
| `lindera-jumandic`, `-ipadic-neologd`, `-sudachidict` | Japanese | same |
| `lindera-cc-cedict`, `lindera-jieba` | Chinese | same |
| `lindera-ko-dic` | MeCab-ko-dic surface morphemes on Hangul pieces | same |
| `lindera-ko-nori` | ko-dic tokens expanded through their `expression` field into morphemes, Lucene Nori `DEFAULT_STOP_TAGS` removed (endings, particles, determiners, affixes, punctuation) | same |
| `charabia`, `charabia-exp` | charabia 0.10.0 lemma tokens of the whole text; `-exp` runs the shipped identifier expansion first | `charabia` 0.10.0 with chinese, japanese (unidic), korean, thai, german-segmentation (`charabia-all`) |
| `X+bi` | words UNION shipped bigrams of the same pieces, indexed and queried | any run-based arm |
| `multi(a\|b)` | each script class gets the segmenter of the first listed arm that targets it (mixed-language pipeline) | tests and ko |
| `disp-kana-run / -text / -detect (ja\|zh)` | Han+Kana piece goes to a Japanese or a Chinese segmenter: kana inside the piece / kana anywhere in the text / `whatlang` restricted to Mandarin and Japanese | `whatlang` 0.18 (the detector charabia uses) |

Every arm is queried twice: with the shipped `*` prefix star on terms of 2+ characters (rows without suffix) and with
no star (`/nostar`, in `results/segment-eval/*.md`). The star changes nothing by more than 0.004 nDCG@10 in any language;
the tables here show the star rows.

Baseline note: S2 in the earlier sections is the frozen system. `S2ship` is the text path 0.6.0 actually ships
(bigram, then identifier expansion) with the same query policy as every arm here; the shipped query cap of 64 script
terms and the no-star-on-bigrams rule of `tokens::fts_match_query` are NOT reproduced by any arm (see Not verified).
nDCG@10 of `S2ship` vs the shipped `A` of the 0.6.0 section: zh 0.392 vs 0.392, ja 0.572 vs 0.572, ko 0.509 vs 0.509,
th 0.577 vs 0.577.

### Per-language tables

The first table of each language is arm x metric on MIRACL questions (n = 1000 queries unless the heading says
otherwise; intervals are 95% percentile bootstrap over queries, 2000 resamples, seed 20260; deltas are paired bootstrap
differences to `S2ship`; `*` = interval excludes zero). The last column counts passages whose indexed text differs from
the frozen S2 text, the proof that an arm leaves a language alone (0 = identical). Following each table: nDCG@10 by
query length, and nDCG@10 of every arm minus `icu-auto+bi` (is the one multi-language segmenter within the interval of
the specialised ones?). Cost columns come last; thread CPU time, wall time is dominated by host load (load average
50 to 130 during the runs).

### Tables: MIRACL questions (zh, ja, ko, th)

#### ja (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.572 [0.552, 0.591] | — | 0.537 [0.513, 0.561] | 0.806 [0.785, 0.826] | 0.964 [0.954, 0.975] | — | 7630 |
| S2 | 0.571 [0.552, 0.591] | -0.000 [-0.002, +0.001] | 0.536 [0.512, 0.560] | 0.806 [0.785, 0.826] | 0.964 [0.954, 0.975] | +0.000 [-0.003, +0.003] | 0 |
| S2/nostar | 0.572 [0.553, 0.591] | -0.000 [-0.002, +0.002] | 0.536 [0.513, 0.561] | 0.806 [0.785, 0.826] | 0.964 [0.954, 0.975] | -0.000 [-0.003, +0.003] | 0 |
| S2ship/nostar | 0.572 [0.553, 0.592] | +0.000 [+0.000, +0.001] * | 0.537 [0.514, 0.562] | 0.806 [0.785, 0.827] | 0.964 [0.954, 0.974] | -0.000 [-0.001, +0.000] | 7630 |
| charabia | 0.582 [0.562, 0.603] | +0.010 [-0.005, +0.025] | 0.549 [0.525, 0.575] | 0.810 [0.789, 0.831] | 0.970 [0.961, 0.979] | +0.006 [-0.004, +0.016] | 35000 |
| charabia-exp | 0.582 [0.562, 0.603] | +0.010 [-0.005, +0.025] | 0.548 [0.524, 0.574] | 0.812 [0.790, 0.833] | 0.970 [0.961, 0.979] | +0.006 [-0.004, +0.016] | 35000 |
| charabia-exp/nostar | 0.583 [0.564, 0.604] | +0.012 [-0.003, +0.026] | 0.550 [0.525, 0.575] | 0.811 [0.790, 0.832] | 0.969 [0.960, 0.978] | +0.005 [-0.005, +0.015] | 35000 |
| charabia/nostar | 0.582 [0.562, 0.603] | +0.010 [-0.005, +0.025] | 0.549 [0.525, 0.575] | 0.808 [0.787, 0.829] | 0.969 [0.960, 0.978] | +0.005 [-0.005, +0.015] | 35000 |
| disp-detect(lindera-ipadic|jieba-search) | 0.577 [0.557, 0.598] | +0.005 [-0.008, +0.018] | 0.543 [0.520, 0.568] | 0.801 [0.781, 0.822] | 0.964 [0.953, 0.974] | -0.001 [-0.011, +0.009] | 34948 |
| disp-detect(lindera-ipadic|jieba-search)/nostar | 0.578 [0.559, 0.599] | +0.007 [-0.007, +0.020] | 0.544 [0.519, 0.569] | 0.805 [0.785, 0.826] | 0.959 [0.948, 0.970] | -0.005 [-0.016, +0.005] | 34948 |
| disp-kana-run(lindera-ipadic|jieba-search) | 0.573 [0.553, 0.594] | +0.001 [-0.012, +0.015] | 0.538 [0.514, 0.564] | 0.799 [0.778, 0.820] | 0.958 [0.947, 0.969] | -0.006 [-0.018, +0.004] | 34949 |
| disp-kana-run(lindera-ipadic|jieba-search)/nostar | 0.571 [0.551, 0.592] | -0.001 [-0.015, +0.013] | 0.536 [0.511, 0.561] | 0.798 [0.776, 0.819] | 0.952 [0.941, 0.964] | -0.012 [-0.024, -0.001] * | 34949 |
| disp-kana-text(lindera-ipadic|jieba-search) | 0.577 [0.557, 0.598] | +0.005 [-0.008, +0.018] | 0.543 [0.520, 0.568] | 0.801 [0.781, 0.822] | 0.964 [0.953, 0.974] | -0.001 [-0.011, +0.009] | 34949 |
| disp-kana-text(lindera-ipadic|jieba-search)/nostar | 0.578 [0.559, 0.599] | +0.007 [-0.007, +0.020] | 0.544 [0.519, 0.569] | 0.805 [0.785, 0.826] | 0.959 [0.948, 0.970] | -0.005 [-0.016, +0.005] | 34949 |
| icu-auto | 0.590 [0.571, 0.610] | +0.018 [+0.004, +0.032] * | 0.549 [0.526, 0.573] | 0.823 [0.803, 0.843] | 0.969 [0.959, 0.979] | +0.005 [-0.005, +0.014] | 34945 |
| icu-auto+bi | 0.586 [0.567, 0.606] | +0.015 [+0.007, +0.022] * | 0.542 [0.520, 0.566] | 0.836 [0.817, 0.855] | 0.972 [0.963, 0.981] | +0.008 [+0.001, +0.015] * | 34971 |
| icu-auto+bi/nostar | 0.588 [0.569, 0.607] | +0.016 [+0.008, +0.024] * | 0.545 [0.523, 0.569] | 0.837 [0.818, 0.855] | 0.970 [0.961, 0.980] | +0.006 [-0.000, +0.012] | 34971 |
| icu-auto/nostar | 0.594 [0.575, 0.614] | +0.023 [+0.009, +0.037] * | 0.555 [0.532, 0.580] | 0.825 [0.805, 0.845] | 0.967 [0.956, 0.976] | +0.002 [-0.007, +0.012] | 34945 |
| icu-dict | 0.590 [0.571, 0.610] | +0.018 [+0.004, +0.032] * | 0.549 [0.526, 0.573] | 0.823 [0.803, 0.843] | 0.969 [0.959, 0.979] | +0.005 [-0.005, +0.014] | 34945 |
| icu-dict+bi | 0.586 [0.567, 0.606] | +0.015 [+0.007, +0.022] * | 0.542 [0.520, 0.566] | 0.836 [0.817, 0.855] | 0.972 [0.963, 0.981] | +0.008 [+0.001, +0.015] * | 34971 |
| icu-dict+bi/nostar | 0.588 [0.569, 0.607] | +0.016 [+0.008, +0.024] * | 0.545 [0.523, 0.569] | 0.837 [0.818, 0.855] | 0.970 [0.961, 0.980] | +0.006 [-0.000, +0.012] | 34971 |
| icu-dict/nostar | 0.594 [0.575, 0.614] | +0.023 [+0.009, +0.037] * | 0.555 [0.532, 0.580] | 0.825 [0.805, 0.845] | 0.967 [0.956, 0.976] | +0.002 [-0.007, +0.012] | 34945 |
| lindera-ipadic | 0.590 [0.570, 0.611] | +0.018 [+0.005, +0.031] * | 0.555 [0.531, 0.580] | 0.814 [0.794, 0.835] | 0.970 [0.960, 0.979] | +0.005 [-0.004, +0.015] | 34945 |
| lindera-ipadic+bi | 0.589 [0.570, 0.609] | +0.017 [+0.010, +0.025] * | 0.547 [0.525, 0.572] | 0.832 [0.811, 0.850] | 0.973 [0.964, 0.982] | +0.009 [+0.002, +0.016] * | 34971 |
| lindera-ipadic+bi/nostar | 0.589 [0.571, 0.609] | +0.018 [+0.010, +0.025] * | 0.548 [0.525, 0.572] | 0.834 [0.814, 0.853] | 0.972 [0.962, 0.981] | +0.007 [+0.001, +0.013] * | 34971 |
| lindera-ipadic-base | 0.586 [0.567, 0.607] | +0.015 [+0.002, +0.028] * | 0.549 [0.526, 0.575] | 0.812 [0.792, 0.833] | 0.972 [0.962, 0.981] | +0.008 [-0.002, +0.017] | 34947 |
| lindera-ipadic-base/nostar | 0.590 [0.571, 0.611] | +0.019 [+0.005, +0.031] * | 0.553 [0.529, 0.578] | 0.821 [0.800, 0.840] | 0.971 [0.962, 0.980] | +0.007 [-0.003, +0.016] | 34947 |
| lindera-ipadic-neologd | 0.556 [0.537, 0.579] | -0.015 [-0.030, +0.000] | 0.538 [0.514, 0.564] | 0.762 [0.741, 0.785] | 0.933 [0.920, 0.946] | -0.031 [-0.044, -0.019] * | 34939 |
| lindera-ipadic-neologd/nostar | 0.549 [0.529, 0.570] | -0.023 [-0.038, -0.007] * | 0.534 [0.511, 0.559] | 0.749 [0.728, 0.773] | 0.912 [0.897, 0.926] | -0.053 [-0.067, -0.040] * | 34939 |
| lindera-ipadic-search | 0.592 [0.573, 0.614] | +0.021 [+0.007, +0.034] * | 0.558 [0.534, 0.583] | 0.817 [0.796, 0.837] | 0.972 [0.963, 0.981] | +0.008 [-0.002, +0.017] | 34945 |
| lindera-ipadic-search/nostar | 0.594 [0.574, 0.615] | +0.022 [+0.009, +0.035] * | 0.560 [0.536, 0.586] | 0.819 [0.799, 0.839] | 0.969 [0.959, 0.979] | +0.005 [-0.005, +0.014] | 34945 |
| lindera-ipadic/nostar | 0.592 [0.572, 0.613] | +0.020 [+0.007, +0.033] * | 0.556 [0.531, 0.582] | 0.818 [0.798, 0.839] | 0.966 [0.956, 0.976] | +0.002 [-0.008, +0.012] | 34945 |
| lindera-jumandic | 0.599 [0.580, 0.620] | +0.027 [+0.014, +0.041] * | 0.564 [0.541, 0.590] | 0.829 [0.808, 0.849] | 0.970 [0.960, 0.979] | +0.005 [-0.004, +0.014] | 34947 |
| lindera-jumandic/nostar | 0.601 [0.582, 0.622] | +0.029 [+0.015, +0.043] * | 0.564 [0.540, 0.590] | 0.834 [0.814, 0.853] | 0.967 [0.956, 0.976] | +0.002 [-0.007, +0.011] | 34947 |
| lindera-sudachidict | 0.559 [0.539, 0.580] | -0.013 [-0.028, +0.002] | 0.536 [0.512, 0.562] | 0.775 [0.753, 0.797] | 0.941 [0.930, 0.953] | -0.023 [-0.034, -0.013] * | 34941 |
| lindera-sudachidict/nostar | 0.558 [0.539, 0.580] | -0.013 [-0.029, +0.002] | 0.537 [0.513, 0.563] | 0.770 [0.747, 0.792] | 0.925 [0.912, 0.939] | -0.039 [-0.052, -0.027] * | 34941 |
| lindera-unidic | 0.601 [0.581, 0.621] | +0.029 [+0.016, +0.042] * | 0.564 [0.540, 0.590] | 0.833 [0.813, 0.852] | 0.975 [0.966, 0.983] | +0.010 [+0.002, +0.019] * | 34944 |
| lindera-unidic+bi | 0.591 [0.572, 0.610] | +0.019 [+0.012, +0.026] * | 0.551 [0.528, 0.575] | 0.834 [0.815, 0.853] | 0.970 [0.960, 0.979] | +0.006 [-0.001, +0.011] | 34971 |
| lindera-unidic+bi/nostar | 0.589 [0.570, 0.609] | +0.018 [+0.011, +0.024] * | 0.549 [0.526, 0.573] | 0.834 [0.814, 0.853] | 0.970 [0.961, 0.980] | +0.006 [+0.000, +0.012] * | 34971 |
| lindera-unidic-base | 0.607 [0.587, 0.628] | +0.035 [+0.022, +0.049] * | 0.564 [0.540, 0.590] | 0.841 [0.822, 0.861] | 0.979 [0.971, 0.986] | +0.014 [+0.006, +0.022] * | 34947 |
| lindera-unidic-base/nostar | 0.606 [0.587, 0.627] | +0.035 [+0.021, +0.048] * | 0.563 [0.539, 0.588] | 0.842 [0.823, 0.861] | 0.980 [0.972, 0.987] | +0.015 [+0.008, +0.023] * | 34947 |
| lindera-unidic-csj | 0.602 [0.584, 0.623] | +0.031 [+0.018, +0.043] * | 0.567 [0.543, 0.592] | 0.835 [0.815, 0.855] | 0.975 [0.966, 0.983] | +0.010 [+0.002, +0.019] * | 34942 |
| lindera-unidic-csj/nostar | 0.604 [0.585, 0.624] | +0.032 [+0.019, +0.045] * | 0.567 [0.543, 0.592] | 0.837 [0.817, 0.856] | 0.975 [0.966, 0.983] | +0.010 [+0.002, +0.019] * | 34942 |
| lindera-unidic-cwj | 0.603 [0.584, 0.624] | +0.031 [+0.019, +0.044] * | 0.568 [0.545, 0.594] | 0.833 [0.814, 0.852] | 0.975 [0.966, 0.983] | +0.010 [+0.002, +0.019] * | 34942 |
| lindera-unidic-cwj/nostar | 0.605 [0.586, 0.626] | +0.033 [+0.021, +0.046] * | 0.570 [0.546, 0.596] | 0.835 [0.815, 0.854] | 0.975 [0.966, 0.983] | +0.010 [+0.002, +0.019] * | 34942 |
| lindera-unidic-search | 0.602 [0.582, 0.622] | +0.030 [+0.018, +0.043] * | 0.565 [0.542, 0.591] | 0.833 [0.813, 0.852] | 0.975 [0.966, 0.983] | +0.010 [+0.002, +0.019] * | 34944 |
| lindera-unidic-search/nostar | 0.605 [0.586, 0.625] | +0.033 [+0.020, +0.046] * | 0.568 [0.545, 0.594] | 0.835 [0.815, 0.855] | 0.975 [0.966, 0.983] | +0.010 [+0.002, +0.019] * | 34944 |
| lindera-unidic/nostar | 0.603 [0.584, 0.623] | +0.031 [+0.019, +0.044] * | 0.566 [0.542, 0.592] | 0.835 [0.815, 0.855] | 0.975 [0.966, 0.983] | +0.010 [+0.002, +0.019] * | 34944 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 1) | 5-10 chars (n = 158) | >10 chars (n = 841) |
|---|---|---|---|
| S2ship | (n < 20) | 0.560 | 0.575 |
| S2 | (n < 20) | 0.561, Δ +0.002 [-0.007, +0.013] | 0.574, Δ -0.001 [-0.002, -0.000] * |
| charabia | (n < 20) | 0.542, Δ -0.018 [-0.061, +0.026] | 0.589, Δ +0.015 [-0.000, +0.029] |
| charabia-exp | (n < 20) | 0.544, Δ -0.016 [-0.059, +0.028] | 0.588, Δ +0.014 [-0.000, +0.028] |
| disp-detect(lindera-ipadic|jieba-search) | (n < 20) | 0.572, Δ +0.012 [-0.024, +0.049] | 0.578, Δ +0.003 [-0.011, +0.018] |
| disp-kana-run(lindera-ipadic|jieba-search) | (n < 20) | 0.564, Δ +0.004 [-0.032, +0.041] | 0.575, Δ -0.000 [-0.015, +0.014] |
| disp-kana-text(lindera-ipadic|jieba-search) | (n < 20) | 0.572, Δ +0.012 [-0.024, +0.049] | 0.578, Δ +0.003 [-0.011, +0.018] |
| icu-auto | (n < 20) | 0.597, Δ +0.037 [-0.007, +0.085] | 0.589, Δ +0.014 [-0.000, +0.028] |
| icu-auto+bi | (n < 20) | 0.564, Δ +0.004 [-0.022, +0.030] | 0.591, Δ +0.017 [+0.009, +0.025] * |
| icu-dict | (n < 20) | 0.597, Δ +0.037 [-0.007, +0.085] | 0.589, Δ +0.014 [-0.000, +0.028] |
| icu-dict+bi | (n < 20) | 0.564, Δ +0.004 [-0.022, +0.030] | 0.591, Δ +0.017 [+0.009, +0.025] * |
| lindera-ipadic | (n < 20) | 0.592, Δ +0.032 [-0.005, +0.071] | 0.589, Δ +0.015 [+0.001, +0.028] * |
| lindera-ipadic+bi | (n < 20) | 0.567, Δ +0.007 [-0.016, +0.030] | 0.594, Δ +0.019 [+0.012, +0.027] * |
| lindera-ipadic-base | (n < 20) | 0.590, Δ +0.030 [-0.007, +0.069] | 0.586, Δ +0.011 [-0.003, +0.025] |
| lindera-ipadic-neologd | (n < 20) | 0.561, Δ +0.002 [-0.042, +0.044] | 0.555, Δ -0.019 [-0.036, -0.003] * |
| lindera-ipadic-search | (n < 20) | 0.590, Δ +0.031 [-0.008, +0.070] | 0.593, Δ +0.018 [+0.005, +0.031] * |
| lindera-jumandic | (n < 20) | 0.619, Δ +0.059 [+0.020, +0.102] * | 0.595, Δ +0.021 [+0.006, +0.035] * |
| lindera-sudachidict | (n < 20) | 0.552, Δ -0.007 [-0.050, +0.033] | 0.560, Δ -0.015 [-0.031, +0.001] |
| lindera-unidic | (n < 20) | 0.607, Δ +0.047 [+0.011, +0.084] * | 0.599, Δ +0.025 [+0.011, +0.038] * |
| lindera-unidic+bi | (n < 20) | 0.570, Δ +0.010 [-0.010, +0.028] | 0.595, Δ +0.021 [+0.013, +0.028] * |
| lindera-unidic-base | (n < 20) | 0.619, Δ +0.059 [+0.019, +0.099] * | 0.605, Δ +0.030 [+0.016, +0.045] * |
| lindera-unidic-csj | (n < 20) | 0.612, Δ +0.052 [+0.016, +0.089] * | 0.600, Δ +0.026 [+0.013, +0.039] * |
| lindera-unidic-cwj | (n < 20) | 0.609, Δ +0.050 [+0.012, +0.090] * | 0.602, Δ +0.027 [+0.014, +0.040] * |
| lindera-unidic-search | (n < 20) | 0.607, Δ +0.047 [+0.011, +0.084] * | 0.601, Δ +0.026 [+0.013, +0.039] * |


nDCG@10 of every arm minus `icu-auto+bi` (paired bootstrap; `*` = interval excludes zero):

| arm | Δ nDCG@10 vs icu-auto+bi |
|---|---|
| S2ship | -0.015 [-0.022, -0.007] * |
| S2 | -0.015 [-0.023, -0.007] * |
| charabia | -0.004 [-0.017, +0.008] |
| charabia-exp | -0.005 [-0.017, +0.008] |
| disp-detect(lindera-ipadic|jieba-search) | -0.009 [-0.021, +0.003] |
| disp-kana-run(lindera-ipadic|jieba-search) | -0.013 [-0.026, -0.001] * |
| disp-kana-text(lindera-ipadic|jieba-search) | -0.009 [-0.021, +0.003] |
| icu-auto | +0.004 [-0.008, +0.016] |
| icu-dict | +0.004 [-0.008, +0.016] |
| icu-dict+bi | +0.000 [+0.000, +0.000] |
| lindera-ipadic | +0.004 [-0.008, +0.015] |
| lindera-ipadic+bi | +0.002 [-0.002, +0.007] |
| lindera-ipadic-base | +0.000 [-0.011, +0.012] |
| lindera-ipadic-neologd | -0.030 [-0.043, -0.016] * |
| lindera-ipadic-search | +0.006 [-0.005, +0.017] |
| lindera-jumandic | +0.013 [+0.000, +0.025] * |
| lindera-sudachidict | -0.028 [-0.041, -0.014] * |
| lindera-unidic | +0.014 [+0.003, +0.025] * |
| lindera-unidic+bi | +0.004 [-0.000, +0.009] |
| lindera-unidic-base | +0.021 [+0.009, +0.033] * |
| lindera-unidic-csj | +0.016 [+0.005, +0.027] * |
| lindera-unidic-cwj | +0.017 [+0.005, +0.028] * |
| lindera-unidic-search | +0.015 [+0.004, +0.026] * |


#### ko (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.509 [0.485, 0.532] | — | 0.516 [0.490, 0.542] | 0.634 [0.607, 0.658] | 0.944 [0.931, 0.956] | — | 5688 |
| S2 | 0.507 [0.483, 0.530] | -0.001 [-0.004, +0.000] | 0.515 [0.489, 0.540] | 0.632 [0.605, 0.656] | 0.944 [0.930, 0.955] | -0.000 [-0.002, +0.001] | 0 |
| S2/nostar | 0.508 [0.484, 0.531] | -0.000 [-0.003, +0.002] | 0.516 [0.490, 0.541] | 0.633 [0.607, 0.657] | 0.944 [0.930, 0.955] | -0.000 [-0.002, +0.001] | 0 |
| S2ship/nostar | 0.510 [0.486, 0.532] | +0.001 [+0.000, +0.002] * | 0.517 [0.491, 0.543] | 0.635 [0.608, 0.659] | 0.944 [0.931, 0.956] | +0.000 [+0.000, +0.000] | 5688 |
| charabia | 0.531 [0.508, 0.554] | +0.022 [+0.007, +0.037] * | 0.529 [0.504, 0.556] | 0.675 [0.651, 0.700] | 0.936 [0.922, 0.949] | -0.008 [-0.021, +0.005] | 35000 |
| charabia-exp | 0.531 [0.509, 0.554] | +0.022 [+0.007, +0.038] * | 0.530 [0.505, 0.556] | 0.675 [0.651, 0.700] | 0.936 [0.922, 0.949] | -0.008 [-0.021, +0.005] | 35000 |
| charabia-exp/nostar | 0.518 [0.495, 0.541] | +0.010 [-0.006, +0.025] | 0.524 [0.499, 0.552] | 0.651 [0.626, 0.675] | 0.920 [0.904, 0.934] | -0.024 [-0.039, -0.009] * | 35000 |
| charabia/nostar | 0.519 [0.495, 0.541] | +0.010 [-0.006, +0.025] | 0.524 [0.498, 0.551] | 0.652 [0.626, 0.675] | 0.920 [0.904, 0.934] | -0.025 [-0.039, -0.009] * | 35000 |
| icu-auto | 0.508 [0.485, 0.531] | -0.000 [-0.001, +0.000] | 0.515 [0.490, 0.541] | 0.633 [0.607, 0.657] | 0.944 [0.930, 0.955] | -0.000 [-0.002, +0.000] | 10160 |
| icu-auto/nostar | 0.509 [0.485, 0.532] | +0.001 [-0.001, +0.002] | 0.516 [0.490, 0.542] | 0.634 [0.608, 0.658] | 0.944 [0.930, 0.955] | -0.000 [-0.002, +0.000] | 10160 |
| jieba-cut | 0.508 [0.484, 0.531] | -0.001 [-0.002, +0.000] | 0.515 [0.490, 0.541] | 0.632 [0.606, 0.657] | 0.944 [0.930, 0.955] | -0.000 [-0.002, +0.000] | 9813 |
| jieba-cut/nostar | 0.509 [0.485, 0.532] | +0.000 [-0.001, +0.002] | 0.516 [0.490, 0.542] | 0.633 [0.607, 0.658] | 0.944 [0.930, 0.955] | -0.000 [-0.002, +0.000] | 9813 |
| lindera-ipadic | 0.509 [0.485, 0.531] | -0.000 [-0.000, +0.000] | 0.516 [0.490, 0.542] | 0.634 [0.608, 0.658] | 0.944 [0.930, 0.955] | -0.000 [-0.002, +0.000] | 10217 |
| lindera-ipadic/nostar | 0.510 [0.486, 0.532] | +0.001 [+0.000, +0.002] * | 0.517 [0.491, 0.543] | 0.635 [0.609, 0.659] | 0.944 [0.930, 0.955] | -0.000 [-0.002, +0.000] | 10217 |
| lindera-ko-dic | 0.524 [0.501, 0.548] | +0.016 [+0.000, +0.031] * | 0.529 [0.504, 0.555] | 0.664 [0.639, 0.688] | 0.939 [0.925, 0.951] | -0.006 [-0.019, +0.009] | 34941 |
| lindera-ko-dic+bi | 0.525 [0.502, 0.548] | +0.017 [+0.009, +0.025] * | 0.537 [0.512, 0.563] | 0.654 [0.628, 0.677] | 0.945 [0.932, 0.957] | +0.001 [-0.005, +0.007] | 34987 |
| lindera-ko-dic+bi/nostar | 0.522 [0.498, 0.545] | +0.013 [+0.005, +0.021] * | 0.534 [0.508, 0.561] | 0.649 [0.623, 0.673] | 0.944 [0.931, 0.957] | +0.000 [-0.006, +0.006] | 34987 |
| lindera-ko-dic/nostar | 0.519 [0.496, 0.542] | +0.011 [-0.005, +0.025] | 0.527 [0.501, 0.554] | 0.652 [0.627, 0.677] | 0.922 [0.907, 0.937] | -0.022 [-0.036, -0.006] * | 34941 |
| lindera-ko-nori | 0.576 [0.554, 0.599] | +0.067 [+0.051, +0.083] * | 0.582 [0.556, 0.608] | 0.717 [0.693, 0.741] | 0.952 [0.939, 0.963] | +0.007 [-0.003, +0.019] | 34946 |
| lindera-ko-nori+bi | 0.535 [0.512, 0.558] | +0.027 [+0.019, +0.034] * | 0.544 [0.519, 0.570] | 0.665 [0.640, 0.689] | 0.948 [0.935, 0.960] | +0.004 [-0.002, +0.010] | 34987 |
| lindera-ko-nori+bi/nostar | 0.534 [0.511, 0.557] | +0.025 [+0.018, +0.033] * | 0.542 [0.517, 0.568] | 0.665 [0.640, 0.689] | 0.949 [0.935, 0.960] | +0.004 [-0.001, +0.011] | 34987 |
| lindera-ko-nori/nostar | 0.574 [0.552, 0.597] | +0.066 [+0.049, +0.083] * | 0.581 [0.556, 0.608] | 0.712 [0.688, 0.736] | 0.945 [0.932, 0.957] | +0.001 [-0.011, +0.013] | 34946 |
| multi(lindera-ko-dic|icu-dict) | 0.524 [0.501, 0.548] | +0.016 [+0.001, +0.030] * | 0.530 [0.504, 0.556] | 0.662 [0.638, 0.687] | 0.939 [0.925, 0.951] | -0.005 [-0.018, +0.009] | 34941 |
| multi(lindera-ko-dic|icu-dict)/nostar | 0.520 [0.496, 0.542] | +0.011 [-0.005, +0.026] | 0.527 [0.501, 0.554] | 0.652 [0.627, 0.676] | 0.922 [0.907, 0.937] | -0.022 [-0.036, -0.006] * | 34941 |
| multi(lindera-ko-nori|icu-dict) | 0.575 [0.553, 0.598] | +0.067 [+0.050, +0.083] * | 0.582 [0.556, 0.608] | 0.718 [0.694, 0.742] | 0.952 [0.939, 0.963] | +0.007 [-0.003, +0.019] | 34946 |
| multi(lindera-ko-nori|icu-dict)/nostar | 0.574 [0.552, 0.597] | +0.066 [+0.049, +0.082] * | 0.581 [0.555, 0.607] | 0.713 [0.689, 0.738] | 0.946 [0.933, 0.958] | +0.002 [-0.010, +0.014] | 34946 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 5) | 5-10 chars (n = 97) | >10 chars (n = 898) |
|---|---|---|---|
| S2ship | (n < 20) | 0.310 | 0.531 |
| S2 | (n < 20) | 0.300, Δ -0.010 [-0.031, +0.002] | 0.530, Δ -0.000 [-0.002, +0.001] |
| charabia | (n < 20) | 0.305, Δ -0.004 [-0.050, +0.040] | 0.555, Δ +0.024 [+0.008, +0.040] * |
| charabia-exp | (n < 20) | 0.308, Δ -0.002 [-0.048, +0.046] | 0.555, Δ +0.024 [+0.008, +0.040] * |
| icu-auto | (n < 20) | 0.309, Δ -0.000 [-0.001, +0.000] | 0.530, Δ -0.000 [-0.002, +0.000] |
| jieba-cut | (n < 20) | 0.310, Δ -0.000 [-0.000, +0.000] | 0.530, Δ -0.001 [-0.002, +0.000] |
| lindera-ipadic | (n < 20) | 0.309, Δ -0.000 [-0.001, +0.000] | 0.531, Δ +0.000 [-0.000, +0.000] |
| lindera-ko-dic | (n < 20) | 0.307, Δ -0.002 [-0.050, +0.045] | 0.547, Δ +0.017 [+0.001, +0.033] * |
| lindera-ko-dic+bi | (n < 20) | 0.349, Δ +0.040 [+0.012, +0.067] * | 0.545, Δ +0.014 [+0.005, +0.022] * |
| lindera-ko-nori | (n < 20) | 0.429, Δ +0.119 [+0.058, +0.181] * | 0.592, Δ +0.062 [+0.045, +0.078] * |
| lindera-ko-nori+bi | (n < 20) | 0.337, Δ +0.027 [-0.000, +0.056] | 0.558, Δ +0.027 [+0.019, +0.035] * |
| multi(lindera-ko-dic|icu-dict) | (n < 20) | 0.306, Δ -0.003 [-0.052, +0.044] | 0.547, Δ +0.017 [+0.001, +0.033] * |
| multi(lindera-ko-nori|icu-dict) | (n < 20) | 0.436, Δ +0.126 [+0.063, +0.191] * | 0.592, Δ +0.061 [+0.045, +0.077] * |


#### th (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.577 [0.555, 0.599] | — | 0.555 [0.530, 0.580] | 0.747 [0.723, 0.771] | 0.945 [0.930, 0.958] | — | 221 |
| S2 | 0.577 [0.555, 0.599] | +0.000 [+0.000, +0.000] | 0.555 [0.530, 0.580] | 0.747 [0.723, 0.771] | 0.945 [0.930, 0.958] | +0.000 [+0.000, +0.000] | 0 |
| S2/nostar | 0.577 [0.555, 0.599] | +0.000 [+0.000, +0.000] | 0.555 [0.530, 0.580] | 0.747 [0.723, 0.771] | 0.945 [0.930, 0.958] | +0.000 [+0.000, +0.000] | 0 |
| S2ship/nostar | 0.577 [0.555, 0.599] | +0.000 [+0.000, +0.000] | 0.555 [0.530, 0.580] | 0.747 [0.723, 0.771] | 0.945 [0.930, 0.958] | +0.000 [+0.000, +0.000] | 221 |
| charabia | 0.622 [0.601, 0.643] | +0.045 [+0.028, +0.063] * | 0.590 [0.565, 0.614] | 0.813 [0.792, 0.835] | 0.967 [0.957, 0.977] | +0.022 [+0.008, +0.038] * | 35000 |
| charabia-exp | 0.620 [0.599, 0.641] | +0.043 [+0.026, +0.061] * | 0.588 [0.564, 0.613] | 0.810 [0.788, 0.832] | 0.967 [0.957, 0.976] | +0.022 [+0.008, +0.037] * | 35000 |
| charabia-exp/nostar | 0.629 [0.608, 0.649] | +0.052 [+0.035, +0.070] * | 0.601 [0.577, 0.625] | 0.812 [0.792, 0.833] | 0.963 [0.952, 0.973] | +0.018 [+0.004, +0.032] * | 35000 |
| charabia/nostar | 0.630 [0.609, 0.651] | +0.053 [+0.036, +0.071] * | 0.602 [0.577, 0.626] | 0.814 [0.794, 0.835] | 0.963 [0.952, 0.973] | +0.018 [+0.004, +0.032] * | 35000 |
| icu-auto | 0.610 [0.588, 0.631] | +0.033 [+0.015, +0.050] * | 0.583 [0.559, 0.608] | 0.784 [0.760, 0.807] | 0.952 [0.939, 0.965] | +0.007 [-0.007, +0.023] | 34984 |
| icu-auto+bi | 0.633 [0.611, 0.654] | +0.056 [+0.044, +0.067] * | 0.606 [0.580, 0.630] | 0.813 [0.791, 0.834] | 0.966 [0.954, 0.976] | +0.021 [+0.011, +0.032] * | 34986 |
| icu-auto+bi/nostar | 0.629 [0.608, 0.650] | +0.052 [+0.040, +0.064] * | 0.600 [0.576, 0.624] | 0.813 [0.791, 0.834] | 0.964 [0.953, 0.975] | +0.019 [+0.009, +0.030] * | 34986 |
| icu-auto/nostar | 0.600 [0.579, 0.622] | +0.023 [+0.004, +0.041] * | 0.571 [0.547, 0.596] | 0.785 [0.763, 0.808] | 0.941 [0.926, 0.954] | -0.004 [-0.021, +0.011] | 34984 |
| icu-dict | 0.641 [0.621, 0.662] | +0.064 [+0.047, +0.080] * | 0.607 [0.584, 0.632] | 0.831 [0.810, 0.851] | 0.974 [0.965, 0.983] | +0.030 [+0.017, +0.043] * | 34984 |
| icu-dict+bi | 0.640 [0.619, 0.661] | +0.063 [+0.053, +0.074] * | 0.612 [0.589, 0.637] | 0.819 [0.798, 0.839] | 0.974 [0.964, 0.982] | +0.029 [+0.018, +0.040] * | 34986 |
| icu-dict+bi/nostar | 0.639 [0.619, 0.660] | +0.062 [+0.051, +0.073] * | 0.612 [0.588, 0.636] | 0.818 [0.797, 0.837] | 0.974 [0.965, 0.983] | +0.029 [+0.019, +0.040] * | 34986 |
| icu-dict/nostar | 0.645 [0.625, 0.666] | +0.068 [+0.051, +0.085] * | 0.612 [0.589, 0.637] | 0.832 [0.811, 0.851] | 0.971 [0.961, 0.980] | +0.026 [+0.013, +0.039] * | 34984 |
| icu-lstm | 0.610 [0.588, 0.631] | +0.033 [+0.015, +0.050] * | 0.583 [0.559, 0.608] | 0.784 [0.760, 0.807] | 0.952 [0.939, 0.965] | +0.007 [-0.007, +0.023] | 34984 |
| icu-lstm+bi | 0.633 [0.611, 0.654] | +0.056 [+0.044, +0.067] * | 0.606 [0.580, 0.630] | 0.813 [0.791, 0.834] | 0.966 [0.954, 0.976] | +0.021 [+0.011, +0.032] * | 34986 |
| icu-lstm+bi/nostar | 0.630 [0.608, 0.650] | +0.052 [+0.041, +0.064] * | 0.601 [0.577, 0.625] | 0.813 [0.791, 0.834] | 0.964 [0.953, 0.975] | +0.019 [+0.009, +0.030] * | 34986 |
| icu-lstm/nostar | 0.600 [0.579, 0.622] | +0.023 [+0.004, +0.041] * | 0.571 [0.547, 0.596] | 0.785 [0.763, 0.808] | 0.941 [0.926, 0.954] | -0.004 [-0.021, +0.011] | 34984 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 0) | 5-10 chars (n = 0) | >10 chars (n = 1000) |
|---|---|---|---|
| S2ship | (n < 20) | (n < 20) | 0.577 |
| S2 | (n < 20) | (n < 20) | 0.577, Δ +0.000 [+0.000, +0.000] |
| charabia | (n < 20) | (n < 20) | 0.622, Δ +0.045 [+0.028, +0.063] * |
| charabia-exp | (n < 20) | (n < 20) | 0.620, Δ +0.043 [+0.026, +0.061] * |
| icu-auto | (n < 20) | (n < 20) | 0.610, Δ +0.033 [+0.015, +0.050] * |
| icu-auto+bi | (n < 20) | (n < 20) | 0.633, Δ +0.056 [+0.044, +0.067] * |
| icu-dict | (n < 20) | (n < 20) | 0.641, Δ +0.064 [+0.047, +0.080] * |
| icu-dict+bi | (n < 20) | (n < 20) | 0.640, Δ +0.063 [+0.053, +0.074] * |
| icu-lstm | (n < 20) | (n < 20) | 0.610, Δ +0.033 [+0.015, +0.050] * |
| icu-lstm+bi | (n < 20) | (n < 20) | 0.633, Δ +0.056 [+0.044, +0.067] * |


nDCG@10 of every arm minus `icu-auto+bi` (paired bootstrap; `*` = interval excludes zero):

| arm | Δ nDCG@10 vs icu-auto+bi |
|---|---|
| S2ship | -0.056 [-0.067, -0.044] * |
| S2 | -0.056 [-0.067, -0.044] * |
| charabia | -0.011 [-0.025, +0.004] |
| charabia-exp | -0.013 [-0.027, +0.002] |
| icu-auto | -0.023 [-0.035, -0.011] * |
| icu-dict | +0.008 [-0.005, +0.022] |
| icu-dict+bi | +0.008 [-0.001, +0.017] |
| icu-lstm | -0.023 [-0.035, -0.011] * |
| icu-lstm+bi | +0.000 [+0.000, +0.000] |


#### zh (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.392 [0.371, 0.413] | — | 0.370 [0.346, 0.394] | 0.592 [0.564, 0.619] | 0.874 [0.855, 0.892] | — | 8661 |
| S2 | 0.391 [0.371, 0.412] | -0.001 [-0.002, +0.000] | 0.370 [0.347, 0.394] | 0.590 [0.563, 0.617] | 0.873 [0.855, 0.892] | -0.000 [-0.002, +0.000] | 0 |
| S2/nostar | 0.391 [0.371, 0.412] | -0.001 [-0.002, +0.001] | 0.371 [0.347, 0.394] | 0.590 [0.563, 0.617] | 0.873 [0.855, 0.892] | -0.000 [-0.002, +0.000] | 0 |
| S2ship/nostar | 0.392 [0.372, 0.413] | +0.000 [+0.000, +0.001] * | 0.370 [0.346, 0.394] | 0.592 [0.564, 0.619] | 0.874 [0.855, 0.892] | +0.000 [+0.000, +0.000] | 8661 |
| charabia | 0.444 [0.424, 0.464] | +0.052 [+0.038, +0.066] * | 0.426 [0.402, 0.450] | 0.646 [0.620, 0.671] | 0.882 [0.865, 0.899] | +0.008 [-0.004, +0.021] | 35000 |
| charabia-exp | 0.444 [0.424, 0.464] | +0.052 [+0.038, +0.066] * | 0.425 [0.401, 0.449] | 0.648 [0.622, 0.673] | 0.881 [0.864, 0.898] | +0.008 [-0.005, +0.020] | 35000 |
| charabia-exp/nostar | 0.444 [0.424, 0.464] | +0.052 [+0.038, +0.066] * | 0.425 [0.401, 0.449] | 0.648 [0.622, 0.673] | 0.881 [0.864, 0.898] | +0.008 [-0.005, +0.020] | 35000 |
| charabia/nostar | 0.444 [0.424, 0.464] | +0.052 [+0.038, +0.066] * | 0.426 [0.402, 0.451] | 0.646 [0.620, 0.671] | 0.882 [0.865, 0.899] | +0.008 [-0.004, +0.021] | 35000 |
| disp-detect(lindera-ipadic|jieba-search) | 0.409 [0.389, 0.431] | +0.018 [+0.004, +0.032] * | 0.398 [0.373, 0.423] | 0.602 [0.576, 0.629] | 0.865 [0.846, 0.884] | -0.009 [-0.019, +0.001] | 34967 |
| disp-detect(lindera-ipadic|jieba-search)/nostar | 0.414 [0.394, 0.436] | +0.022 [+0.009, +0.037] * | 0.401 [0.377, 0.427] | 0.607 [0.581, 0.634] | 0.869 [0.851, 0.888] | -0.004 [-0.014, +0.005] | 34967 |
| disp-kana-run(lindera-ipadic|jieba-search) | 0.410 [0.389, 0.431] | +0.018 [+0.004, +0.032] * | 0.398 [0.373, 0.424] | 0.602 [0.576, 0.629] | 0.865 [0.846, 0.884] | -0.009 [-0.019, +0.001] | 34967 |
| disp-kana-run(lindera-ipadic|jieba-search)/nostar | 0.414 [0.394, 0.436] | +0.022 [+0.009, +0.037] * | 0.401 [0.377, 0.427] | 0.607 [0.581, 0.634] | 0.869 [0.851, 0.888] | -0.004 [-0.014, +0.005] | 34967 |
| disp-kana-text(lindera-ipadic|jieba-search) | 0.409 [0.389, 0.431] | +0.018 [+0.004, +0.032] * | 0.398 [0.373, 0.423] | 0.602 [0.576, 0.629] | 0.865 [0.846, 0.884] | -0.009 [-0.019, +0.001] | 34967 |
| disp-kana-text(lindera-ipadic|jieba-search)/nostar | 0.414 [0.394, 0.436] | +0.022 [+0.009, +0.037] * | 0.401 [0.377, 0.427] | 0.607 [0.581, 0.634] | 0.869 [0.851, 0.888] | -0.004 [-0.014, +0.005] | 34967 |
| icu-auto | 0.431 [0.411, 0.452] | +0.039 [+0.025, +0.054] * | 0.418 [0.394, 0.442] | 0.627 [0.602, 0.654] | 0.862 [0.844, 0.881] | -0.011 [-0.024, +0.002] | 34974 |
| icu-auto+bi | 0.409 [0.389, 0.431] | +0.017 [+0.011, +0.025] * | 0.390 [0.366, 0.414] | 0.612 [0.586, 0.638] | 0.875 [0.856, 0.893] | +0.001 [-0.008, +0.011] | 34992 |
| icu-auto+bi/nostar | 0.409 [0.389, 0.431] | +0.017 [+0.010, +0.025] * | 0.391 [0.367, 0.415] | 0.610 [0.584, 0.637] | 0.876 [0.858, 0.894] | +0.002 [-0.006, +0.011] | 34992 |
| icu-auto/nostar | 0.430 [0.409, 0.451] | +0.038 [+0.023, +0.053] * | 0.417 [0.393, 0.441] | 0.624 [0.599, 0.650] | 0.858 [0.839, 0.877] | -0.015 [-0.028, -0.003] * | 34974 |
| icu-dict | 0.431 [0.411, 0.452] | +0.039 [+0.025, +0.054] * | 0.418 [0.394, 0.442] | 0.627 [0.602, 0.654] | 0.862 [0.844, 0.881] | -0.011 [-0.024, +0.002] | 34974 |
| icu-dict+bi | 0.409 [0.389, 0.431] | +0.017 [+0.011, +0.025] * | 0.390 [0.366, 0.414] | 0.612 [0.586, 0.638] | 0.875 [0.856, 0.893] | +0.001 [-0.008, +0.011] | 34992 |
| icu-dict+bi/nostar | 0.409 [0.389, 0.431] | +0.017 [+0.010, +0.025] * | 0.391 [0.367, 0.415] | 0.610 [0.584, 0.637] | 0.876 [0.858, 0.894] | +0.002 [-0.006, +0.011] | 34992 |
| icu-dict/nostar | 0.430 [0.409, 0.451] | +0.038 [+0.023, +0.053] * | 0.417 [0.393, 0.441] | 0.624 [0.599, 0.650] | 0.858 [0.839, 0.877] | -0.015 [-0.028, -0.003] * | 34974 |
| jieba-cut | 0.390 [0.369, 0.413] | -0.002 [-0.016, +0.014] | 0.384 [0.359, 0.409] | 0.560 [0.534, 0.588] | 0.827 [0.806, 0.847] | -0.046 [-0.061, -0.031] * | 34967 |
| jieba-cut+bi | 0.394 [0.373, 0.415] | +0.002 [-0.005, +0.009] | 0.375 [0.352, 0.399] | 0.589 [0.563, 0.617] | 0.875 [0.856, 0.893] | +0.001 [-0.007, +0.009] | 34992 |
| jieba-cut+bi/nostar | 0.393 [0.372, 0.414] | +0.001 [-0.006, +0.008] | 0.375 [0.352, 0.399] | 0.587 [0.559, 0.614] | 0.878 [0.860, 0.896] | +0.005 [-0.003, +0.012] | 34992 |
| jieba-cut/nostar | 0.386 [0.365, 0.409] | -0.005 [-0.022, +0.011] | 0.380 [0.356, 0.406] | 0.554 [0.527, 0.582] | 0.813 [0.792, 0.834] | -0.060 [-0.076, -0.045] * | 34967 |
| jieba-search | 0.410 [0.389, 0.431] | +0.018 [+0.004, +0.032] * | 0.398 [0.374, 0.424] | 0.602 [0.577, 0.629] | 0.865 [0.846, 0.884] | -0.009 [-0.019, +0.001] | 34967 |
| jieba-search+bi | 0.395 [0.375, 0.417] | +0.003 [-0.004, +0.011] | 0.376 [0.353, 0.400] | 0.590 [0.563, 0.616] | 0.875 [0.857, 0.894] | +0.002 [-0.006, +0.009] | 34992 |
| jieba-search+bi/nostar | 0.397 [0.377, 0.418] | +0.005 [-0.002, +0.012] | 0.378 [0.355, 0.402] | 0.593 [0.566, 0.620] | 0.876 [0.857, 0.894] | +0.002 [-0.005, +0.009] | 34992 |
| jieba-search/nostar | 0.414 [0.394, 0.436] | +0.022 [+0.009, +0.037] * | 0.401 [0.377, 0.427] | 0.607 [0.581, 0.634] | 0.869 [0.851, 0.888] | -0.004 [-0.014, +0.005] | 34967 |
| lindera-cc-cedict | 0.407 [0.387, 0.429] | +0.015 [-0.000, +0.030] | 0.401 [0.376, 0.426] | 0.586 [0.561, 0.613] | 0.846 [0.827, 0.865] | -0.028 [-0.043, -0.013] * | 34975 |
| lindera-cc-cedict+bi | 0.400 [0.379, 0.422] | +0.008 [+0.001, +0.015] * | 0.383 [0.359, 0.408] | 0.598 [0.572, 0.625] | 0.881 [0.863, 0.899] | +0.007 [-0.001, +0.016] | 34992 |
| lindera-cc-cedict+bi/nostar | 0.402 [0.381, 0.423] | +0.010 [+0.003, +0.017] * | 0.385 [0.360, 0.409] | 0.602 [0.575, 0.629] | 0.877 [0.859, 0.896] | +0.004 [-0.006, +0.013] | 34992 |
| lindera-cc-cedict/nostar | 0.403 [0.382, 0.425] | +0.011 [-0.005, +0.026] | 0.398 [0.374, 0.423] | 0.580 [0.556, 0.606] | 0.843 [0.823, 0.862] | -0.031 [-0.046, -0.016] * | 34975 |
| lindera-jieba | 0.434 [0.414, 0.455] | +0.042 [+0.028, +0.058] * | 0.418 [0.395, 0.442] | 0.633 [0.606, 0.658] | 0.867 [0.849, 0.886] | -0.006 [-0.019, +0.006] | 34973 |
| lindera-jieba+bi | 0.410 [0.390, 0.431] | +0.018 [+0.011, +0.026] * | 0.392 [0.369, 0.416] | 0.611 [0.584, 0.636] | 0.878 [0.860, 0.896] | +0.004 [-0.003, +0.013] | 34992 |
| lindera-jieba+bi/nostar | 0.410 [0.390, 0.431] | +0.018 [+0.011, +0.026] * | 0.392 [0.369, 0.417] | 0.612 [0.585, 0.637] | 0.879 [0.861, 0.897] | +0.005 [-0.002, +0.013] | 34992 |
| lindera-jieba/nostar | 0.434 [0.414, 0.455] | +0.042 [+0.028, +0.057] * | 0.418 [0.396, 0.443] | 0.631 [0.605, 0.656] | 0.864 [0.845, 0.883] | -0.010 [-0.023, +0.003] | 34973 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 0) | 5-10 chars (n = 667) | >10 chars (n = 333) |
|---|---|---|---|
| S2ship | (n < 20) | 0.366 | 0.444 |
| S2 | (n < 20) | 0.365, Δ -0.001 [-0.003, +0.001] | 0.443, Δ -0.000 [-0.002, +0.001] |
| charabia | (n < 20) | 0.439, Δ +0.073 [+0.054, +0.091] * | 0.454, Δ +0.010 [-0.014, +0.034] |
| charabia-exp | (n < 20) | 0.439, Δ +0.073 [+0.054, +0.091] * | 0.453, Δ +0.010 [-0.014, +0.034] |
| disp-detect(lindera-ipadic|jieba-search) | (n < 20) | 0.398, Δ +0.032 [+0.016, +0.049] * | 0.432, Δ -0.012 [-0.038, +0.016] |
| disp-kana-run(lindera-ipadic|jieba-search) | (n < 20) | 0.398, Δ +0.032 [+0.016, +0.049] * | 0.432, Δ -0.012 [-0.038, +0.016] |
| disp-kana-text(lindera-ipadic|jieba-search) | (n < 20) | 0.398, Δ +0.032 [+0.016, +0.049] * | 0.432, Δ -0.012 [-0.038, +0.016] |
| icu-auto | (n < 20) | 0.428, Δ +0.062 [+0.043, +0.079] * | 0.439, Δ -0.005 [-0.030, +0.019] |
| icu-auto+bi | (n < 20) | 0.388, Δ +0.022 [+0.013, +0.032] * | 0.451, Δ +0.008 [-0.005, +0.019] |
| icu-dict | (n < 20) | 0.428, Δ +0.062 [+0.043, +0.079] * | 0.439, Δ -0.005 [-0.030, +0.019] |
| icu-dict+bi | (n < 20) | 0.388, Δ +0.022 [+0.013, +0.032] * | 0.451, Δ +0.008 [-0.005, +0.019] |
| jieba-cut | (n < 20) | 0.384, Δ +0.018 [-0.000, +0.037] | 0.402, Δ -0.041 [-0.068, -0.014] * |
| jieba-cut+bi | (n < 20) | 0.370, Δ +0.004 [-0.005, +0.013] | 0.442, Δ -0.002 [-0.014, +0.010] |
| jieba-search | (n < 20) | 0.399, Δ +0.032 [+0.016, +0.050] * | 0.432, Δ -0.012 [-0.038, +0.016] |
| jieba-search+bi | (n < 20) | 0.373, Δ +0.007 [-0.003, +0.016] | 0.440, Δ -0.004 [-0.017, +0.010] |
| lindera-cc-cedict | (n < 20) | 0.401, Δ +0.035 [+0.016, +0.054] * | 0.419, Δ -0.025 [-0.050, +0.002] |
| lindera-cc-cedict+bi | (n < 20) | 0.380, Δ +0.014 [+0.005, +0.023] * | 0.440, Δ -0.003 [-0.017, +0.010] |
| lindera-jieba | (n < 20) | 0.433, Δ +0.067 [+0.047, +0.085] * | 0.437, Δ -0.006 [-0.030, +0.018] |
| lindera-jieba+bi | (n < 20) | 0.389, Δ +0.023 [+0.015, +0.033] * | 0.452, Δ +0.008 [-0.005, +0.021] |


nDCG@10 of every arm minus `icu-auto+bi` (paired bootstrap; `*` = interval excludes zero):

| arm | Δ nDCG@10 vs icu-auto+bi |
|---|---|
| S2ship | -0.017 [-0.025, -0.011] * |
| S2 | -0.018 [-0.026, -0.011] * |
| charabia | +0.035 [+0.020, +0.049] * |
| charabia-exp | +0.034 [+0.020, +0.048] * |
| disp-detect(lindera-ipadic|jieba-search) | +0.000 [-0.014, +0.014] |
| disp-kana-run(lindera-ipadic|jieba-search) | +0.000 [-0.014, +0.014] |
| disp-kana-text(lindera-ipadic|jieba-search) | +0.000 [-0.014, +0.014] |
| icu-auto | +0.022 [+0.008, +0.035] * |
| icu-dict | +0.022 [+0.008, +0.035] * |
| icu-dict+bi | +0.000 [+0.000, +0.000] |
| jieba-cut | -0.019 [-0.035, -0.004] * |
| jieba-cut+bi | -0.016 [-0.023, -0.008] * |
| jieba-search | +0.000 [-0.014, +0.014] |
| jieba-search+bi | -0.014 [-0.022, -0.007] * |
| lindera-cc-cedict | -0.002 [-0.018, +0.013] |
| lindera-cc-cedict+bi | -0.009 [-0.016, -0.003] * |
| lindera-jieba | +0.025 [+0.011, +0.039] * |
| lindera-jieba+bi | +0.001 [-0.006, +0.007] |


#### Cost per arm (thread CPU time; wall time on a loaded shared host)

| lang | arm | passage prep CPU s | index build CPU s | index build wall s | FTS MB | DB MB | p50 ms | p95 ms |
|---|---|---|---|---|---|---|---|---|
| ja | S2ship | 1.9 | 6.3 | 9.8 | 63.2 | 63.2 | 17.9 | 39.8 |
| ja | S2 | 1.3 | 4.6 | 24.1 | 63.2 | 63.2 | 15.3 | 34.1 |
| ja | charabia | 13.2 | 15.1 | 28.6 | 33.9 | 34.9 | 53.0 | 88.5 |
| ja | charabia-exp | 9.6 | 11.1 | 63.6 | 34.1 | 34.9 | 36.0 | 67.9 |
| ja | disp-detect(lindera-ipadic|jieba-search) | 8.0 | 9.3 | 41.9 | 34.1 | 34.7 | 31.3 | 65.3 |
| ja | disp-kana-run(lindera-ipadic|jieba-search) | 6.1 | 7.7 | 36.0 | 34.3 | 34.4 | 52.2 | 81.9 |
| ja | disp-kana-text(lindera-ipadic|jieba-search) | 7.2 | 8.7 | 33.5 | 34.1 | 34.7 | 29.0 | 48.9 |
| ja | icu-auto | 6.0 | 8.0 | 37.2 | 34.1 | 34.7 | 44.2 | 63.6 |
| ja | icu-auto+bi | 7.7 | 11.9 | 29.4 | 94.4 | 95.2 | 49.4 | 80.3 |
| ja | icu-dict | 5.9 | 7.5 | 10.8 | 34.1 | 34.7 | 40.5 | 59.3 |
| ja | icu-dict+bi | 7.2 | 12.1 | 16.7 | 94.4 | 95.2 | 52.8 | 87.1 |
| ja | lindera-ipadic | 10.1 | 12.0 | 22.3 | 34.1 | 34.4 | 41.7 | 70.5 |
| ja | lindera-ipadic+bi | 13.6 | 19.9 | 30.1 | 94.3 | 95.4 | 64.6 | 116.0 |
| ja | lindera-ipadic-base | 12.9 | 15.0 | 58.1 | 34.4 | 35.6 | 39.8 | 75.4 |
| ja | lindera-ipadic-neologd | 8.1 | 9.6 | 44.6 | 34.2 | 34.2 | 30.2 | 50.8 |
| ja | lindera-ipadic-search | 6.3 | 7.9 | 29.6 | 34.0 | 34.6 | 33.8 | 62.8 |
| ja | lindera-jumandic | 9.2 | 10.9 | 17.8 | 33.8 | 34.3 | 47.1 | 68.6 |
| ja | lindera-sudachidict | 7.1 | 8.5 | 28.5 | 34.3 | 34.3 | 46.4 | 73.4 |
| ja | lindera-unidic | 8.7 | 10.5 | 24.7 | 34.3 | 34.8 | 45.7 | 71.9 |
| ja | lindera-unidic+bi | 12.4 | 18.3 | 98.0 | 94.4 | 95.1 | 45.4 | 77.0 |
| ja | lindera-unidic-base | 15.0 | 16.8 | 38.1 | 37.8 | 38.6 | 32.8 | 53.9 |
| ja | lindera-unidic-csj | 17.7 | 19.2 | 85.2 | 34.3 | 34.8 | 31.2 | 50.3 |
| ja | lindera-unidic-cwj | 17.0 | 18.9 | 21.6 | 34.3 | 34.8 | 47.4 | 74.7 |
| ja | lindera-unidic-search | 11.8 | 13.8 | 16.8 | 34.3 | 34.8 | 50.2 | 79.2 |
| ko | S2ship | 1.9 | 4.3 | 29.0 | 41.5 | 41.8 | 7.6 | 32.0 |
| ko | S2 | 1.7 | 4.2 | 15.5 | 41.4 | 41.8 | 7.2 | 35.1 |
| ko | charabia | 7.5 | 9.6 | 75.8 | 57.4 | 57.5 | 40.5 | 120.5 |
| ko | charabia-exp | 11.1 | 13.8 | 81.5 | 57.6 | 57.6 | 39.7 | 116.6 |
| ko | icu-auto | 3.5 | 5.6 | 18.8 | 41.4 | 41.9 | 5.1 | 22.4 |
| ko | jieba-cut | 3.4 | 5.5 | 18.1 | 41.4 | 42.0 | 5.5 | 24.0 |
| ko | lindera-ipadic | 3.8 | 5.8 | 9.8 | 41.4 | 41.9 | 6.6 | 27.6 |
| ko | lindera-ko-dic | 9.2 | 10.8 | 43.0 | 31.2 | 32.0 | 35.6 | 70.6 |
| ko | lindera-ko-dic+bi | 16.2 | 20.3 | 52.3 | 70.3 | 71.0 | 40.7 | 98.9 |
| ko | lindera-ko-nori | 11.7 | 12.9 | 32.1 | 22.3 | 22.3 | 26.4 | 41.1 |
| ko | lindera-ko-nori+bi | 12.9 | 15.2 | 47.3 | 61.0 | 62.0 | 20.9 | 38.4 |
| ko | multi(lindera-ko-dic|icu-dict) | 7.8 | 9.0 | 32.0 | 31.1 | 31.9 | 25.0 | 50.3 |
| ko | multi(lindera-ko-nori|icu-dict) | 10.8 | 11.9 | 14.5 | 22.2 | 22.2 | 19.8 | 31.1 |
| th | S2ship | 8.8 | 13.5 | 42.8 | 131.4 | 132.9 | 195.0 | 433.6 |
| th | S2 | 4.7 | 8.8 | 18.9 | 131.4 | 132.9 | 181.1 | 418.4 |
| th | charabia | 4.8 | 6.9 | 30.0 | 47.4 | 47.5 | 36.1 | 77.9 |
| th | charabia-exp | 9.7 | 12.0 | 63.9 | 47.6 | 47.7 | 21.9 | 53.8 |
| th | icu-auto | 155.8 | 158.4 | 189.6 | 60.2 | 61.1 | 35.7 | 75.5 |
| th | icu-auto+bi | 191.0 | 199.0 | 245.1 | 183.6 | 185.7 | 249.8 | 564.4 |
| th | icu-dict | 14.9 | 17.7 | 22.4 | 59.8 | 59.8 | 38.4 | 78.3 |
| th | icu-dict+bi | 25.5 | 32.7 | 105.9 | 182.9 | 184.0 | 245.7 | 540.7 |
| th | icu-lstm | 166.7 | 168.9 | 173.2 | 60.2 | 61.1 | 31.6 | 66.2 |
| th | icu-lstm+bi | 194.5 | 202.5 | 503.9 | 183.6 | 185.7 | 317.7 | 720.2 |
| zh | S2ship | 1.4 | 3.9 | 20.5 | 45.8 | 45.8 | 3.7 | 8.2 |
| zh | S2 | 0.8 | 4.4 | 25.6 | 45.7 | 45.7 | 3.1 | 7.1 |
| zh | charabia | 4.5 | 5.5 | 9.0 | 24.4 | 24.9 | 9.2 | 28.8 |
| zh | charabia-exp | 3.4 | 4.5 | 16.1 | 24.6 | 25.1 | 7.5 | 22.5 |
| zh | disp-detect(lindera-ipadic|jieba-search) | 4.1 | 5.5 | 6.8 | 29.5 | 30.1 | 7.4 | 27.3 |
| zh | disp-kana-run(lindera-ipadic|jieba-search) | 2.3 | 3.6 | 17.0 | 29.5 | 30.1 | 7.8 | 27.8 |
| zh | disp-kana-text(lindera-ipadic|jieba-search) | 2.6 | 3.8 | 27.5 | 29.4 | 30.1 | 7.0 | 23.9 |
| zh | icu-auto | 3.2 | 4.8 | 6.6 | 25.8 | 26.7 | 8.5 | 31.6 |
| zh | icu-auto+bi | 5.7 | 11.4 | 84.2 | 68.4 | 69.0 | 13.9 | 46.9 |
| zh | icu-dict | 3.5 | 5.1 | 50.2 | 25.8 | 26.7 | 9.9 | 34.3 |
| zh | icu-dict+bi | 5.5 | 10.7 | 23.1 | 68.4 | 69.0 | 12.2 | 45.1 |
| zh | jieba-cut | 2.3 | 4.1 | 17.4 | 26.1 | 26.1 | 8.3 | 33.6 |
| zh | jieba-cut+bi | 3.3 | 6.5 | 33.0 | 68.0 | 68.4 | 8.1 | 29.1 |
| zh | jieba-search | 2.5 | 4.0 | 46.9 | 29.4 | 30.1 | 6.0 | 21.7 |
| zh | jieba-search+bi | 2.8 | 6.7 | 82.6 | 70.8 | 71.8 | 11.9 | 42.2 |
| zh | lindera-cc-cedict | 4.7 | 5.9 | 15.4 | 25.7 | 26.6 | 8.8 | 28.8 |
| zh | lindera-cc-cedict+bi | 4.0 | 7.9 | 80.0 | 68.3 | 69.1 | 13.4 | 39.4 |
| zh | lindera-jieba | 5.2 | 6.6 | 27.4 | 26.0 | 26.9 | 10.4 | 26.1 |
| zh | lindera-jieba+bi | 5.3 | 9.5 | 29.7 | 68.4 | 69.4 | 17.8 | 45.6 |

S2 nDCG@10 per language file above: [0.571, 0.507, 0.577, 0.391]


### Segmenter dispatch: zh vs ja vs th (Han-only text)

Counts on the subsets (`segeval scripts`, n passages = 35,000 per language):

| subset | passages with Han | with Kana | Han but no kana | queries (n = 1000) |
|---|---|---|---|---|
| ja | 34,834 | 34,664 | 307 (0.9% of Han passages) | 1000 with kana, 0 Han-only |
| zh | 34,992 | 146 (0.4%) | 34,846 | 0 with kana, 1000 Han-only |
| ja title lookups (1000 queries) | as ja | as ja | as ja | 928 with Han, 846 of them (91.2%) without kana |
| zh title lookups | as zh | as zh | as zh | 1000 Han-only |

Three rules, each cutting a Han+Kana piece with the Japanese segmenter (`lindera-ipadic`) or the Chinese one
(`jieba-search`), index and query by the same function: kana inside the piece (`disp-kana-run`), kana anywhere in the
passage or query (`disp-kana-text`), `whatlang` restricted to Mandarin/Japanese over the passage or query
(`disp-detect`). The language-agnostic rule is `icu-dict` (one segmenter for all Han). nDCG@10 delta to `S2ship`:

| rule | zh questions | ja questions | zh title lookups | ja title lookups |
|---|---|---|---|---|
| oracle: right segmenter for the known language | +0.018 [+0.004, +0.032] (`jieba-search`) | +0.018 [+0.005, +0.031] (`lindera-ipadic`) | -0.012 [-0.019, -0.006] (`jieba-search`) | -0.022 [-0.031, -0.014] (`lindera-ipadic`) |
| `disp-kana-run` | +0.018 [+0.004, +0.032] | +0.001 [-0.012, +0.015] | not run | not run |
| `disp-kana-text` | +0.018 [+0.004, +0.032] | +0.005 [-0.008, +0.018] | -0.012 [-0.018, -0.005] | -0.007 [-0.018, +0.005] |
| `disp-detect` | +0.018 [+0.004, +0.032] | +0.005 [-0.008, +0.018] | not run | not run |
| ICU for all Han (`icu-dict`) | +0.039 [+0.025, +0.054] | +0.018 [+0.004, +0.032] | -0.032 [-0.041, -0.023] | -0.019 [-0.029, -0.011] |
| ICU + bigrams (`icu-dict+bi`; zh lookups: `icu-auto+bi`) | +0.017 [+0.011, +0.025] | +0.015 [+0.007, +0.022] | +0.004 [+0.000, +0.007] | +0.007 [+0.002, +0.012] |

Reading: on zh every rule equals the Chinese segmenter (no zh query and 0.4% of passages hold kana), so the rule is
free there. On ja the per-text and per-run rules cost 0.013 and 0.017 nDCG@10 against the oracle on questions
(`disp-kana-text` minus `lindera-ipadic` = -0.013): passage titles are Han-only and therefore go to the Chinese
segmenter while the questions, which always hold kana, go to the Japanese one, so title tokens and query tokens
disagree (this explanation is consistent with the numbers; it was not isolated by a per-field experiment). Short
Han-only queries make the disagreement visible in its extreme form: `charabia`, which detects the language per text,
scores 0.536 on the ja title lookups against 0.922 for S2ship (-0.386 [-0.415, -0.357]; Recall@100 -0.274). A
language-agnostic segmenter has no index/query disagreement by construction. ICU is NOT always within the interval of the
best specialised arm: in zh `charabia` (+0.013) and `lindera-jieba` (+0.003) beat ICU words-only on questions, and in ja
the unidic family beats `icu-dict+bi` by +0.014 to +0.021 (tables below); but with bigrams added, ICU equals the best
specialised zh arm (`lindera-jieba+bi` +0.001 [-0.006, +0.007] vs `icu-auto+bi`) and the ja gap to unidic is the
dictionary, not the dispatch. No dispatch rule beats using one segmenter for all Han text, so none is needed.

Thai needs no dispatch (a script of its own). Korean needs none either: Hangul is its own class and the Korean
segmenter targets only that class (`multi(lindera-ko-nori|icu-dict)`: ko +0.067, identical to `lindera-ko-nori`).

### Short queries (title lookups)

MIRACL has almost no query below 5 script characters (zh 0 of 1000, ja 1, ko 5, th 0), so the questions say nothing
about 2-4 character queries. The separate probe: every distinct passage title of 1 to 4 Han/Kana/Hangul/Thai
characters is a query and every passage with that title is relevant (`segeval titlequeries`, seed 42, at most 1000
queries; zh 1000, ja 1000, ko 1000, th 316). Words alone LOSE on these queries in every language measured, and words
UNION bigrams recovers the loss: zh `icu` -0.032 [-0.041, -0.023] words only vs +0.004 [+0.000, +0.007] with bigrams;
ja `icu` -0.019 vs +0.007 [+0.002, +0.012]; ko `nori` -0.021 vs +0.015; the exception is Thai, where words beat
bigrams on lookups too (`icu-auto` +0.144 [+0.107, +0.181], `icu-auto+bi` +0.175 [+0.141, +0.208]). Tables:
`results/segment-eval/title.md`.

### Mixed-language text and robustness (tests in `src/arms.rs`, `cargo test -p sch-docbench`)

- Korean text with an English identifier, a Chinese quote and a Thai word: each run goes to its own segmenter
  (`a_mixed_language_text_gives_each_run_to_its_own_segmenter`, tagged test segmenters).
- An identifier glued to Hangul or Han (`getUserName을`, `调用Store::open`) still splits into its words in every
  run-based arm because expansion runs after segmentation (the 0.6.0 guarantee); the frozen S2 order loses it
  (`an_identifier_glued_to_hangul_or_han_still_splits_into_its_words`).
- Dispatch rules, index and query side, including the disagreement of a Han-only query against a Japanese passage
  (`a_short_han_only_query_and_a_japanese_passage_can_disagree_under_a_per_text_rule`).
- No panic and byte-identical output on a second call for EVERY arm (S2, S2ship, icu x3, jieba x2, charabia x2, all
  fifteen lindera dictionary arms, both multi/dispatch shapes) on empty and whitespace-only strings, ZWJ emoji
  sequences with CJK, Thai with stacked marks, combining marks after kana, CJK glued to Latin identifiers,
  punctuation-only text, NUL bytes, RTL override with Arabic and Japanese, and 200,000-character runs of Han, Thai,
  Hangul and kana (the release profile has `panic = abort`). With all features on: 64 tests passed,
  `cargo test --release -p sch-docbench --features icu,jieba,charabia-all,lindera-fs`, log
  `no_arm_panics_and_every_arm_is_deterministic_on_multibyte_edge_cases ... ok`. This shows no panic on those inputs;
  it does not prove none on others (see Not verified).
- The `S2` arm ranks identically to the frozen S2 FTS system of the benchmark (`the_s2_arm_ranks_exactly_like_the_frozen_s2_system_of_the_benchmark`),
  a checkpoint is reused instead of recomputed, a script-title query set is built correctly.

### Does ICU really segment Thai, and do charabia and ICU differ from per-character bigrams?

`segeval tokens <arm> <file>` on the first five MIRACL th passages (first 220 characters each): `S2ship` emits
overlapping character pairs (หม มู ู่ ่บ ...), `icu-auto` emits words (หมู่ บ้าน บุศรินทร์ วง แหวน ...; LSTM model
for Thai, with occasional over-merges such as อาโอกิริเพื่อ and one wrong split อร รถ), `icu-dict` emits dictionary
words but breaks unknown names into 1-2 character fragments (บุ ศริ นท ร์, อา โอ กิริเ พื่ อไ ม่ใ ห้ร่ า งก า ยสู ญส ลาย),
`icu-lstm` is the same as `icu-auto`, `charabia` emits words from its nlpo3 dictionary but its Thai normaliser deletes
nonspacing marks, so หมู่บ้าน becomes `หมบาน`, เป็น becomes `เปน` and ได้ becomes `ได` (different words conflate,
identically at index and query time). Neither ICU nor charabia falls back to per-character output for Thai.

### charabia: normalisation and the identifier expansion

charabia lowercases, applies NFKD for Latin (`Café` -> `cafe`, `Grundstücksverkehr` -> `grundstucksverkehr`, `ﬁnal` ->
`final`), removes nonspacing marks from Latin, Thai, Hebrew and Arabic, converts Chinese variants, splits the Arabic
article (`الكتاب` -> `ال كتاب`) and drops punctuation. Run alone it turns `getUserName` into `getusername` (case is
gone before our expansion could split it); run after our expansion (`charabia-exp`) the words survive
(`getusername get user name`) at the price of folding case and accents. On the MIRACL control languages the folding
is neutral to slightly positive (en +0.002, de +0.003, es +0.001, fr +0.001, all intervals include 0; ru +0.005 and
hi +0.004 exclude it; ar +0.038 [+0.023, +0.053]). `german-segmentation` did not split any of five German compounds (`Bundesgartenschau`,
`Donaudampfschifffahrtsgesellschaft`, `Pressekonferenz`, `Kinderbetreuung`, `Arbeitszeitregelung`) in a clear German
sentence (output checked by eye, one sentence); its dictionary lists capitalised entries
(`charabia-0.10.0/dictionaries/txt/german/words.txt:12-`), which may be why lowercase compound tails do not match (a
guess, not tested). The crate only compiles
`german-segmentation` together with `thai` or `khmer` (error `unresolved import crate::segmenter::utils`, because
`mod utils` is gated on those two features in `charabia-0.10.0/src/segmenter/mod.rs:41-42`).

### Controls (languages the arms must not move)

Every icu, jieba and lindera arm leaves en, ru, de, es, fr, ar and hi at 0.000 within 0.002 nDCG@10; the number of
passages whose indexed text differs from S2 is the proof (e.g. en 12 to 121 passages that contain a few Han or
Hangul characters, 0 for the Korean dictionary arm on de). Only `charabia` and `charabia-exp` move them, as above.
The control tables are `results/segment-eval/controls.md` (reproduced below). Korean as a control for the zh/ja
arms: `icu-auto`, `jieba-cut`, `lindera-ipadic` move ko by -0.001 to 0.000 (hanja passages only).

### Tables: short title lookups (zh, ja, ko, th)

Queries are passage titles of 1 to 4 script characters (see Short queries). Baseline `S2ship`.

#### ja-title (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.922 [0.910, 0.935] | — | 0.906 [0.890, 0.921] | 0.980 [0.971, 0.988] | 0.997 [0.994, 1.000] | — | 7630 |
| S2ship/nostar | 0.922 [0.910, 0.935] | +0.000 [+0.000, +0.000] | 0.906 [0.890, 0.921] | 0.980 [0.971, 0.988] | 0.997 [0.994, 1.000] | +0.000 [+0.000, +0.000] | 7630 |
| charabia | 0.536 [0.507, 0.565] | -0.386 [-0.415, -0.357] * | 0.521 [0.491, 0.550] | 0.601 [0.571, 0.631] | 0.723 [0.695, 0.750] | -0.274 [-0.302, -0.246] * | 35000 |
| charabia/nostar | 0.539 [0.510, 0.567] | -0.384 [-0.412, -0.354] * | 0.525 [0.495, 0.554] | 0.600 [0.570, 0.631] | 0.723 [0.695, 0.750] | -0.274 [-0.302, -0.246] * | 35000 |
| disp-kana-text(lindera-ipadic|jieba-search) | 0.915 [0.901, 0.930] | -0.007 [-0.018, +0.005] | 0.901 [0.885, 0.917] | 0.965 [0.954, 0.976] | 0.993 [0.988, 0.998] | -0.004 [-0.009, +0.001] | 34949 |
| disp-kana-text(lindera-ipadic|jieba-search)/nostar | 0.919 [0.906, 0.933] | -0.003 [-0.014, +0.009] | 0.905 [0.889, 0.921] | 0.968 [0.958, 0.979] | 0.994 [0.989, 0.998] | -0.003 [-0.009, +0.001] | 34949 |
| icu-auto | 0.903 [0.888, 0.917] | -0.019 [-0.029, -0.011] * | 0.885 [0.868, 0.901] | 0.968 [0.958, 0.978] | 0.997 [0.994, 1.000] | +0.000 [-0.003, +0.004] | 34945 |
| icu-auto/nostar | 0.907 [0.893, 0.921] | -0.015 [-0.025, -0.006] * | 0.889 [0.872, 0.905] | 0.971 [0.961, 0.981] | 0.997 [0.994, 1.000] | +0.000 [-0.003, +0.004] | 34945 |
| icu-dict | 0.903 [0.888, 0.917] | -0.019 [-0.029, -0.011] * | 0.885 [0.868, 0.901] | 0.968 [0.958, 0.978] | 0.997 [0.994, 1.000] | +0.000 [-0.003, +0.004] | 34945 |
| icu-dict+bi | 0.929 [0.917, 0.942] | +0.007 [+0.002, +0.012] * | 0.916 [0.901, 0.931] | 0.980 [0.971, 0.988] | 0.999 [0.996, 1.000] | +0.002 [+0.000, +0.004] | 34971 |
| icu-dict+bi/nostar | 0.932 [0.920, 0.944] | +0.010 [+0.004, +0.016] * | 0.919 [0.905, 0.933] | 0.982 [0.973, 0.989] | 0.999 [0.996, 1.000] | +0.002 [+0.000, +0.004] | 34971 |
| icu-dict/nostar | 0.907 [0.893, 0.921] | -0.015 [-0.025, -0.006] * | 0.889 [0.872, 0.905] | 0.971 [0.961, 0.981] | 0.997 [0.994, 1.000] | +0.000 [-0.003, +0.004] | 34945 |
| lindera-ipadic | 0.900 [0.885, 0.914] | -0.022 [-0.031, -0.014] * | 0.880 [0.862, 0.896] | 0.970 [0.959, 0.979] | 0.997 [0.993, 1.000] | -0.000 [-0.004, +0.003] | 34945 |
| lindera-ipadic+bi | 0.929 [0.917, 0.941] | +0.007 [+0.002, +0.012] * | 0.915 [0.900, 0.929] | 0.981 [0.972, 0.988] | 0.999 [0.996, 1.000] | +0.002 [+0.000, +0.004] | 34971 |
| lindera-ipadic+bi/nostar | 0.932 [0.920, 0.944] | +0.009 [+0.004, +0.015] * | 0.918 [0.903, 0.932] | 0.983 [0.974, 0.990] | 0.999 [0.996, 1.000] | +0.002 [+0.000, +0.004] | 34971 |
| lindera-ipadic/nostar | 0.905 [0.890, 0.918] | -0.018 [-0.027, -0.008] * | 0.885 [0.868, 0.901] | 0.973 [0.963, 0.982] | 0.997 [0.993, 1.000] | -0.000 [-0.004, +0.003] | 34945 |
| lindera-unidic | 0.904 [0.890, 0.919] | -0.018 [-0.027, -0.009] * | 0.885 [0.867, 0.901] | 0.970 [0.959, 0.980] | 0.995 [0.990, 0.999] | -0.002 [-0.006, +0.002] | 34944 |
| lindera-unidic/nostar | 0.907 [0.893, 0.921] | -0.015 [-0.024, -0.006] * | 0.888 [0.871, 0.905] | 0.972 [0.962, 0.981] | 0.995 [0.990, 0.999] | -0.002 [-0.006, +0.002] | 34944 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 1000) | 5-10 chars (n = 0) | >10 chars (n = 0) |
|---|---|---|---|
| S2ship | 0.922 | (n < 20) | (n < 20) |
| charabia | 0.536, Δ -0.386 [-0.415, -0.357] * | (n < 20) | (n < 20) |
| disp-kana-text(lindera-ipadic|jieba-search) | 0.915, Δ -0.007 [-0.018, +0.005] | (n < 20) | (n < 20) |
| icu-auto | 0.903, Δ -0.019 [-0.029, -0.011] * | (n < 20) | (n < 20) |
| icu-dict | 0.903, Δ -0.019 [-0.029, -0.011] * | (n < 20) | (n < 20) |
| icu-dict+bi | 0.929, Δ +0.007 [+0.002, +0.012] * | (n < 20) | (n < 20) |
| lindera-ipadic | 0.900, Δ -0.022 [-0.031, -0.014] * | (n < 20) | (n < 20) |
| lindera-ipadic+bi | 0.929, Δ +0.007 [+0.002, +0.012] * | (n < 20) | (n < 20) |
| lindera-unidic | 0.904, Δ -0.018 [-0.027, -0.009] * | (n < 20) | (n < 20) |


#### ko-title (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.893 [0.879, 0.907] | — | 0.883 [0.866, 0.899] | 0.956 [0.944, 0.967] | 0.995 [0.991, 0.998] | — | 5688 |
| S2ship/nostar | 0.893 [0.879, 0.907] | +0.000 [+0.000, +0.000] | 0.883 [0.866, 0.899] | 0.956 [0.944, 0.967] | 0.995 [0.991, 0.998] | +0.000 [+0.000, +0.000] | 5688 |
| charabia | 0.860 [0.844, 0.876] | -0.033 [-0.044, -0.022] * | 0.845 [0.826, 0.864] | 0.938 [0.924, 0.951] | 0.993 [0.989, 0.997] | -0.002 [-0.006, +0.002] | 35000 |
| charabia/nostar | 0.891 [0.877, 0.906] | -0.002 [-0.012, +0.007] | 0.881 [0.865, 0.898] | 0.954 [0.942, 0.965] | 0.995 [0.991, 0.998] | +0.000 [-0.004, +0.004] | 35000 |
| lindera-ko-dic | 0.886 [0.871, 0.901] | -0.007 [-0.016, +0.002] | 0.876 [0.860, 0.894] | 0.951 [0.938, 0.962] | 0.995 [0.991, 0.998] | +0.000 [-0.004, +0.004] | 34941 |
| lindera-ko-dic/nostar | 0.893 [0.879, 0.908] | -0.000 [-0.009, +0.009] | 0.883 [0.868, 0.900] | 0.955 [0.944, 0.966] | 0.995 [0.991, 0.998] | +0.000 [-0.004, +0.004] | 34941 |
| lindera-ko-nori | 0.873 [0.857, 0.889] | -0.021 [-0.032, -0.010] * | 0.861 [0.844, 0.880] | 0.943 [0.930, 0.956] | 0.990 [0.984, 0.995] | -0.005 [-0.011, +0.000] | 34946 |
| lindera-ko-nori+bi | 0.909 [0.896, 0.922] | +0.015 [+0.010, +0.021] * | 0.902 [0.887, 0.917] | 0.964 [0.953, 0.974] | 0.998 [0.996, 1.000] | +0.003 [+0.000, +0.006] * | 34987 |
| lindera-ko-nori+bi/nostar | 0.909 [0.896, 0.922] | +0.016 [+0.011, +0.022] * | 0.902 [0.887, 0.917] | 0.964 [0.953, 0.974] | 0.998 [0.996, 1.000] | +0.003 [+0.001, +0.006] * | 34987 |
| lindera-ko-nori/nostar | 0.878 [0.863, 0.894] | -0.015 [-0.026, -0.005] * | 0.867 [0.850, 0.885] | 0.946 [0.934, 0.958] | 0.992 [0.986, 0.996] | -0.003 [-0.009, +0.001] | 34946 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 1000) | 5-10 chars (n = 0) | >10 chars (n = 0) |
|---|---|---|---|
| S2ship | 0.893 | (n < 20) | (n < 20) |
| charabia | 0.860, Δ -0.033 [-0.044, -0.022] * | (n < 20) | (n < 20) |
| lindera-ko-dic | 0.886, Δ -0.007 [-0.016, +0.002] | (n < 20) | (n < 20) |
| lindera-ko-nori | 0.873, Δ -0.021 [-0.032, -0.010] * | (n < 20) | (n < 20) |
| lindera-ko-nori+bi | 0.909, Δ +0.015 [+0.010, +0.021] * | (n < 20) | (n < 20) |


#### th-title (n = 316 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.460 [0.414, 0.506] | — | 0.429 [0.381, 0.477] | 0.603 [0.551, 0.656] | 0.840 [0.799, 0.876] | — | 221 |
| S2ship/nostar | 0.460 [0.414, 0.506] | +0.000 [+0.000, +0.000] | 0.429 [0.381, 0.477] | 0.603 [0.551, 0.656] | 0.840 [0.799, 0.876] | +0.000 [+0.000, +0.000] | 221 |
| charabia | 0.410 [0.366, 0.453] | -0.049 [-0.093, -0.011] * | 0.382 [0.335, 0.427] | 0.559 [0.506, 0.608] | 0.810 [0.766, 0.851] | -0.030 [-0.074, +0.014] | 35000 |
| charabia/nostar | 0.493 [0.447, 0.537] | +0.033 [-0.012, +0.075] | 0.459 [0.411, 0.505] | 0.660 [0.608, 0.712] | 0.896 [0.863, 0.927] | +0.056 [+0.018, +0.095] * | 35000 |
| icu-auto | 0.604 [0.561, 0.649] | +0.144 [+0.107, +0.181] * | 0.562 [0.516, 0.611] | 0.762 [0.716, 0.806] | 0.938 [0.912, 0.962] | +0.099 [+0.065, +0.138] * | 34984 |
| icu-auto+bi | 0.635 [0.589, 0.679] | +0.175 [+0.141, +0.208] * | 0.598 [0.550, 0.646] | 0.784 [0.739, 0.828] | 0.951 [0.927, 0.972] | +0.111 [+0.079, +0.148] * | 34986 |
| icu-auto+bi/nostar | 0.695 [0.654, 0.737] | +0.235 [+0.198, +0.273] * | 0.656 [0.611, 0.703] | 0.846 [0.806, 0.882] | 0.966 [0.946, 0.983] | +0.126 [+0.094, +0.164] * | 34986 |
| icu-auto/nostar | 0.693 [0.653, 0.734] | +0.233 [+0.189, +0.275] * | 0.656 [0.612, 0.701] | 0.838 [0.796, 0.876] | 0.965 [0.944, 0.983] | +0.125 [+0.090, +0.167] * | 34984 |
| icu-dict | 0.568 [0.523, 0.614] | +0.108 [+0.072, +0.145] * | 0.533 [0.484, 0.582] | 0.720 [0.670, 0.766] | 0.926 [0.897, 0.951] | +0.086 [+0.051, +0.122] * | 34984 |
| icu-dict/nostar | 0.653 [0.609, 0.696] | +0.193 [+0.154, +0.233] * | 0.620 [0.574, 0.666] | 0.792 [0.749, 0.834] | 0.965 [0.944, 0.982] | +0.125 [+0.092, +0.164] * | 34984 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 316) | 5-10 chars (n = 0) | >10 chars (n = 0) |
|---|---|---|---|
| S2ship | 0.460 | (n < 20) | (n < 20) |
| charabia | 0.410, Δ -0.049 [-0.093, -0.011] * | (n < 20) | (n < 20) |
| icu-auto | 0.604, Δ +0.144 [+0.107, +0.181] * | (n < 20) | (n < 20) |
| icu-auto+bi | 0.635, Δ +0.175 [+0.141, +0.208] * | (n < 20) | (n < 20) |
| icu-dict | 0.568, Δ +0.108 [+0.072, +0.145] * | (n < 20) | (n < 20) |


nDCG@10 of every arm minus `icu-auto+bi` (paired bootstrap; `*` = interval excludes zero):

| arm | Δ nDCG@10 vs icu-auto+bi |
|---|---|
| S2ship | -0.175 [-0.208, -0.141] * |
| charabia | -0.225 [-0.267, -0.185] * |
| icu-auto | -0.031 [-0.047, -0.016] * |
| icu-dict | -0.067 [-0.095, -0.042] * |


#### zh-title (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.933 [0.922, 0.944] | — | 0.922 [0.909, 0.935] | 0.979 [0.970, 0.986] | 0.998 [0.995, 1.000] | — | 8661 |
| S2ship/nostar | 0.933 [0.922, 0.944] | +0.000 [+0.000, +0.000] | 0.922 [0.909, 0.935] | 0.979 [0.970, 0.986] | 0.998 [0.995, 1.000] | +0.000 [+0.000, +0.000] | 8661 |
| charabia | 0.894 [0.879, 0.908] | -0.039 [-0.049, -0.030] * | 0.880 [0.864, 0.896] | 0.955 [0.943, 0.966] | 0.993 [0.987, 0.997] | -0.005 [-0.010, -0.002] * | 35000 |
| charabia/nostar | 0.894 [0.879, 0.908] | -0.039 [-0.049, -0.030] * | 0.880 [0.864, 0.896] | 0.955 [0.943, 0.966] | 0.993 [0.987, 0.997] | -0.005 [-0.010, -0.002] * | 35000 |
| disp-kana-text(lindera-ipadic|jieba-search) | 0.922 [0.909, 0.934] | -0.012 [-0.018, -0.005] * | 0.909 [0.894, 0.923] | 0.972 [0.963, 0.981] | 0.995 [0.991, 0.999] | -0.002 [-0.005, -0.001] * | 34967 |
| disp-kana-text(lindera-ipadic|jieba-search)/nostar | 0.925 [0.913, 0.937] | -0.008 [-0.014, -0.002] * | 0.914 [0.899, 0.928] | 0.974 [0.965, 0.982] | 0.997 [0.993, 1.000] | -0.001 [-0.003, +0.000] | 34967 |
| icu-auto | 0.901 [0.887, 0.915] | -0.032 [-0.041, -0.023] * | 0.886 [0.870, 0.902] | 0.964 [0.954, 0.974] | 0.997 [0.993, 1.000] | -0.001 [-0.003, +0.000] | 34974 |
| icu-auto+bi | 0.937 [0.926, 0.948] | +0.004 [+0.000, +0.007] * | 0.925 [0.912, 0.938] | 0.980 [0.971, 0.987] | 0.998 [0.995, 1.000] | +0.000 [+0.000, +0.000] | 34992 |
| icu-auto+bi/nostar | 0.938 [0.927, 0.949] | +0.005 [+0.002, +0.008] * | 0.927 [0.914, 0.939] | 0.980 [0.972, 0.987] | 0.998 [0.995, 1.000] | +0.000 [+0.000, +0.000] | 34992 |
| icu-auto/nostar | 0.902 [0.888, 0.916] | -0.031 [-0.041, -0.022] * | 0.887 [0.871, 0.903] | 0.965 [0.954, 0.975] | 0.997 [0.993, 1.000] | -0.001 [-0.003, +0.000] | 34974 |
| icu-dict | 0.901 [0.887, 0.915] | -0.032 [-0.041, -0.023] * | 0.886 [0.870, 0.902] | 0.964 [0.954, 0.974] | 0.997 [0.993, 1.000] | -0.001 [-0.003, +0.000] | 34974 |
| icu-dict/nostar | 0.902 [0.888, 0.916] | -0.031 [-0.041, -0.022] * | 0.887 [0.871, 0.903] | 0.965 [0.954, 0.975] | 0.997 [0.993, 1.000] | -0.001 [-0.003, +0.000] | 34974 |
| jieba-cut | 0.924 [0.911, 0.936] | -0.009 [-0.016, -0.003] * | 0.912 [0.897, 0.926] | 0.973 [0.963, 0.981] | 0.998 [0.995, 1.000] | +0.000 [+0.000, +0.000] | 34967 |
| jieba-cut/nostar | 0.925 [0.913, 0.937] | -0.008 [-0.015, -0.002] * | 0.912 [0.898, 0.926] | 0.974 [0.965, 0.982] | 0.998 [0.995, 1.000] | +0.000 [-0.000, +0.002] | 34967 |
| jieba-search | 0.921 [0.908, 0.934] | -0.012 [-0.019, -0.006] * | 0.908 [0.893, 0.923] | 0.972 [0.963, 0.981] | 0.995 [0.991, 0.999] | -0.002 [-0.005, -0.001] * | 34967 |
| jieba-search+bi | 0.938 [0.927, 0.949] | +0.005 [+0.001, +0.008] * | 0.926 [0.913, 0.939] | 0.981 [0.973, 0.988] | 0.997 [0.994, 1.000] | -0.000 [-0.002, +0.000] | 34992 |
| jieba-search+bi/nostar | 0.939 [0.928, 0.950] | +0.006 [+0.002, +0.010] * | 0.928 [0.915, 0.941] | 0.981 [0.973, 0.988] | 0.998 [0.995, 1.000] | +0.000 [+0.000, +0.000] | 34992 |
| jieba-search/nostar | 0.925 [0.913, 0.937] | -0.008 [-0.015, -0.002] * | 0.913 [0.899, 0.927] | 0.974 [0.965, 0.982] | 0.997 [0.993, 1.000] | -0.001 [-0.003, +0.000] | 34967 |
| lindera-cc-cedict | 0.903 [0.889, 0.917] | -0.030 [-0.039, -0.021] * | 0.887 [0.870, 0.903] | 0.965 [0.954, 0.975] | 0.995 [0.991, 0.999] | -0.002 [-0.005, +0.000] | 34975 |
| lindera-cc-cedict/nostar | 0.904 [0.890, 0.917] | -0.029 [-0.038, -0.020] * | 0.888 [0.871, 0.904] | 0.966 [0.956, 0.976] | 0.995 [0.991, 0.999] | -0.002 [-0.005, +0.000] | 34975 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 1000) | 5-10 chars (n = 0) | >10 chars (n = 0) |
|---|---|---|---|
| S2ship | 0.933 | (n < 20) | (n < 20) |
| charabia | 0.894, Δ -0.039 [-0.049, -0.030] * | (n < 20) | (n < 20) |
| disp-kana-text(lindera-ipadic|jieba-search) | 0.922, Δ -0.012 [-0.018, -0.005] * | (n < 20) | (n < 20) |
| icu-auto | 0.901, Δ -0.032 [-0.041, -0.023] * | (n < 20) | (n < 20) |
| icu-auto+bi | 0.937, Δ +0.004 [+0.000, +0.007] * | (n < 20) | (n < 20) |
| icu-dict | 0.901, Δ -0.032 [-0.041, -0.023] * | (n < 20) | (n < 20) |
| jieba-cut | 0.924, Δ -0.009 [-0.016, -0.003] * | (n < 20) | (n < 20) |
| jieba-search | 0.921, Δ -0.012 [-0.019, -0.006] * | (n < 20) | (n < 20) |
| jieba-search+bi | 0.938, Δ +0.005 [+0.001, +0.008] * | (n < 20) | (n < 20) |
| lindera-cc-cedict | 0.903, Δ -0.030 [-0.039, -0.021] * | (n < 20) | (n < 20) |


nDCG@10 of every arm minus `icu-auto+bi` (paired bootstrap; `*` = interval excludes zero):

| arm | Δ nDCG@10 vs icu-auto+bi |
|---|---|
| S2ship | -0.004 [-0.007, -0.000] * |
| charabia | -0.043 [-0.053, -0.033] * |
| disp-kana-text(lindera-ipadic|jieba-search) | -0.015 [-0.022, -0.009] * |
| icu-auto | -0.035 [-0.045, -0.026] * |
| icu-dict | -0.035 [-0.045, -0.026] * |
| jieba-cut | -0.013 [-0.020, -0.006] * |
| jieba-search | -0.015 [-0.023, -0.009] * |
| jieba-search+bi | +0.001 [-0.002, +0.004] |
| lindera-cc-cedict | -0.033 [-0.043, -0.025] * |


#### Cost per arm (thread CPU time; wall time on a loaded shared host)

| lang | arm | passage prep CPU s | index build CPU s | index build wall s | FTS MB | DB MB | p50 ms | p95 ms |
|---|---|---|---|---|---|---|---|---|
| ja-title | S2ship | 1.8 | 5.2 | 49.3 | 63.2 | 63.2 | 0.4 | 1.3 |
| ja-title | charabia | 12.2 | 14.2 | 18.8 | 33.9 | 34.9 | 0.9 | 4.4 |
| ja-title | disp-kana-text(lindera-ipadic|jieba-search) | 8.5 | 10.3 | 10.8 | 34.1 | 34.7 | 0.4 | 2.8 |
| ja-title | icu-auto | 4.7 | 6.4 | 15.9 | 34.1 | 34.7 | 0.4 | 2.3 |
| ja-title | icu-dict | 3.9 | 5.5 | 15.5 | 34.1 | 34.7 | 0.4 | 2.3 |
| ja-title | icu-dict+bi | 7.5 | 13.2 | 23.2 | 94.4 | 95.2 | 0.9 | 3.8 |
| ja-title | lindera-ipadic | 9.5 | 11.6 | 42.8 | 34.1 | 34.4 | 0.4 | 2.6 |
| ja-title | lindera-ipadic+bi | 11.1 | 16.2 | 26.0 | 94.3 | 95.4 | 0.8 | 3.4 |
| ja-title | lindera-unidic | 12.7 | 14.7 | 20.7 | 34.3 | 34.8 | 0.4 | 2.7 |
| ko-title | S2ship | 2.0 | 4.4 | 9.1 | 41.5 | 41.8 | 0.4 | 1.7 |
| ko-title | charabia | 11.1 | 13.1 | 31.0 | 57.4 | 57.5 | 0.3 | 21.7 |
| ko-title | lindera-ko-dic | 11.9 | 13.6 | 15.7 | 31.2 | 32.0 | 0.3 | 3.1 |
| ko-title | lindera-ko-nori | 15.8 | 17.0 | 37.5 | 22.3 | 22.3 | 0.3 | 3.4 |
| ko-title | lindera-ko-nori+bi | 18.8 | 21.9 | 25.1 | 61.0 | 62.0 | 0.7 | 3.5 |
| th-title | S2ship | 9.3 | 14.4 | 32.8 | 131.4 | 132.9 | 15.3 | 33.2 |
| th-title | charabia | 8.2 | 10.8 | 40.7 | 47.4 | 47.5 | 2.1 | 22.4 |
| th-title | icu-auto | 153.9 | 156.0 | 164.3 | 60.2 | 61.1 | 0.3 | 7.3 |
| th-title | icu-auto+bi | 173.6 | 181.7 | 348.2 | 183.6 | 185.7 | 21.7 | 51.7 |
| th-title | icu-dict | 11.7 | 14.2 | 17.9 | 59.8 | 59.8 | 0.7 | 13.0 |
| zh-title | S2ship | 1.2 | 4.0 | 34.8 | 45.8 | 45.8 | 0.4 | 1.2 |
| zh-title | charabia | 5.5 | 6.9 | 7.7 | 24.4 | 24.9 | 1.5 | 6.7 |
| zh-title | disp-kana-text(lindera-ipadic|jieba-search) | 3.2 | 5.0 | 12.7 | 29.4 | 30.1 | 0.4 | 1.7 |
| zh-title | icu-auto | 3.3 | 4.7 | 10.9 | 25.8 | 26.7 | 0.6 | 2.7 |
| zh-title | icu-auto+bi | 6.2 | 10.6 | 15.8 | 68.4 | 69.0 | 1.4 | 5.0 |
| zh-title | icu-dict | 2.9 | 4.2 | 13.4 | 25.8 | 26.7 | 0.9 | 3.9 |
| zh-title | jieba-cut | 3.0 | 4.6 | 5.2 | 26.1 | 26.1 | 0.3 | 1.9 |
| zh-title | jieba-search | 3.4 | 5.7 | 42.5 | 29.4 | 30.1 | 0.4 | 1.8 |
| zh-title | jieba-search+bi | 4.7 | 9.3 | 10.8 | 70.8 | 71.8 | 0.6 | 2.1 |
| zh-title | lindera-cc-cedict | 5.6 | 7.4 | 13.8 | 25.7 | 26.6 | 0.9 | 4.6 |

S2 nDCG@10 per language file above: []

### Tables: control languages (en, ru, de, es, fr, ar, hi)

#### ar (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.625 [0.603, 0.646] | — | 0.613 [0.589, 0.640] | 0.788 [0.766, 0.811] | 0.919 [0.904, 0.934] | — | 0 |
| S2 | 0.625 [0.603, 0.646] | +0.000 [+0.000, +0.000] | 0.613 [0.589, 0.640] | 0.788 [0.766, 0.811] | 0.919 [0.904, 0.934] | +0.000 [+0.000, +0.000] | 0 |
| S2/nostar | 0.624 [0.602, 0.646] | -0.001 [-0.008, +0.007] | 0.617 [0.593, 0.642] | 0.780 [0.757, 0.802] | 0.914 [0.898, 0.929] | -0.005 [-0.012, +0.002] | 0 |
| S2ship/nostar | 0.624 [0.602, 0.646] | -0.001 [-0.008, +0.007] | 0.617 [0.593, 0.642] | 0.780 [0.757, 0.802] | 0.914 [0.898, 0.929] | -0.005 [-0.012, +0.002] | 0 |
| charabia | 0.663 [0.643, 0.683] | +0.038 [+0.023, +0.053] * | 0.638 [0.616, 0.662] | 0.845 [0.825, 0.863] | 0.950 [0.937, 0.962] | +0.031 [+0.017, +0.045] * | 35000 |
| charabia-exp | 0.662 [0.642, 0.683] | +0.037 [+0.022, +0.053] * | 0.638 [0.615, 0.662] | 0.845 [0.825, 0.864] | 0.948 [0.935, 0.960] | +0.029 [+0.015, +0.043] * | 35000 |
| charabia-exp/nostar | 0.668 [0.647, 0.688] | +0.043 [+0.027, +0.058] * | 0.649 [0.625, 0.671] | 0.839 [0.819, 0.859] | 0.945 [0.932, 0.958] | +0.027 [+0.012, +0.040] * | 35000 |
| charabia/nostar | 0.667 [0.645, 0.687] | +0.042 [+0.026, +0.057] * | 0.647 [0.623, 0.669] | 0.837 [0.817, 0.857] | 0.945 [0.932, 0.958] | +0.026 [+0.011, +0.040] * | 35000 |
| icu-auto | 0.625 [0.603, 0.646] | +0.000 [+0.000, +0.000] | 0.613 [0.589, 0.640] | 0.788 [0.766, 0.811] | 0.919 [0.904, 0.934] | +0.000 [+0.000, +0.000] | 75 |
| icu-auto/nostar | 0.624 [0.602, 0.646] | -0.001 [-0.008, +0.007] | 0.617 [0.593, 0.642] | 0.780 [0.757, 0.802] | 0.914 [0.898, 0.929] | -0.005 [-0.012, +0.002] | 75 |
| jieba-cut | 0.625 [0.603, 0.646] | +0.000 [+0.000, +0.000] | 0.613 [0.589, 0.640] | 0.788 [0.766, 0.811] | 0.919 [0.904, 0.934] | +0.000 [+0.000, +0.000] | 71 |
| jieba-cut/nostar | 0.624 [0.602, 0.646] | -0.001 [-0.008, +0.007] | 0.617 [0.593, 0.642] | 0.780 [0.757, 0.802] | 0.914 [0.898, 0.929] | -0.005 [-0.012, +0.002] | 71 |
| lindera-ipadic | 0.625 [0.603, 0.646] | +0.000 [+0.000, +0.000] | 0.613 [0.589, 0.640] | 0.788 [0.766, 0.811] | 0.919 [0.904, 0.934] | +0.000 [+0.000, +0.000] | 80 |
| lindera-ipadic/nostar | 0.624 [0.602, 0.646] | -0.001 [-0.008, +0.007] | 0.617 [0.593, 0.642] | 0.780 [0.757, 0.802] | 0.914 [0.898, 0.929] | -0.005 [-0.012, +0.002] | 80 |
| lindera-ko-dic | 0.625 [0.603, 0.646] | +0.000 [+0.000, +0.000] | 0.613 [0.589, 0.640] | 0.788 [0.766, 0.811] | 0.919 [0.904, 0.934] | +0.000 [+0.000, +0.000] | 15 |
| lindera-ko-dic/nostar | 0.624 [0.602, 0.646] | -0.001 [-0.008, +0.007] | 0.617 [0.593, 0.642] | 0.780 [0.757, 0.802] | 0.914 [0.898, 0.929] | -0.005 [-0.012, +0.002] | 15 |

#### de (n = 305 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.474 [0.441, 0.507] | — | 0.456 [0.414, 0.500] | 0.701 [0.658, 0.741] | 0.892 [0.862, 0.919] | — | 0 |
| S2 | 0.474 [0.441, 0.507] | +0.000 [+0.000, +0.000] | 0.456 [0.414, 0.500] | 0.701 [0.658, 0.741] | 0.892 [0.862, 0.919] | +0.000 [+0.000, +0.000] | 0 |
| S2/nostar | 0.434 [0.400, 0.467] | -0.040 [-0.061, -0.018] * | 0.434 [0.393, 0.477] | 0.639 [0.594, 0.681] | 0.842 [0.805, 0.877] | -0.050 [-0.077, -0.025] * | 0 |
| S2ship/nostar | 0.434 [0.400, 0.467] | -0.040 [-0.061, -0.018] * | 0.434 [0.393, 0.477] | 0.639 [0.594, 0.681] | 0.842 [0.805, 0.877] | -0.050 [-0.077, -0.025] * | 0 |
| charabia | 0.477 [0.444, 0.509] | +0.003 [-0.003, +0.008] | 0.459 [0.419, 0.502] | 0.702 [0.659, 0.743] | 0.892 [0.862, 0.919] | -0.000 [-0.009, +0.007] | 35000 |
| charabia-exp | 0.474 [0.441, 0.507] | +0.000 [+0.000, +0.000] | 0.456 [0.414, 0.500] | 0.701 [0.658, 0.741] | 0.892 [0.862, 0.919] | +0.000 [+0.000, +0.000] | 35000 |
| charabia-exp/nostar | 0.434 [0.400, 0.467] | -0.040 [-0.061, -0.018] * | 0.434 [0.393, 0.477] | 0.639 [0.594, 0.681] | 0.842 [0.805, 0.877] | -0.050 [-0.077, -0.025] * | 35000 |
| charabia/nostar | 0.434 [0.399, 0.467] | -0.040 [-0.062, -0.018] * | 0.439 [0.397, 0.480] | 0.629 [0.585, 0.671] | 0.842 [0.806, 0.877] | -0.050 [-0.077, -0.025] * | 35000 |
| icu-auto | 0.474 [0.441, 0.507] | +0.000 [+0.000, +0.000] | 0.456 [0.414, 0.500] | 0.701 [0.658, 0.741] | 0.892 [0.862, 0.919] | +0.000 [+0.000, +0.000] | 35 |
| icu-auto/nostar | 0.434 [0.400, 0.467] | -0.040 [-0.061, -0.018] * | 0.434 [0.393, 0.477] | 0.639 [0.594, 0.681] | 0.842 [0.805, 0.877] | -0.050 [-0.077, -0.025] * | 35 |
| jieba-cut | 0.474 [0.441, 0.507] | +0.000 [+0.000, +0.000] | 0.456 [0.414, 0.500] | 0.701 [0.658, 0.741] | 0.892 [0.862, 0.919] | +0.000 [+0.000, +0.000] | 34 |
| jieba-cut/nostar | 0.434 [0.399, 0.466] | -0.040 [-0.061, -0.019] * | 0.434 [0.393, 0.477] | 0.639 [0.594, 0.681] | 0.842 [0.805, 0.877] | -0.050 [-0.077, -0.025] * | 34 |
| lindera-ipadic | 0.474 [0.441, 0.507] | +0.000 [+0.000, +0.000] | 0.456 [0.414, 0.500] | 0.701 [0.658, 0.741] | 0.892 [0.862, 0.919] | +0.000 [+0.000, +0.000] | 36 |
| lindera-ipadic/nostar | 0.434 [0.400, 0.467] | -0.040 [-0.061, -0.018] * | 0.434 [0.393, 0.477] | 0.639 [0.594, 0.681] | 0.842 [0.805, 0.877] | -0.050 [-0.077, -0.025] * | 36 |
| lindera-ko-dic | 0.474 [0.441, 0.507] | +0.000 [+0.000, +0.000] | 0.456 [0.414, 0.500] | 0.701 [0.658, 0.741] | 0.892 [0.862, 0.919] | +0.000 [+0.000, +0.000] | 0 |
| lindera-ko-dic/nostar | 0.434 [0.400, 0.467] | -0.040 [-0.061, -0.018] * | 0.434 [0.393, 0.477] | 0.639 [0.594, 0.681] | 0.842 [0.805, 0.877] | -0.050 [-0.077, -0.025] * | 0 |

#### en (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.579 [0.561, 0.598] | — | 0.547 [0.525, 0.571] | 0.824 [0.804, 0.842] | 0.966 [0.956, 0.975] | — | 2 |
| S2 | 0.579 [0.561, 0.598] | +0.000 [+0.000, +0.000] | 0.547 [0.525, 0.571] | 0.824 [0.804, 0.842] | 0.966 [0.956, 0.975] | +0.000 [+0.000, +0.000] | 0 |
| S2/nostar | 0.569 [0.551, 0.587] | -0.010 [-0.019, -0.001] * | 0.537 [0.515, 0.561] | 0.808 [0.787, 0.827] | 0.962 [0.952, 0.972] | -0.004 [-0.011, +0.003] | 0 |
| S2ship/nostar | 0.569 [0.551, 0.587] | -0.010 [-0.019, -0.001] * | 0.537 [0.515, 0.561] | 0.808 [0.787, 0.827] | 0.962 [0.952, 0.972] | -0.004 [-0.011, +0.003] | 2 |
| charabia | 0.581 [0.563, 0.599] | +0.002 [-0.003, +0.006] | 0.549 [0.527, 0.573] | 0.826 [0.806, 0.844] | 0.965 [0.954, 0.975] | -0.001 [-0.006, +0.002] | 35000 |
| charabia-exp | 0.579 [0.562, 0.598] | +0.000 [+0.000, +0.000] | 0.547 [0.525, 0.571] | 0.824 [0.804, 0.842] | 0.966 [0.956, 0.975] | +0.000 [+0.000, +0.000] | 35000 |
| charabia-exp/nostar | 0.569 [0.551, 0.587] | -0.010 [-0.019, -0.001] * | 0.537 [0.514, 0.561] | 0.808 [0.787, 0.827] | 0.962 [0.952, 0.972] | -0.004 [-0.011, +0.003] | 35000 |
| charabia/nostar | 0.573 [0.555, 0.592] | -0.006 [-0.015, +0.004] | 0.542 [0.519, 0.566] | 0.813 [0.793, 0.833] | 0.963 [0.952, 0.973] | -0.003 [-0.010, +0.004] | 35000 |
| icu-auto | 0.579 [0.561, 0.598] | +0.000 [+0.000, +0.000] | 0.547 [0.525, 0.571] | 0.824 [0.804, 0.842] | 0.966 [0.956, 0.975] | +0.000 [+0.000, +0.000] | 121 |
| icu-auto/nostar | 0.569 [0.551, 0.587] | -0.010 [-0.019, -0.001] * | 0.537 [0.514, 0.561] | 0.808 [0.787, 0.827] | 0.962 [0.952, 0.972] | -0.004 [-0.011, +0.003] | 121 |
| jieba-cut | 0.579 [0.561, 0.598] | +0.000 [+0.000, +0.000] | 0.547 [0.525, 0.571] | 0.824 [0.804, 0.842] | 0.966 [0.956, 0.975] | +0.000 [+0.000, +0.000] | 91 |
| jieba-cut/nostar | 0.569 [0.551, 0.587] | -0.010 [-0.019, -0.001] * | 0.537 [0.515, 0.561] | 0.808 [0.787, 0.827] | 0.962 [0.952, 0.972] | -0.004 [-0.011, +0.003] | 91 |
| lindera-ipadic | 0.579 [0.561, 0.598] | +0.000 [+0.000, +0.000] | 0.547 [0.525, 0.571] | 0.824 [0.804, 0.842] | 0.966 [0.956, 0.975] | +0.000 [+0.000, +0.000] | 110 |
| lindera-ipadic/nostar | 0.569 [0.551, 0.587] | -0.010 [-0.019, -0.001] * | 0.537 [0.515, 0.561] | 0.808 [0.787, 0.827] | 0.962 [0.952, 0.972] | -0.004 [-0.011, +0.003] | 110 |
| lindera-ko-dic | 0.579 [0.561, 0.598] | +0.000 [+0.000, +0.000] | 0.547 [0.525, 0.571] | 0.824 [0.804, 0.842] | 0.966 [0.956, 0.975] | +0.000 [+0.000, +0.000] | 12 |
| lindera-ko-dic/nostar | 0.569 [0.551, 0.587] | -0.010 [-0.019, -0.001] * | 0.537 [0.515, 0.561] | 0.808 [0.787, 0.827] | 0.962 [0.952, 0.972] | -0.004 [-0.011, +0.003] | 12 |

#### es (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.617 [0.599, 0.636] | — | 0.649 [0.625, 0.673] | 0.760 [0.740, 0.778] | 0.931 [0.919, 0.943] | — | 3 |
| S2 | 0.617 [0.599, 0.636] | +0.000 [+0.000, +0.000] | 0.649 [0.625, 0.673] | 0.760 [0.740, 0.778] | 0.931 [0.919, 0.943] | +0.000 [+0.000, +0.000] | 0 |
| S2/nostar | 0.599 [0.580, 0.617] | -0.018 [-0.027, -0.010] * | 0.645 [0.621, 0.668] | 0.727 [0.707, 0.746] | 0.912 [0.898, 0.925] | -0.020 [-0.028, -0.011] * | 0 |
| S2ship/nostar | 0.599 [0.580, 0.617] | -0.018 [-0.027, -0.010] * | 0.645 [0.621, 0.668] | 0.727 [0.707, 0.746] | 0.912 [0.898, 0.925] | -0.020 [-0.028, -0.011] * | 3 |
| charabia | 0.618 [0.600, 0.637] | +0.001 [-0.001, +0.003] | 0.650 [0.627, 0.674] | 0.761 [0.742, 0.780] | 0.931 [0.919, 0.943] | -0.000 [-0.002, +0.001] | 35000 |
| charabia-exp | 0.617 [0.599, 0.636] | +0.000 [+0.000, +0.000] | 0.649 [0.625, 0.673] | 0.760 [0.740, 0.778] | 0.931 [0.919, 0.943] | +0.000 [+0.000, +0.000] | 35000 |
| charabia-exp/nostar | 0.599 [0.580, 0.617] | -0.018 [-0.027, -0.010] * | 0.644 [0.620, 0.668] | 0.727 [0.707, 0.746] | 0.912 [0.898, 0.925] | -0.020 [-0.028, -0.011] * | 35000 |
| charabia/nostar | 0.600 [0.581, 0.618] | -0.017 [-0.026, -0.009] * | 0.645 [0.622, 0.669] | 0.728 [0.708, 0.748] | 0.912 [0.899, 0.925] | -0.019 [-0.028, -0.011] * | 35000 |
| icu-auto | 0.617 [0.599, 0.636] | +0.000 [+0.000, +0.000] | 0.649 [0.625, 0.673] | 0.760 [0.740, 0.778] | 0.931 [0.919, 0.943] | +0.000 [+0.000, +0.000] | 106 |
| icu-auto/nostar | 0.599 [0.580, 0.617] | -0.018 [-0.027, -0.010] * | 0.644 [0.620, 0.668] | 0.727 [0.707, 0.746] | 0.912 [0.898, 0.925] | -0.020 [-0.028, -0.011] * | 106 |
| jieba-cut | 0.617 [0.599, 0.636] | -0.000 [-0.000, +0.000] | 0.649 [0.625, 0.673] | 0.760 [0.740, 0.778] | 0.931 [0.919, 0.943] | +0.000 [+0.000, +0.000] | 88 |
| jieba-cut/nostar | 0.599 [0.580, 0.617] | -0.018 [-0.027, -0.010] * | 0.645 [0.621, 0.668] | 0.727 [0.707, 0.746] | 0.912 [0.898, 0.925] | -0.020 [-0.028, -0.011] * | 88 |
| lindera-ipadic | 0.617 [0.599, 0.636] | +0.000 [+0.000, +0.000] | 0.649 [0.625, 0.673] | 0.760 [0.740, 0.778] | 0.931 [0.919, 0.943] | +0.000 [+0.000, +0.000] | 97 |
| lindera-ipadic/nostar | 0.599 [0.580, 0.617] | -0.018 [-0.027, -0.010] * | 0.644 [0.620, 0.668] | 0.727 [0.707, 0.746] | 0.912 [0.898, 0.925] | -0.020 [-0.028, -0.011] * | 97 |
| lindera-ko-dic | 0.617 [0.599, 0.636] | +0.000 [+0.000, +0.000] | 0.649 [0.625, 0.673] | 0.760 [0.740, 0.778] | 0.931 [0.919, 0.943] | +0.000 [+0.000, +0.000] | 21 |
| lindera-ko-dic/nostar | 0.599 [0.580, 0.617] | -0.018 [-0.027, -0.010] * | 0.645 [0.621, 0.668] | 0.727 [0.707, 0.746] | 0.912 [0.898, 0.925] | -0.020 [-0.028, -0.011] * | 21 |

nDCG@10 by query length (number of Han/Kana/Hangul/Thai characters in the query):

| arm | 1-4 chars (n = 1) | 5-10 chars (n = 0) | >10 chars (n = 0) |
|---|---|---|---|
| S2ship | (n < 20) | (n < 20) | (n < 20) |
| S2 | (n < 20) | (n < 20) | (n < 20) |
| charabia | (n < 20) | (n < 20) | (n < 20) |
| charabia-exp | (n < 20) | (n < 20) | (n < 20) |
| icu-auto | (n < 20) | (n < 20) | (n < 20) |
| jieba-cut | (n < 20) | (n < 20) | (n < 20) |
| lindera-ipadic | (n < 20) | (n < 20) | (n < 20) |
| lindera-ko-dic | (n < 20) | (n < 20) | (n < 20) |


#### fr (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.443 [0.425, 0.461] | — | 0.388 [0.366, 0.411] | 0.727 [0.702, 0.750] | 0.938 [0.924, 0.950] | — | 1 |
| S2 | 0.443 [0.425, 0.461] | +0.000 [+0.000, +0.000] | 0.388 [0.366, 0.411] | 0.727 [0.702, 0.750] | 0.938 [0.924, 0.950] | +0.000 [+0.000, +0.000] | 0 |
| S2/nostar | 0.432 [0.414, 0.450] | -0.011 [-0.021, -0.001] * | 0.389 [0.368, 0.412] | 0.698 [0.673, 0.721] | 0.916 [0.900, 0.930] | -0.022 [-0.033, -0.012] * | 0 |
| S2ship/nostar | 0.432 [0.414, 0.450] | -0.011 [-0.021, -0.001] * | 0.389 [0.368, 0.412] | 0.698 [0.673, 0.721] | 0.916 [0.900, 0.930] | -0.022 [-0.033, -0.012] * | 1 |
| charabia | 0.445 [0.426, 0.463] | +0.001 [-0.002, +0.005] | 0.390 [0.368, 0.412] | 0.727 [0.702, 0.750] | 0.938 [0.925, 0.950] | +0.000 [-0.003, +0.004] | 35000 |
| charabia-exp | 0.443 [0.425, 0.461] | -0.000 [-0.001, +0.001] | 0.389 [0.367, 0.412] | 0.726 [0.701, 0.749] | 0.938 [0.924, 0.950] | +0.000 [+0.000, +0.000] | 35000 |
| charabia-exp/nostar | 0.432 [0.414, 0.450] | -0.011 [-0.021, -0.002] * | 0.390 [0.369, 0.412] | 0.697 [0.672, 0.720] | 0.916 [0.900, 0.930] | -0.022 [-0.033, -0.012] * | 35000 |
| charabia/nostar | 0.433 [0.415, 0.451] | -0.010 [-0.019, +0.000] | 0.390 [0.369, 0.413] | 0.700 [0.676, 0.723] | 0.918 [0.902, 0.931] | -0.020 [-0.030, -0.010] * | 35000 |
| icu-auto | 0.443 [0.425, 0.461] | +0.000 [+0.000, +0.001] | 0.389 [0.367, 0.412] | 0.727 [0.702, 0.750] | 0.938 [0.924, 0.950] | +0.000 [+0.000, +0.000] | 76 |
| icu-auto/nostar | 0.432 [0.414, 0.451] | -0.011 [-0.020, -0.001] * | 0.390 [0.369, 0.412] | 0.698 [0.673, 0.721] | 0.916 [0.900, 0.930] | -0.022 [-0.033, -0.012] * | 76 |
| jieba-cut | 0.443 [0.425, 0.461] | +0.000 [+0.000, +0.000] | 0.389 [0.367, 0.411] | 0.727 [0.702, 0.750] | 0.938 [0.924, 0.950] | +0.000 [+0.000, +0.000] | 61 |
| jieba-cut/nostar | 0.432 [0.414, 0.450] | -0.011 [-0.021, -0.001] * | 0.389 [0.368, 0.412] | 0.698 [0.673, 0.721] | 0.916 [0.900, 0.930] | -0.022 [-0.033, -0.012] * | 61 |
| lindera-ipadic | 0.443 [0.425, 0.461] | +0.000 [+0.000, +0.000] | 0.388 [0.366, 0.411] | 0.727 [0.702, 0.750] | 0.938 [0.924, 0.950] | +0.000 [+0.000, +0.000] | 63 |
| lindera-ipadic/nostar | 0.432 [0.414, 0.450] | -0.011 [-0.021, -0.001] * | 0.389 [0.368, 0.412] | 0.698 [0.673, 0.721] | 0.916 [0.900, 0.930] | -0.022 [-0.033, -0.012] * | 63 |
| lindera-ko-dic | 0.443 [0.425, 0.461] | +0.000 [+0.000, +0.000] | 0.388 [0.366, 0.411] | 0.727 [0.702, 0.750] | 0.938 [0.924, 0.950] | +0.000 [+0.000, +0.000] | 8 |
| lindera-ko-dic/nostar | 0.432 [0.414, 0.450] | -0.011 [-0.021, -0.001] * | 0.389 [0.368, 0.412] | 0.698 [0.673, 0.721] | 0.916 [0.900, 0.930] | -0.022 [-0.033, -0.012] * | 8 |

#### hi (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.535 [0.514, 0.557] | — | 0.529 [0.503, 0.554] | 0.722 [0.698, 0.746] | 0.928 [0.913, 0.942] | — | 0 |
| S2 | 0.535 [0.514, 0.557] | +0.000 [+0.000, +0.000] | 0.529 [0.503, 0.554] | 0.722 [0.698, 0.746] | 0.928 [0.913, 0.942] | +0.000 [+0.000, +0.000] | 0 |
| S2/nostar | 0.524 [0.502, 0.546] | -0.011 [-0.021, -0.001] * | 0.517 [0.492, 0.544] | 0.712 [0.687, 0.737] | 0.909 [0.892, 0.924] | -0.019 [-0.029, -0.010] * | 0 |
| S2ship/nostar | 0.524 [0.502, 0.546] | -0.011 [-0.021, -0.001] * | 0.517 [0.492, 0.544] | 0.712 [0.687, 0.737] | 0.909 [0.892, 0.924] | -0.019 [-0.029, -0.010] * | 0 |
| charabia | 0.539 [0.518, 0.561] | +0.004 [+0.001, +0.008] * | 0.533 [0.507, 0.558] | 0.728 [0.705, 0.752] | 0.931 [0.916, 0.944] | +0.003 [+0.000, +0.007] * | 35000 |
| charabia-exp | 0.538 [0.517, 0.559] | +0.003 [-0.000, +0.006] | 0.531 [0.506, 0.557] | 0.726 [0.702, 0.749] | 0.931 [0.916, 0.944] | +0.003 [+0.001, +0.006] * | 35000 |
| charabia-exp/nostar | 0.529 [0.507, 0.550] | -0.006 [-0.016, +0.004] | 0.523 [0.497, 0.549] | 0.717 [0.692, 0.741] | 0.911 [0.894, 0.926] | -0.017 [-0.027, -0.007] * | 35000 |
| charabia/nostar | 0.529 [0.508, 0.551] | -0.006 [-0.016, +0.004] | 0.523 [0.497, 0.550] | 0.716 [0.692, 0.741] | 0.911 [0.894, 0.926] | -0.017 [-0.027, -0.007] * | 35000 |
| icu-auto | 0.535 [0.514, 0.557] | +0.000 [+0.000, +0.000] | 0.529 [0.503, 0.554] | 0.722 [0.698, 0.746] | 0.928 [0.913, 0.942] | +0.000 [+0.000, +0.000] | 44 |
| icu-auto/nostar | 0.524 [0.502, 0.546] | -0.011 [-0.021, -0.001] * | 0.517 [0.492, 0.544] | 0.712 [0.687, 0.737] | 0.909 [0.892, 0.924] | -0.019 [-0.029, -0.010] * | 44 |
| jieba-cut | 0.535 [0.514, 0.557] | +0.000 [+0.000, +0.000] | 0.529 [0.503, 0.554] | 0.722 [0.698, 0.746] | 0.928 [0.913, 0.942] | +0.000 [+0.000, +0.000] | 44 |
| jieba-cut/nostar | 0.524 [0.502, 0.546] | -0.011 [-0.021, -0.001] * | 0.517 [0.492, 0.544] | 0.712 [0.687, 0.737] | 0.909 [0.892, 0.924] | -0.019 [-0.029, -0.010] * | 44 |
| lindera-ipadic | 0.535 [0.514, 0.557] | +0.000 [+0.000, +0.000] | 0.529 [0.503, 0.554] | 0.722 [0.698, 0.746] | 0.928 [0.913, 0.942] | +0.000 [+0.000, +0.000] | 43 |
| lindera-ipadic/nostar | 0.524 [0.502, 0.546] | -0.011 [-0.021, -0.001] * | 0.517 [0.492, 0.544] | 0.712 [0.687, 0.737] | 0.909 [0.892, 0.924] | -0.019 [-0.029, -0.010] * | 43 |
| lindera-ko-dic | 0.535 [0.514, 0.557] | +0.000 [+0.000, +0.000] | 0.529 [0.503, 0.554] | 0.722 [0.698, 0.746] | 0.928 [0.913, 0.942] | +0.000 [+0.000, +0.000] | 4 |
| lindera-ko-dic/nostar | 0.524 [0.502, 0.546] | -0.011 [-0.021, -0.001] * | 0.517 [0.492, 0.544] | 0.712 [0.687, 0.737] | 0.909 [0.892, 0.924] | -0.019 [-0.029, -0.010] * | 4 |

#### ru (n = 1000 queries, 35000 passages)

| arm | nDCG@10 | Δ nDCG@10 vs S2ship | MRR@10 | Recall@10 | Recall@100 | Δ Recall@100 vs S2ship | passages whose index text differs from S2 |
|---|---|---|---|---|---|---|---|
| S2ship | 0.573 [0.551, 0.596] | — | 0.585 [0.558, 0.610] | 0.713 [0.688, 0.737] | 0.891 [0.874, 0.909] | — | 0 |
| S2 | 0.573 [0.551, 0.596] | +0.000 [+0.000, +0.000] | 0.585 [0.558, 0.610] | 0.713 [0.688, 0.737] | 0.891 [0.874, 0.909] | +0.000 [+0.000, +0.000] | 0 |
| S2/nostar | 0.564 [0.541, 0.587] | -0.009 [-0.020, +0.001] | 0.581 [0.556, 0.607] | 0.689 [0.663, 0.714] | 0.881 [0.863, 0.898] | -0.010 [-0.021, +0.000] | 0 |
| S2ship/nostar | 0.564 [0.541, 0.587] | -0.009 [-0.020, +0.001] | 0.581 [0.556, 0.607] | 0.689 [0.663, 0.714] | 0.881 [0.863, 0.898] | -0.010 [-0.021, +0.000] | 0 |
| charabia | 0.579 [0.556, 0.601] | +0.005 [+0.001, +0.011] * | 0.590 [0.564, 0.615] | 0.719 [0.694, 0.744] | 0.892 [0.875, 0.909] | +0.001 [-0.003, +0.005] | 35000 |
| charabia-exp | 0.579 [0.557, 0.601] | +0.006 [+0.002, +0.011] * | 0.590 [0.563, 0.615] | 0.720 [0.696, 0.744] | 0.893 [0.875, 0.910] | +0.002 [-0.002, +0.006] | 35000 |
| charabia-exp/nostar | 0.568 [0.546, 0.591] | -0.005 [-0.016, +0.006] | 0.587 [0.561, 0.612] | 0.692 [0.667, 0.717] | 0.883 [0.865, 0.899] | -0.008 [-0.019, +0.002] | 35000 |
| charabia/nostar | 0.568 [0.546, 0.590] | -0.005 [-0.016, +0.006] | 0.587 [0.562, 0.613] | 0.692 [0.667, 0.717] | 0.884 [0.866, 0.900] | -0.007 [-0.018, +0.003] | 35000 |
| icu-auto | 0.573 [0.551, 0.596] | +0.000 [+0.000, +0.000] | 0.585 [0.558, 0.610] | 0.713 [0.688, 0.737] | 0.891 [0.874, 0.909] | +0.000 [+0.000, +0.000] | 43 |
| icu-auto/nostar | 0.564 [0.541, 0.587] | -0.009 [-0.020, +0.001] | 0.581 [0.556, 0.607] | 0.689 [0.663, 0.713] | 0.881 [0.863, 0.898] | -0.010 [-0.021, +0.000] | 43 |
| jieba-cut | 0.573 [0.551, 0.596] | +0.000 [+0.000, +0.000] | 0.585 [0.558, 0.610] | 0.713 [0.688, 0.737] | 0.891 [0.874, 0.909] | +0.000 [+0.000, +0.000] | 35 |
| jieba-cut/nostar | 0.564 [0.541, 0.587] | -0.009 [-0.020, +0.001] | 0.581 [0.556, 0.607] | 0.689 [0.663, 0.713] | 0.881 [0.863, 0.898] | -0.010 [-0.021, +0.000] | 35 |
| lindera-ipadic | 0.573 [0.551, 0.596] | +0.000 [+0.000, +0.000] | 0.585 [0.558, 0.610] | 0.713 [0.688, 0.737] | 0.891 [0.874, 0.909] | +0.000 [+0.000, +0.000] | 39 |
| lindera-ipadic/nostar | 0.564 [0.541, 0.587] | -0.009 [-0.020, +0.001] | 0.581 [0.556, 0.607] | 0.689 [0.663, 0.714] | 0.881 [0.863, 0.898] | -0.010 [-0.021, +0.000] | 39 |
| lindera-ko-dic | 0.573 [0.551, 0.596] | +0.000 [+0.000, +0.000] | 0.585 [0.558, 0.610] | 0.713 [0.688, 0.737] | 0.891 [0.874, 0.909] | +0.000 [+0.000, +0.000] | 5 |
| lindera-ko-dic/nostar | 0.564 [0.541, 0.587] | -0.009 [-0.020, +0.001] | 0.581 [0.556, 0.607] | 0.689 [0.663, 0.714] | 0.881 [0.863, 0.898] | -0.010 [-0.021, +0.000] | 5 |

#### Cost per arm (thread CPU time; wall time on a loaded shared host)

| lang | arm | passage prep CPU s | index build CPU s | index build wall s | FTS MB | DB MB | p50 ms | p95 ms |
|---|---|---|---|---|---|---|---|---|
| ar | S2ship | 1.2 | 3.5 | 62.5 | 39.6 | 39.6 | 17.4 | 48.3 |
| ar | S2 | 0.9 | 3.1 | 42.5 | 39.6 | 39.6 | 14.0 | 45.6 |
| ar | charabia | 9.6 | 12.5 | 27.1 | 39.1 | 39.8 | 64.5 | 93.4 |
| ar | charabia-exp | 6.9 | 9.0 | 50.1 | 39.3 | 40.0 | 56.9 | 88.9 |
| ar | icu-auto | 0.7 | 2.9 | 64.6 | 39.5 | 39.5 | 13.2 | 32.9 |
| ar | jieba-cut | 0.7 | 3.2 | 17.7 | 39.5 | 39.5 | 18.5 | 50.5 |
| ar | lindera-ipadic | 0.9 | 3.5 | 8.4 | 39.5 | 39.5 | 21.3 | 52.6 |
| ar | lindera-ko-dic | 0.9 | 3.5 | 4.9 | 39.6 | 39.6 | 19.2 | 50.1 |
| de | S2ship | 0.9 | 2.0 | 13.3 | 26.6 | 26.6 | 28.8 | 46.5 |
| de | S2 | 1.0 | 2.0 | 24.7 | 26.6 | 26.6 | 25.2 | 41.7 |
| de | charabia | 2.9 | 3.7 | 9.8 | 25.1 | 25.1 | 27.4 | 47.2 |
| de | charabia-exp | 3.0 | 3.9 | 13.0 | 25.8 | 25.8 | 32.7 | 54.9 |
| de | icu-auto | 0.7 | 1.6 | 4.0 | 26.6 | 26.6 | 32.7 | 51.5 |
| de | jieba-cut | 0.5 | 1.4 | 5.5 | 26.6 | 26.6 | 30.3 | 50.0 |
| de | lindera-ipadic | 0.6 | 1.6 | 2.5 | 26.6 | 26.6 | 27.9 | 48.6 |
| de | lindera-ko-dic | 0.6 | 1.5 | 5.8 | 26.6 | 26.6 | 27.4 | 48.8 |
| en | S2ship | 1.4 | 2.5 | 20.1 | 29.3 | 30.1 | 40.5 | 77.9 |
| en | S2 | 1.4 | 2.7 | 49.3 | 29.3 | 30.1 | 48.9 | 87.2 |
| en | charabia | 3.7 | 4.6 | 28.5 | 27.7 | 28.6 | 49.5 | 89.4 |
| en | charabia-exp | 4.8 | 6.0 | 17.2 | 28.7 | 29.5 | 44.4 | 87.7 |
| en | icu-auto | 0.8 | 1.6 | 8.9 | 29.3 | 30.1 | 34.9 | 63.4 |
| en | jieba-cut | 0.6 | 1.6 | 24.3 | 29.3 | 30.1 | 31.9 | 53.8 |
| en | lindera-ipadic | 0.7 | 1.8 | 46.7 | 29.3 | 30.1 | 38.3 | 76.6 |
| en | lindera-ko-dic | 0.8 | 2.0 | 11.5 | 29.3 | 30.1 | 37.1 | 66.3 |
| es | S2ship | 1.3 | 2.4 | 2.7 | 27.1 | 27.5 | 64.6 | 123.5 |
| es | S2 | 1.4 | 2.5 | 3.2 | 27.1 | 27.5 | 81.6 | 147.2 |
| es | charabia | 4.0 | 5.0 | 6.2 | 25.9 | 26.5 | 80.3 | 144.9 |
| es | charabia-exp | 4.0 | 4.8 | 4.9 | 26.2 | 26.6 | 72.2 | 129.3 |
| es | icu-auto | 0.6 | 1.5 | 4.2 | 27.1 | 27.5 | 74.7 | 133.3 |
| es | jieba-cut | 0.8 | 1.9 | 3.2 | 27.1 | 27.5 | 72.9 | 139.7 |
| es | lindera-ipadic | 0.6 | 1.7 | 9.6 | 27.1 | 27.5 | 63.2 | 133.1 |
| es | lindera-ko-dic | 1.0 | 2.2 | 24.9 | 27.1 | 27.5 | 62.2 | 129.4 |
| fr | S2ship | 1.2 | 2.0 | 10.5 | 24.1 | 24.1 | 40.4 | 74.8 |
| fr | S2 | 0.6 | 1.6 | 26.3 | 24.1 | 24.1 | 52.2 | 108.6 |
| fr | charabia | 4.2 | 5.2 | 21.7 | 22.7 | 22.7 | 50.3 | 105.5 |
| fr | charabia-exp | 5.0 | 6.0 | 8.3 | 23.2 | 23.2 | 59.0 | 113.2 |
| fr | icu-auto | 0.5 | 1.3 | 3.8 | 24.1 | 24.1 | 46.5 | 86.3 |
| fr | jieba-cut | 0.6 | 1.6 | 4.2 | 24.1 | 24.2 | 67.6 | 122.2 |
| fr | lindera-ipadic | 0.7 | 1.6 | 1.6 | 24.1 | 24.2 | 63.3 | 117.7 |
| fr | lindera-ko-dic | 0.6 | 1.4 | 1.4 | 24.1 | 24.1 | 60.0 | 107.4 |
| hi | S2ship | 1.7 | 3.5 | 48.1 | 54.9 | 55.5 | 44.1 | 85.0 |
| hi | S2 | 1.1 | 4.0 | 30.0 | 54.9 | 55.5 | 70.1 | 111.9 |
| hi | charabia | 3.2 | 5.6 | 61.5 | 54.0 | 54.8 | 63.5 | 108.2 |
| hi | charabia-exp | 4.2 | 6.3 | 59.7 | 54.1 | 54.8 | 54.2 | 92.8 |
| hi | icu-auto | 1.5 | 4.0 | 4.3 | 54.9 | 55.5 | 63.6 | 104.7 |
| hi | jieba-cut | 1.3 | 3.7 | 5.1 | 54.9 | 55.5 | 58.4 | 95.8 |
| hi | lindera-ipadic | 1.2 | 3.4 | 3.9 | 54.9 | 55.5 | 52.6 | 90.9 |
| hi | lindera-ko-dic | 1.4 | 4.1 | 4.4 | 54.9 | 55.5 | 62.5 | 106.5 |
| ru | S2ship | 0.6 | 2.8 | 16.7 | 40.6 | 40.6 | 14.4 | 45.9 |
| ru | S2 | 0.7 | 2.7 | 5.5 | 40.6 | 40.6 | 14.7 | 45.2 |
| ru | charabia | 2.9 | 4.7 | 21.5 | 40.0 | 40.1 | 12.0 | 39.2 |
| ru | charabia-exp | 3.1 | 4.9 | 14.2 | 40.3 | 40.3 | 13.3 | 41.0 |
| ru | icu-auto | 0.7 | 2.8 | 9.7 | 40.6 | 40.6 | 13.6 | 42.3 |
| ru | jieba-cut | 0.6 | 2.6 | 5.4 | 40.6 | 40.6 | 14.0 | 42.3 |
| ru | lindera-ipadic | 0.6 | 2.6 | 41.1 | 40.6 | 40.6 | 12.2 | 38.9 |
| ru | lindera-ko-dic | 0.6 | 2.5 | 14.0 | 40.6 | 40.6 | 11.5 | 37.5 |

S2 nDCG@10 per language file above: [0.625, 0.474, 0.579, 0.617, 0.443, 0.535, 0.573]


### Cost table

Binary size: `segeval` built in the repository's release profile (`opt-level = "z"`, thin LTO, `strip = "symbols"`,
`panic = "abort"`) with ONLY the named cargo feature, against the same binary with no segmenter feature; measured
`stat -c %s` of `target/release/segeval` (`results/segment-eval/ladder.tsv`, `ladder_charabia.tsv`; n = 1 build each).
The first six `charabia*` rows of `ladder.tsv` are marked INVALID: the umbrella feature was named `charabia`, which
shadowed the dependency feature path `charabia/thai`, so every language got compiled in; the rows below were rebuilt
after renaming it `charabia-all`. Rows built before the last two small edits of the study binary (title queries,
checkpointing, about 10 KB of code) carry that much noise.

| cargo feature (segeval built with only this) | build | stripped release binary (bytes) | delta vs no segmenter (bytes) | delta (MiB) | build wall s (loaded host) |
|---|---|---|---|---|---|
| (none: baseline) | ok | 3182168 | - | - | 39 |
| icu | ok | 6621560 | +3439392 | +3.3 | 29 |
| jieba | ok | 6017752 | +2835584 | +2.7 | 32 |
| lindera-ipadic | ok | 51151128 | +47968960 | +45.7 | 106 |
| lindera-ko-dic | ok | 89224792 | +86042624 | +82.1 | 190 |
| lindera-cc-cedict | ok | 26790744 | +23608576 | +22.5 | 68 |
| lindera-unidic | ok | 202939224 | +199757056 | +190.5 | 55 |
| lindera-jumandic | ok | 134467160 | +131284992 | +125.2 | 78 |
| lindera-jieba | ok | 55051416 | +51869248 | +49.5 | 148 |
| charabia-th | INVALID(first-ladder charabia rows: feature-name collision enabled every charabia language; see ladder_charabia.tsv) | - | - | - | 100 |
| charabia-zh | INVALID(first-ladder charabia rows: feature-name collision enabled every charabia language; see ladder_charabia.tsv) | - | - | - | 10 |
| charabia-ja | INVALID(first-ladder charabia rows: feature-name collision enabled every charabia language; see ladder_charabia.tsv) | - | - | - | 0 |
| charabia-ko | INVALID(first-ladder charabia rows: feature-name collision enabled every charabia language; see ladder_charabia.tsv) | - | - | - | 1 |
| charabia-de | INVALID(first-ladder charabia rows: feature-name collision enabled every charabia language; see ladder_charabia.tsv) | - | - | - | 0 |
| charabia | INVALID(first-ladder charabia rows: feature-name collision enabled every charabia language; see ladder_charabia.tsv) | - | - | - | 0 |
| lindera-ipadic-neologd | ok | 740868632 | +737686464 | +703.5 | 180 |
| lindera-sudachidict | ok | 595991320 | +592809152 | +565.3 | 173 |
| lindera-unidic-cwj | OOM-KILLED(10.5GB peak at rustc) | - | - | - | 1320 |
| lindera-unidic-csj | NOT-ATTEMPTED(same 1.3GB size as cwj) | - | - | - | 0 |
| charabia-th | ok | 4664472 | +1482304 | +1.4 | 84 |
| charabia-zh | ok | 6902808 | +3720640 | +3.5 | 54 |
| charabia-ja | ok | 203292184 | +200110016 | +190.8 | 29 |
| charabia-ko | ok | 89477880 | +86295712 | +82.3 | 84 |
| charabia-de | ok | 4811096 | +1628928 | +1.6 | 19 |
| charabia-all | ok | 293077720 | +289895552 | +276.5 | 32 |

Dictionary sizes on disk (lindera build output, `du -sb`): ipadic 47.5 MB, ko-dic 85.6 MB, cc-cedict 23.2 MB, unidic
199 MB, jumandic 131 MB, lindera-jieba 51.4 MB, ipadic-neologd 737 MB, sudachidict 592 MB, unidic-cwj 1,305 MB,
unidic-csj 1,327 MB. A zstd -19 tar of the directory: ko-dic 15.7 MB, ipadic 8.5 MB, cc-cedict 5.0 MB. ICU data
inside the crate: dictionary 5.25 MB, LSTM 0.88 MB (`icu_segmenter_data-2.4.0/data/segmenter_dictionary_auto_v2.rs.data`,
`segmenter_lstm_auto_v1.rs.data`); jieba `dict.txt` 5.07 MB; charabia Thai FST 0.89 MB, German FST 0.14 MB.
Embedding `unidic-cwj` (1.3 GB dictionary) did not build on this host: the kernel OOM killer stopped rustc at a 10.5 GB
cgroup peak; `unidic-csj` has the same size and was not attempted. Both were still evaluated by loading the built
dictionary from disk (`lindera-fs`), where they match plain unidic (+0.031 vs +0.029) at 6.5 times the disk size.

Index build, latency and database size per arm (35,000 passages; CPU = thread CPU seconds; latency = thread CPU
milliseconds per query including query segmentation; the host load average was 50 to 130, so wall time is not a cost):

| lang | arm | passage prep CPU s | index build CPU s | FTS MB | p50 ms | p95 ms |
|---|---|---|---|---|---|---|
| zh | S2ship | 1.4 | 3.9 | 45.8 | 3.7 | 8.2 |
| zh | icu-dict | 3.5 | 5.1 | 25.8 | 9.9 | 34.3 |
| zh | icu-dict+bi | 5.5 | 10.7 | 68.4 | 12.2 | 45.1 |
| zh | jieba-search | 2.5 | 4.0 | 29.4 | 6.0 | 21.7 |
| zh | charabia | 4.5 | 5.5 | 24.4 | 9.2 | 28.8 |
| ja | S2ship | 1.9 | 6.3 | 63.2 | 17.9 | 39.8 |
| ja | icu-dict | 5.9 | 7.5 | 34.1 | 40.5 | 59.3 |
| ja | icu-dict+bi | 7.2 | 12.1 | 94.4 | 52.8 | 87.1 |
| ja | lindera-ipadic | 10.1 | 12.0 | 34.1 | 41.7 | 70.5 |
| ja | lindera-unidic-base | 15.0 | 16.8 | 37.8 | 32.8 | 53.9 |
| ja | charabia | 13.2 | 15.1 | 33.9 | 53.0 | 88.5 |
| ko | S2ship | 1.9 | 4.3 | 41.5 | 7.6 | 32.0 |
| ko | lindera-ko-nori | 11.7 | 12.9 | 22.3 | 26.4 | 41.1 |
| ko | lindera-ko-nori+bi | 12.9 | 15.2 | 61.0 | 20.9 | 38.4 |
| ko | lindera-ko-dic | 9.2 | 10.8 | 31.2 | 35.6 | 70.6 |
| th | S2ship | 8.8 | 13.5 | 131.4 | 195.0 | 433.6 |
| th | icu-dict | 14.9 | 17.7 | 59.8 | 38.4 | 78.3 |
| th | icu-dict+bi | 25.5 | 32.7 | 182.9 | 245.7 | 540.7 |
| th | icu-auto (LSTM for Thai) | 155.8 | 158.4 | 60.2 | 35.7 | 75.5 |
| th | charabia | 4.8 | 6.9 | 47.4 | 36.1 | 77.9 |

Latencies were taken while other jobs ran, so compare within a language only; the large ja latencies of every arm
include the cost of a bigram or word query against a 35,000 passage index. The cost table for every arm of every
language is at the end of `results/segment-eval/main.md` and `controls.md`. Reading: words-only indexes are
smaller than S2's (zh 25.8 vs 45.8 MB, th 59.8 vs 131.4 MB); words UNION bigrams are larger than S2 (zh 68.4, ja 94.4,
ko 61.0, th 182.9 MB) and cost 1.9 to 3.5 times its index CPU (ja 1.9, th 2.4, zh 2.7, ko 3.5); the Thai LSTM costs 156 CPU s for the passages against
15 s for the dictionary, and loses nDCG@10 to the dictionary on questions (0.610 vs 0.641).

### Licenses, network, maintenance

| item | license (path:line) | data shipped | build needs network |
|---|---|---|---|
| `icu_segmenter` 2.4.0 + `icu_segmenter_data` 2.4.0 | Unicode-3.0 (`icu_segmenter-2.4.0/Cargo.toml:49`, `LICENSE:1` "UNICODE LICENSE V3"; `icu_segmenter_data-2.4.0/Cargo.toml:48`) | in the crate (`compiled_data`) | no |
| `jieba-rs` 0.12.1 | MIT (`Cargo.toml:30`); README line 74 points to a `LICENSE` file that the published crate does not contain; the dictionary `src/data/dict.txt` has no license text in the crate (upstream jieba is MIT by Sun Junyi; lindera-jieba `NOTICE.txt:52-54` reproduces that MIT notice) | in the crate (5.07 MB) | no |
| `lindera` 7.4.2 and its segmenter/dictionary crates | MIT (`lindera-7.4.2/Cargo.toml:33`, `lindera-segmenter-7.4.2/Cargo.toml:34`, `lindera-dictionary-7.4.2/Cargo.toml:34`, each `lindera-<dict>-7.4.2/Cargo.toml:35`) | NO dictionary in the crates: `build.rs` of each fetches it | YES (see below) |
| ipadic data | NAIST/ICOT free-software notice, redistribution allowed with the notice (`lindera-ipadic-7.4.2/NOTICE.txt:17-80`, the ICOT terms continue to the end of the file) | | |
| ipadic-neologd data | the ipadic notice (`lindera-ipadic-neologd-7.4.2/NOTICE.txt:1-77`) | | |
| unidic 2.1.2 data | BSD (UniDic Consortium) (`lindera-unidic-7.4.2/NOTICE.txt:17-39`) | | |
| unidic-cwj / -csj 202512 | GPL v2.0 or LGPL v2.1 or BSD, BSD text reproduced (`NOTICE.txt:13-16`, `19-50`) | | |
| jumandic data | BSD style, University of Tokyo (`lindera-jumandic-7.4.2/NOTICE.txt:17-33`) | | |
| sudachidict data | Apache-2.0, plus the UniDic BSD notice for the connection matrix (`lindera-sudachidict-7.4.2/NOTICE.txt:20-46`) | | |
| ko-dic data (mecab-ko-dic 2.1.1) | Apache-2.0 (`lindera-ko-dic-7.4.2/NOTICE.txt:17`, `207`) | | |
| cc-cedict data | CC BY-SA 4.0, share-alike (`lindera-cc-cedict-7.4.2/NOTICE.txt:21-24`): a licensing review item for a binary that embeds it | | |
| lindera-jieba data | MIT (`lindera-jieba-7.4.2/NOTICE.txt:22-24`, `52-54`) | | |
| `charabia` 0.10.0 | MIT (`Cargo.toml:34`); its German dictionary header says LGPL v3 or later (`dictionaries/txt/german/words.txt:4-9`, the FST `dictionaries/fst/german/words.fst` is built from it); the Thai FST says "PyThaiNLP/nlpo3" (`src/segmenter/thai.rs:13`) and no license text in the crate (not verified) | in the crate, but it depends on `lindera` 5.3.0 and `jieba-rs` 0.10.4, i.e. a second copy of the dictionaries | the lindera 5.3.0 dictionaries download at build time (cache dir `5.3.0-fmt2` held `mecab-ko-dic-2.1.1-20180720.tar.gz` and `unidic-mecab-2.1.2.tar.gz`) |
| `whatlang` 0.18.0 | MIT (`Cargo.toml:44`) | | no |

Lindera network behaviour, read from `lindera-dictionary-7.4.2/src/assets.rs:69-790` and observed: each `embed-*`
build script downloads a sha256-pinned dictionary archive: the published prebuilt zip from
`https://github.com/lindera/lindera/releases/download/v7.4.2/` (`prebuilt.json`; the cache record
`build_inputs.json` of `lindera-ipadic` shows `published.sha256 351e03fb...`) or the source tarball from
`https://lindera.dev/` (`build.rs`, e.g. `mecab-ipadic-2.7.0-20250920.tar.gz` sha256 `a7ba9f64...`) and builds from it.
`LINDERA_BUILD_DICTIONARY_CACHE_DIR` makes it reuse a pre-populated cache and `LINDERA_BUILD_DICTIONARY_SOURCE_BASE_URL`
/ `LINDERA_BUILD_DICTIONARY_PUBLISHED_BASE_URL` point it at a mirror. I did not build offline from an empty cache, so
"works offline with a populated cache" is read from the source, not run. Adoption blocker for reproducible builds:
the dictionary must be vendored or cached (a build-time download from a third-party host with a pinned hash).
Build time on this loaded host: ko-dic 190 s, ipadic 106 s, cc-cedict 68 s, unidic 55 s, neologd 180 s, sudachidict 173 s.

Maintenance (crates.io API, queried 2026-12-20): `icu_segmenter` 2.4.0 released 2026-10-22, 46.5 M downloads total
(30.3 M recent), 21 versions; `jieba-rs` 0.12.1 2026-12-14, 6.9 M (3.0 M recent), 56 versions; `lindera` 7.4.2 2026-12-11,
4.5 M (2.3 M recent), 147 versions, five releases between 2026-11-30 and 2026-12-11; `charabia` 0.10.0 2026-08-13, 1.65 M
(0.40 M recent), 32 versions, depends on lindera 5.3.0 (two major versions behind) and jieba-rs 0.10.4.

### Per-language recommendation

Rule used: adopt only where the gain exceeds the paired interval on BOTH the question workload and the short lookup
workload (or where the loss on one is covered by the union form), and the cost is a small, reviewable dependency.

- **zh: adopt `icu-dict+bi`.** +0.017 [+0.011, +0.025] on questions, +0.004 [+0.000, +0.007] on short lookups. Words-only
  ICU gains more on questions (+0.039 [+0.025, +0.054]) but loses 0.032 on lookups. The specialised arms do not beat
  it where it counts: `jieba-search+bi` is 0.014 below `icu-auto+bi` [-0.022, -0.007] on questions (but +0.001 [-0.002, +0.004] above it on
  lookups), `lindera-cc-cedict+bi` 0.009 below, `lindera-jieba+bi` +0.001 [-0.006, +0.007] equal; words-only `charabia` (+0.052) and `lindera-jieba` (+0.042) beat ICU words-only by 0.013 and 0.003 on
  questions but lose on lookups (charabia -0.039 [-0.049, -0.030]); no union form of charabia was run.
- **ja: adopt `icu-dict+bi`** (same crate as zh, no second segmenter, no dispatch). +0.015 [+0.007, +0.022] questions,
  +0.007 [+0.002, +0.012] lookups. `lindera-ipadic+bi` is the same (+0.002 [-0.002, +0.007] over it). The only arms
  that beat ICU+bi beyond the interval are the unidic family (`lindera-unidic-base` +0.021 [+0.009, +0.033],
  `lindera-unidic` +0.014 [+0.003, +0.025], jumandic +0.013 [0.000, +0.025]); they cost +190 MiB (unidic), +125 MiB
  (jumandic) of binary and a network build, and their union and lookup behaviour was only measured for `lindera-unidic+bi`
  (+0.004 over ICU+bi, interval includes 0). `ipadic-neologd` and `sudachidict` are worse than S2 in Recall@100.
  Keep ICU unless a 190 MiB dictionary is acceptable (or compressed and loaded at run time).
- **th: adopt `icu-dict+bi` (superseded in 0.7.0: ships the Thai LSTM).** +0.063 [+0.053, +0.074] on questions and Recall@100 +0.029 [+0.018, +0.040]; the
  dictionary segmenter beats the LSTM (`icu-auto+bi` +0.056, `icu-dict` words-only +0.064 vs `icu-auto` +0.033) and costs a
  sixth (with bigrams) to a tenth (words only) of the Thai LSTM passage CPU. On short Thai lookups the LSTM arms were measured (`icu-auto` +0.144 [+0.107, +0.181],
  `icu-auto+bi` +0.175 [+0.141, +0.208], `icu-dict` +0.108 [+0.072, +0.145]); `icu-dict+bi` on lookups was NOT run, so
  whether the LSTM's lookup advantage over the dictionary justifies its 10x index CPU is open (answered in 0.7.0, see README). `charabia` is +0.045
  on questions and -0.049 [-0.093, -0.011] on lookups, and strips Thai marks: not adopted.
- **ko: adopt `lindera-ko-nori+bi` (superseded in 0.7.0: not adopted)**; use `lindera-ko-nori` words-only only if the workload is sentence questions. nori
  morphemes are the largest gain in the study: +0.067 [+0.051, +0.083] on questions (Recall@10 0.717 vs 0.634). With
  bigrams the gain is +0.027 [+0.019, +0.034] on questions and positive on short lookups (+0.015 [+0.010, +0.021]);
  words-only nori loses 0.021 on lookups. Plain surface morphemes (`lindera-ko-dic`) gain little (+0.016 [+0.000,
  +0.031]): the gain is the removal of particles and endings and the lemma-like split of inflected forms, not the
  dictionary segmentation alone. Cost: +82 MiB binary (15.7 MB compressed), build downloads the dictionary,
  Apache-2.0 data. `charabia` korean is +0.022 [+0.007, +0.037], below nori by 0.045.
- **en, ru, de, es, fr, ar, hi: keep S2.** Every segmenter arm is within 0.002 (the arm leaves those passages
  untouched). charabia's normalisation helps ar (+0.038), ru (+0.005) and hi (+0.004) and is neutral elsewhere;
  that is a lead for a normalisation-only change (Arabic article split and letter folding), not a reason to take
  charabia, which brings a 276 MiB dictionary set with the Japanese and Korean features and an LGPL German word list.

(Superseded in 0.7.0: only `icu_segmenter` was adopted, with the Thai LSTM; the Korean dictionary was not.)
Combined set recommended: `icu_segmenter` (zh, ja, th) + `lindera` with the ko-dic dictionary only (ko): measured
binary delta icu +3.3 MiB and ko-dic +82.1 MiB; the two together were not built in one binary (additive by the
single-feature sizes: about +85.4 MiB; not measured). Without Korean the whole change is +3.3 MiB.
Smallest set that wins: ICU alone covers zh, ja and th within the interval of every specialised Han/Kana/Thai arm
except the unidic family in ja (and charabia words-only in zh, which fails on lookups); the only second dependency
that earns its size is the Korean dictionary.

### Integration plan (written before 0.7.0; superseded in 0.7.0, which implemented the ICU part differently)

This plan was written when `sch-docs` and `sch-store` were untouched (0.6.0). 0.7.0 changed both and did not follow
it on Korean (no lindera), on Thai (LSTM, not the dictionary) or on the cap (64 bigram terms plus 64 word terms);
the file and line references below are as of 0.6.0.

`crates/sch-docs/src/tokens.rs` and `scripts.rs` (as of 0.6.0):

1. `scripts.rs`: expose the class of each unit (Ideo = Han/Hiragana/Katakana/U+30FC/U+FF70, Hangul, Thai) next to
   `bigram_runs`; add `segment_runs(text, &Segmenters) -> String` that is `bigram_runs` with a per-class word list in
   front of the same bigrams (union): ICU words for Ideo and Thai pieces, ko-dic/Nori morphemes for Hangul pieces.
   `arms.rs::Arm::run_text` is the reference implementation (about 40 lines).
2. `tokens.rs`: `prepare` becomes `expand_identifiers(&segment_runs(raw, ..))` (still segment first, expand after, so
   `getUserName을` keeps splitting); `index_text` keeps its byte cut before the transform; `query_terms` uses the same
   `prepare`. The cap `MAX_SCRIPT_TERMS` (64) counts script terms: words UNION bigrams roughly doubles them, so the cap
   must be re-measured (the 64-term cap was not reproduced by any arm of this study). Segmenter construction is one
   process-wide `OnceLock` (the ICU segmenter borrows `'static` compiled data; lindera's `Segmenter` is built from the
   embedded dictionary once).
3. Dependencies: `icu_segmenter = "=2.4.0"` (default features include the Thai LSTM; `new_dictionary` needs only
   `compiled_data`: building with `default-features = false, features = ["compiled_data"]` to drop the LSTM was NOT tested)
   and `lindera = { version = "=7.4.2", default-features = false, features = ["embed-ko-dic"] }`, or the compressed
   dictionary loaded at run time to avoid the +82 MiB. The dictionary download is the reproducibility blocker above:
   pre-populate `LINDERA_BUILD_DICTIONARY_CACHE_DIR` in the release job and in CI, and record the pinned sha256.
4. Segmenter dispatch: none is needed for zh/ja/th with ICU. Korean is selected by script class (Hangul), not by
   language detection, so index time and query time agree for the same text.

`crates/sch-store/src/docs.rs` stamp (the stamp is the only thing that forces a reindex; line numbers as of 0.6.0):

5. `docs.rs:29` `DOC_FTS_FORMAT = "2"` and the stamp written at `docs.rs:380` (as of 0.6.0) as `"{DOC_FTS_FORMAT}:{policy}"` must
   change to `"3"` and `"{DOC_FTS_FORMAT}:{SEGMENTER_ID}:{policy}"`, where
   `sch_docs::tokens::SEGMENTER_ID` is a `&'static str` such as
   `icu_segmenter-2.4.0+icu_segmenter_data-2.4.0;lindera-7.4.2:mecab-ko-dic-2.1.1-20180720:nori-stoptags-1:union-bigrams-1`
   (crate versions, dictionary names and versions, the Nori stop-tag list revision, the union flag). Any dictionary,
   ICU data or stop-tag change then changes the stamp.
6. The check at `docs.rs:413-432` (as of 0.6.0) trusts a table without comparing the stamp whenever the extraction policy number is
   at least `FTS_FORMAT_MIN_POLICY` (12): `writes_current_format(&policy)` short-circuits before `stamp == ...`. That
   shortcut would keep an old bigram-only table after the segmenter change, so either bump the extraction policy past
   the current one or drop the shortcut for tables whose stamp lacks the current `SEGMENTER_ID`
   (`trusted = stamp == format!(".. {SEGMENTER_ID} ..")` first). The rebuild path (`rebuild_stale_doc_fts`,
   `REBUILD_WAIT` 300 s) already refills rows through `index_text`, so the rebuild itself needs no change; its time
   grows by 1.9 to 3.5 times for the segmented scripts (index CPU table above) and the Thai LSTM must not be used (superseded in 0.7.0: it ships the Thai LSTM, because the
LSTM wins short title lookups by +0.047 and loses questions by -0.011; see `README.md`, "Why the Thai LSTM and not
the dictionary").
7. Tests to add with the change: a stamp mismatch rebuilds; the identifier-glued-to-Hangul tests of this study; the
   edge-case panic/determinism test over the production segmenters; a golden Korean case
   (`서울은 대한민국의 수도입니다` -> `서울 대한 민국 수도 이` plus bigrams) pinned to the dictionary version.

### Not verified

- Offline build from an empty cache (only read from `assets.rs`); macOS/Windows builds; musl.
- Whether `icu_segmenter` builds and segments zh/ja/th with the LSTM feature off (smaller binary) (answered in 0.7.0,
  see README).
- The shipped query path (`tokens::fts_match_query`: 64-term cap, no star on bigrams, lone-character star) was not used by
  any arm; arms use the frozen S2 query policy (star on terms of 2+ characters, or no star). `S2ship` equals the shipped
  `A` to three decimals in zh, ja, ko, th, which says the text paths agree, not that the cap interacts well with unions.
- Union forms of `charabia`, `lindera-unidic-base`, `lindera-ipadic-neologd`, `-sudachidict`, `lindera-jieba` on short
  lookups; `icu-dict+bi` on Thai lookups; `lindera-ko-dic+bi` on lookups; the lookup probe for `jieba-cut`, `-search` on ja.
- Title lookups are an easy, synthetic probe (the title is in the passage text); they measure agreement between index
  and query segmentation, not user behaviour. MIRACL is Wikipedia prose: technical documentation with identifiers, code
  and mixed Korean/English text (the real workload) was not measured; the mixed-language tests are unit tests, not
  retrieval measurements.
- One seed, one 35,000-passage subset per language, no re-run for variance; latencies come from a loaded host.
- The per-language "oracle" rows use `jieba-search` for zh and `lindera-ipadic` for ja only; the dispatch result
  (titles routed by a per-text rule) is an explanation consistent with the numbers, not a tested cause.
- Thai `charabia` mark stripping and the German splitting claims rest on a handful of printed examples (5 th
  passages, 2 German lines), not on a corpus-wide analysis. License text of the Thai dictionary and of the jieba
  `dict.txt` inside the published crates is not stated; the MIT claim for jieba rests on the lindera NOTICE copy.
- `unidic-cwj` and `unidic-csj` were evaluated from disk, never embedded (the embed build was OOM-killed);
  `ladder.tsv` has no size row for them. The binary sizes of ICU plus Korean together were not built.
- Reviewer verdict through `omnia_task_review` was not recorded: this is a measurement study, no production change.

