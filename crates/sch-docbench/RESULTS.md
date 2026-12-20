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
  are Wikipedia text (CC BY-SA); nothing was redistributed or committed.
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

