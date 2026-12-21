<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/scheherazade-logo-dark-mode.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/scheherazade-logo.svg" />
    <img src="assets/scheherazade-logo-dark-mode.svg" alt="Scheherazade" width="520" />
  </picture>
</p>

<p align="center">
  <em>Pronounced <strong>shuh-hair-uh-ZAH-duh</strong> (/ʃəˌhɛrəˈzɑːdə/)</em>
</p>

<p align="center">
  <strong>Rust + SQLite + Tree-sitter + Mason-LSP + LSP Gateway + Emacs MCP Server</strong><br/>
  Token-minimal code intelligence, 75+ language Tree-sitter manager, dynamic AST indexing, and unified LSP multiplexing.
</p>

<p align="center">
  <img src="assets/demo.gif" alt="Scheherazade live demo" width="840" />
</p>

---

## Highlights

- **85–96% Token Savings**: Session-aware `symbols_seen` deduplication, BLAKE3 incremental SQLite indexing, lock-free TTL reads, and capped blast-radius BFS (`analyze_impact`).
- **6 Static + 75+ Dynamic Tree-sitter AST**: Built-in Rust/Python/JS/TS/TSX/Go/Ruby AST plus runtime `libloading` of Emacs `libtree-sitter-<lang>.{dylib,so,dll}` grammars — zero binary bloat, full AST symbol & call-graph indexing for C/C++, Java, C#, Kotlin, Scala, Swift, Elixir, Zig, Lua, PHP, Dart, Haskell, Bash, SQL, Protobuf, and more.
- **Full `mason.el` Replacement**: Shares `~/.local/share/nvim/mason` with Neovim and Emacs (`mason status|sync|ensure|uninstall|upgrade`) with atomic symlinks and ownership tracking.
- **Unified LSP Gateway**: `scheherazade lsp-gateway` multiplexes multiple LSP servers over a single stdio/UDS stream, routes methods, merges `publishDiagnostics` per URI, and syncs the SQLite index on `didSave`.
- **Emacs Native Integration**: `elisp/scheherazade.el` provides bidirectional Unix Socket IPC, `xref` definitions/references/apropos, `ediff` approval gates, Magit blast-radius reports, `transient` hub, and automatic `SCHEHERAZADE_TREESIT_DIR` sharing.
- **Document & Log Intelligence**: In-process PDF/DOCX/PPTX/XLSX/HWP/HWPX/Org/Markdown search (`search_documents`), interactive HTML/SVG/Org graph rendering, and `slim_log` fault pinning.

## Install

### 1. Pre-built Bare Binaries (6 Platforms)

GitHub Releases publish **bare platform binaries only** (macOS arm64/x64, Linux x64/arm64, Windows x64/arm64) + `SHA256SUMS.txt`. `elisp/` and `skills/` are installed directly from Git.

```bash
# Quick installer (downloads latest release binary + verifies SHA-256)
./scripts/install-mcp.sh
```

Or build locally (parallel ThinLTO + `mimalloc` + `strip`):

```bash
cargo build --release
```

### 2. Emacs (`elpaca` / `use-package`)

```elisp
(use-package scheherazade
  :ensure (:host github :repo "hwiorn/scheherazade" :files ("elisp/*.el")
           :post-build (progn (add-to-list 'load-path default-directory)
                              (require 'scheherazade)
                              (scheherazade-ensure-binary-async)))
  :commands (scheherazade-mode scheherazade-menu scheherazade-lsp-gateway-contact
             scheherazade-mason-ensure-async scheherazade-treesit-status
             scheherazade-treesit-ensure-async scheherazade-treesit-ensure-all-async)
  :init
  (add-hook 'after-init-hook #'scheherazade-mode))
```

The matching platform binary is downloaded and upgraded automatically at install/update time (and on first use if missing or outdated).

### 3. AI Skill

```bash
./scripts/install-skill.sh
```

## CLI Quick Reference

```bash
# MCP stdio server (default for Claude / Gemini / Codex / Cursor / Antigravity)
scheherazade --project . mcp

# Index & query
scheherazade --project . index
scheherazade --project . query symbol <name> [--regex] [--limit 50]
scheherazade --project . query references <name>
scheherazade --project . dashboard [--port 0]

# Mason LSP management (shared ~/.local/share/nvim/mason)
scheherazade mason status
scheherazade mason ensure rust-analyzer pyright lua-language-server
scheherazade mason upgrade rust-analyzer
scheherazade mason uninstall pyright

# Which installers this host has and which language servers are installable now
scheherazade mason doctor

# Real-execution coverage: store which functions each test ran, then ask which tests a change needs
scheherazade --project . coverage collect --runner pytest --python .venv/bin/python -- tests
scheherazade --project . coverage collect --runner lcov-dir --dir cov --granularity file
scheherazade --project . coverage tests-for --merge-base origin/main [--fail-on-uncovered]
scheherazade --project . coverage tests-for --files src/calc.py   # or --symbols <id,id>

# Tree-sitter grammar management (75+ built-in + custom --repo/--rev/--subdir)
scheherazade treesit status [--dir ~/.emacs.d/tree-sitter]
scheherazade treesit ensure c java kotlin lua zig
scheherazade treesit ensure --all
scheherazade treesit ensure mylang --repo https://github.com/org/tree-sitter-mylang --rev main --subdir src
scheherazade treesit remove zig

# Unified LSP Gateway (Eglot / Neovim multiplexer)
scheherazade --project . lsp-gateway \
  --backend-json '["rust","rust-analyzer"]' \
  --route 'textDocument/hover=rust'
```

## MCP Tools

`tools/list` stays small on purpose: the default `core` profile lists 8 tools (2,527 characters; `edit` 2,982, `full` 4,723, as the serialised tool array that `schema_chars` in the tests measures; the test guards allow 2,530 for `core` and 4,730 for `full`). Select a larger surface with `SCHEHERAZADE_TOOL_PROFILE`; calling a tool outside the active profile fails with the profile to set.

| Tool | Profile | Purpose |
|---|---|---|
| `explore` | core | One call: matching symbols' verbatim source grouped by file, one-hop callers/callees, linked tests, blast-radius counts. `query` is a name, file path, phrase, a URL path (`/api/users`) or `METHOD /path`; `max_symbols` (5), `budget_chars` (6000, hard cap). A handler shows `route: GET /api/users (src/routes/users.js:3)`; a URL query prints the route and its handler as `-> file:line name #id`, or `unresolved: <reason>`. The `tests:` line lists `test_id (covered)` rows from coverage runs first (`(covered, stale: collected before HEAD)` when the run predates HEAD), then call-edge tests. |
| `find_symbol` | core | Symbol list as `path:line kind name #id` lines (+ `rev` per file; handlers add `route:` lines); `include_body`, `max_results` (20). A URL query lists the matching routes. |
| `find_referencing_symbols` | core | LSP references as `path:line:col` plus graph callers and routes; `line` is 1-based, `character` a 0-based column. The language server may need up to a few minutes on a first call in a large workspace and answers `no references yet` or a partial list meanwhile; retry. |
| `get_symbols_overview` | core | One file's symbols under its `rev`. |
| `analyze_impact` | core | Blast radius and cycles for a `symbol_id` (JSON: `tests` with covered rows first, `routes`, `unlinked`). |
| `search_documents` | core | Search indexed Markdown/Org/PDF/Office/HWP lines; `expand=N` appends up to N sections that cite the same symbols as the top hits (see Document search). |
| `read_ranges` | core | Exact line ranges of a file. |
| `find_code` | core | ast-grep structural search over rust, python, typescript, tsx, javascript, go, ruby. `pattern` or `rule` (YAML/JSON), `language`, `path` (inside the project root), `max_results` (20), `context`. `op` = `search` (default), `dump` (`code`, `format` cst/ast/pattern) or `test` (`code`, `rule`) to author rules without searching. A bare Rust function signature parses as `function_signature_item`: give the function a body, or use `pattern: {context, selector}` in a rule. |
| `edit_symbol` | edit | `op` = `replace` / `insert_before` / `insert_after` (rev-locked, syntax-checked, `text`) or `rename` (LSP; returns the workspace edit). |
| `query_graph`, `locate_and_expand`, `slim_log`, `index_status`, `render_view` | full | Graph queries, two-phase search, log folding, index stats, SVG/Org/HTML render. `index_status` caps every list (`skipped_oversize`, stale files, pending edits) to 10 entries plus a `_count`. |
| `mason` | full | `op` = `status` / `ensure` (`package`). |
| `emacs` | full | `op` = `open` / `magit_status` / `get_context` / `ediff_review`. |

`SCHEHERAZADE_TOOL_PROFILE` is `core` (default), `edit` (core + `edit_symbol`) or `full`. List responses carry an explicit `truncated: N more` line when `max_results` cuts them. `--enable-basic-tools` adds `read_file` in any profile.

A one-line `pending:` banner leads an answer when the index lags the working tree: `pending: src/a.rs (1.2s), src/b.rs (30s) (+3 more); extract_failed: x.rs; deletions refused: <why>; synced 40 files; results describe the indexed snapshot, not these edits`.

### Environment variables

| Variable | Effect |
|---|---|
| `SCHEHERAZADE_TOOL_PROFILE` | `core` (default), `edit` or `full`. |
| `SCHEHERAZADE_NO_WATCH` | `1` turns the file watcher off; the index then catches up with a tree walk per request. |
| `SCHEHERAZADE_WATCH_DEBOUNCE_MS` | Quiet time before the watcher syncs pending edits (default 2000, clamped to 100..60000). |
| `SCHEHERAZADE_INDEX_THREADS` | Indexing workers. The default is sized from the cgroup-aware CPU and memory budget and is at most 4; an explicit value is accepted up to 16. |
| `SCHEHERAZADE_INSTALL_TIMEOUT_SECS` | Seconds an installer (`mason ensure`, language-server install) may run before it is terminated (default 600). |
| `SCHEHERAZADE_LSP_INSTALL` | `background` (default; MCP answers `installing, retry` while a missing language server installs) or `blocking` (wait for the install). |

Upgrading from the 21-tool surface: `mason_*` became `mason`, `emacs_*` became `emacs`, `replace_symbol_body` / `insert_*_symbol` / `rename_symbol` became `edit_symbol` (shared `text` argument), `limit` became `max_results`, and the default profile is now `core`.

### Document search and doc-to-code links

`search_documents` ranks heading sections with SQLite FTS5 (BM25) before it falls back to a line scan. What the index does to text, at index time and again at query time:

- **Identifiers.** `getUserName`, `read_file_sync` and `crates/sch-store/src/lib.rs` are indexed whole and as their lowercase words, so `user name` finds `getUserName`. Only word segments that are entirely ASCII are split (a token needs at least two component words): camelCase and snake_case are code conventions, and splitting Cyrillic, accented or other words only adds noise. The script runs are cut out first, and the check is per segment of a token, so an identifier written against such text or against full-width punctuation or typographic quotes (`getUserName`을 호출, 调用getUserName获取用户, `「getUserName」を呼ぶ`, `“getUserName”`, `getUserName—returns`) is still split.
- **Han, Hiragana, Katakana, Hangul and Thai** runs become overlapping character bigrams (`东京是日本` becomes `东京 京是 是日 日本`; a single character stays a unigram), the way Lucene's `CJKBigramFilter` does. These scripts are written without spaces, so the default tokenizer made a whole sentence one token and a word inside it could not be found. Query terms are OR-ed. A term of 2 or more characters also matches as a prefix, as before, except these bigrams and the words below (each is a whole token in the index); a lone character of these scripts matches as a prefix only when it is the whole query, so it reaches the bigrams starting with it (inside a sentence it is usually a particle, and a prefix on it hurt Korean ranking). A query keeps at most 64 distinct bigram terms and, separately, at most 64 word terms, in query order (the bigrams first): a long Chinese, Japanese, Korean or Thai question is searched by its first 64 bigrams and 64 words and its tail is dropped, which bounds the cost of a query (about 0.2 ms per term on a 2,000-section index; 20 s for a 100,000-character query without the cap). Characters with their combining marks (decomposed kana) form one unit; text in NFC and NFD forms does not match across forms.
- **Words beside the bigrams (Han, Kana, Thai).** A Han/Kana piece and a Thai piece of such a run are also cut into words by ICU4X `icu_segmenter` 2.4.0 (licence Unicode-3.0, its data is compiled into the binary, nothing is downloaded at build or run time), and the words are indexed and queried next to the bigrams: `东京是美国` gives the bigrams `东京 京是 是美 美国` and the words `东京 是 美国`. Han and Kana use the Chinese/Japanese dictionary, Thai the LSTM model (`WordSegmenter::new_auto`); Hangul gets no words, so Korean search is the 0.6.0 one. The bigrams stay because words alone lost on short Chinese and Japanese title lookups in the measurement study that chose this (`crates/sch-docbench/RESULTS.md`, "Word segmentation study"). If the segmenter cannot be built, the run keeps its bigrams and one warning is logged. Korean (a lindera dictionary, +82 MiB and a build-time download) and charabia (+276 MiB, worse on short queries) were measured and not adopted.

  Measured with the shipped code path (`docbench run <dataset> <out.json> <name> <work> A`, system A = `Store::commit_file_batch` and `search_doc_sections`) on MIRACL subsets made by `crates/sch-docbench/scripts/prep_miracl.py` (seed 42, 35,000 passages and 1,000 questions per language; the title lookups are the study's one-line queries made from passage titles: 1,000 for zh, ja and ko, 316 for th), against the same build before the change. nDCG@10, paired bootstrap 95% interval of the difference (2,000 resamples, seed 20260):

  | set | before | after | difference |
  |---|---|---|---|
  | th questions | 0.5770 | 0.6273 | +0.0503 [+0.0382, +0.0631] |
  | zh questions | 0.3918 | 0.4092 | +0.0173 [+0.0099, +0.0246] |
  | ja questions | 0.5716 | 0.5876 | +0.0160 [+0.0076, +0.0234] |
  | ko questions | 0.5086 | 0.5080 | -0.0006 [-0.0026, +0.0013] |
  | th title lookups | 0.4419 | 0.6800 | +0.2381 [+0.2005, +0.2728] |
  | zh title lookups | 0.9311 | 0.9366 | +0.0055 [+0.0022, +0.0089] |
  | ja title lookups | 0.9210 | 0.9313 | +0.0104 [+0.0050, +0.0160] |
  | ko title lookups | 0.8915 | 0.8897 | -0.0018 [-0.0038, -0.0000] |

  English 0.5792 to 0.5788 (-0.0004 [-0.0008, -0.0000]); Russian, German, Spanish, French, Arabic and Hindi moved by at most 0.0001. MRR@10 and Recall@100 move the same way (th questions 0.5541 to 0.5979 and 0.9450 to 0.9644). Korean text itself gets no words, but 6,010 of the 35,000 Korean passages hold Han or Kana characters (Hanja, Japanese names) and the words of those are indexed; I attribute the 0.0018 on Korean titles to that (not tested separately), and it sits at the edge of the interval. The same holds for 126 English passages. The study's Thai gain with the dictionary model was +0.063 [+0.053, +0.074]; the same production path with the dictionary measures 0.6379 (+0.0610 [+0.0501, +0.0729]).

  **Why the Thai LSTM and not the dictionary.** On the same data the LSTM model is worse than the dictionary on Thai questions (0.6273 against 0.6379, -0.0107 [-0.0201, -0.0014]) and better on short title lookups (0.6800 against 0.6332, +0.0468 [+0.0246, +0.0698]). Short lookups are what an agent types into a document search, the LSTM build is 0.7 MB smaller (the Thai dictionaries are bigger than the LSTM data), and the price is index time on Thai text: 118 s of CPU against 34 s for the 35,000 Thai passages (12 s without words). This is a judgement about the workload, not a measured law; to change it, use `WordSegmenter::try_new_dictionary` in `crates/sch-docs/src/segment.rs` and drop the crate feature `auto`.

  **The 64-term cap with words.** On the 1,000 Thai questions the bigrams alone exceed 64 terms for 54 queries and bigrams and words together for 94; on the Chinese, Japanese and Korean questions neither binds (at most 25, 43 and 56 terms in total; counted with the Thai dictionary model). The cap was first shared between bigrams and words, which let the words of an early run push out the bigrams of a later one (a 45-character Han sentence followed by `東京タワー` lost every term of the second run, where 0.6.0 kept its four bigrams); it is now 64 bigrams, kept exactly as in 0.6.0, and 64 words after them. Against the shared cap that is Thai nDCG@10 0.6273 to 0.6294 (+0.0021 [+0.0004, +0.0041]) and no change at all for Chinese, Japanese and the three title sets. Raising the shared cap to 200 had changed Thai by +0.0014 [-0.0008, +0.0036] and putting the words before the bigrams by +0.0003 [-0.0014, +0.0020] (both measured earlier with the Thai dictionary model), so a longer Thai question still loses its tail: the trade is query cost for no measurable ranking gain.

  **What it costs** (stripped release build of `sch-cli`, x86_64 Linux; the corpora are the MIRACL subsets above; index CPU is the thread CPU time `docbench` reports for building the table, query times are thread CPU time of the first 200 questions repeated in 11 rounds on an index that had just been built, host load average 20 to 60, so read min and median, not a single number):

  | | before | after |
  |---|---|---|
  | binary | 19,758,160 bytes | 22,166,096 bytes (+2.30 MiB; Thai dictionary instead of the LSTM: 22,872,272) |
  | index CPU, th / zh / ja / ko / en | 12.3 / 7.4 / 9.5 / 5.2 / 3.9 s | 118.4 / 13.0 / 16.6 / 8.8 / 3.6 s |
  | FTS table, th / zh / ja / ko / en | 131 / 45 / 62 / 41 / 29 MiB | 184 / 68 / 94 / 41 / 29 MiB |

  | lang | rounds | p50 ms pre min / median | p50 ms post min / median | p95 ms pre min / median | p95 ms post min / median |
|---|---|---|---|---|---|
| th | 11/11 | 155.22 / 174.03 | 149.64 / 169.19 | 294.15 / 325.50 | 268.32 / 303.38 |
| zh | 11/11 | 3.20 / 3.72 | 11.23 / 13.58 | 7.46 / 8.67 | 31.09 / 35.00 |
| ja | 11/11 | 22.08 / 22.64 | 40.05 / 44.78 | 33.47 / 34.88 | 56.97 / 63.11 |
| ko | 11/11 | 9.23 / 10.47 | 9.90 / 10.61 | 25.86 / 30.11 | 27.47 / 29.15 |
| en | 11/11 | 38.69 / 39.19 | 38.69 / 39.65 | 54.62 / 55.48 | 55.17 / 56.91 |

  Chinese and Japanese queries cost 3.6 and 2 times as much (a one-character word such as `是` is a very common term and the query ORs it), Thai, Korean and English are unchanged within the noise.

- **Combining marks stay inside words.** The table is declared `tokenize = "unicode61 categories 'L* N* Co M*'"`, and the query-side split keeps marks too, so Thai vowel signs, Devanagari matras and the stress marks in Russian text (U+0301) no longer cut a word in pieces.

Measured on MIRACL (11 languages, 1000 queries each, `crates/sch-docbench`), nDCG@10 went from 0.014 to 0.391 for Chinese, 0.134 to 0.571 for Japanese, 0.381 to 0.508 for Korean, 0.451 to 0.578 for Thai and 0.474 to 0.535 for Hindi; Arabic, German, English, Spanish and French moved by at most 0.002. Index CPU time is 0.6x to 1.9x of before and the FTS table grows by up to a third for CJK and Thai text. A query in these scripts matches many more sections than before, so it costs more (Thai p50 44 ms to 167 ms on a 35,000-passage corpus).

**Upgrading.** The first open by 0.6.0 drops the old FTS table and refills it from the stored sections in one transaction (about 4 seconds for 57,000 sections), so search works at once; another process that opens the index meanwhile waits for it (up to 5 minutes, then fails with `waiting for another process to rebuild the document index`). Ordinary writes by a process that already has the index open, such as a running MCP server or the watcher, keep their 5-second retry and can fail with `database is locked` while another process rebuilds a very large index. The next sync then re-extracts every file once because the extraction policy is now `12:*`. A failure during the refill leaves the old table untouched and the next open tries again; an interrupted conversion resumes with the files it has not reached. `doc_fts_format` in `sch_meta` records the tokenization format and segmenter the table was filled with and, after a colon, the extraction policy its rows were last known to be in that format under.

**Upgrading from 0.6.0.** The first open refills the document FTS table from the stored sections once, because `doc_fts_format` changed from `2:<policy>` to `3-icu2.4.0-<fingerprint>:<policy>` and a table with any other stamp is rebuilt, under every extraction policy (0.6.0 trusted a table of policy `12:*` without reading its stamp). Nothing is re-extracted: the extraction policy and the document link rule are unchanged, because document links read mentions, not the FTS tokens. **`scheherazade index`, run once in the project after upgrading, is still the fastest way: it rebuilds inside its open, in one transaction, and prints its progress. `scheherazade mcp` no longer waits for the rebuild: it answers `initialize` and `tools/list` at once, runs the same one-transaction rebuild on a thread of its own, and every tool that depends on documents says so in a `status:` line until it is done (see "While the rebuild runs" below).** It takes seconds on a project index and minutes on a large Chinese, Japanese or Thai corpus: on a copy of this project's own index (57,949 sections, 377 MB, made with SQLite's backup API, the live index untouched) the first open took 6.7, 10.0 and 10.2 s of CPU (user + system; wall 25.8, 40.6 and 12.9 s on a host with a load average of 20 to 60, mostly waiting for the disk), where the same rebuild by a 0.6.0 build took 5.0, 5.4 and 7.8 s of CPU. On the 35,000 passages of the Thai MIRACL corpus (a 289 MB index, about 110 s of CPU) the rebuild took 334, 354 and 168 s of wall time on the same loaded host, and in 0.7.0 an MCP `initialize` waited 334 and 168 s for it, so a client that gives up after 60 s would have killed it each time (the server now answers `initialize` in under 25 ms on both indexes, measured below). A killed rebuild rolls back and the next open starts over; the rebuild logs a warning when it starts (with the number of sections) and when it ends (with the seconds), so a run that never reaches its end line is visible on stderr. It is not resumable: a half-filled table cannot be told from a finished one, and searching it would give wrong answers. What a waiting opener does is the difference: `index`, a one-shot `explore` and any other command that opens the index for writing (a hook that runs one included) wait for the lock (up to 5 minutes, then fail), `mcp` and its watcher do not wait at all. `scheherazade query`, when the index is fresh or another process holds the sync lock, reads the index through a read-only connection that never rebuilds, so right after an upgrade it can still answer from the 0.6.0 table, which has bigrams but no word tokens (the terms are OR-ed, so only the word terms miss); the first writing open fixes that. The fingerprint in the stamp is the pinned `icu_segmenter` version and a hash of how the compiled-in data cuts three canary sentences (Chinese, Japanese, Thai), so a build with other ICU data rebuilds the table once more; it notices a data change only where those sentences show it. If the segmenter cannot be built the fingerprint differs from a working build's, so the table is filled with bigrams only and rebuilt when the segmenter works again. Known gap, not closed: a 0.6.0 binary that opens an index this release has upgraded trusts it (its own policy and conversion target are `12`, so it does not take the index for another binary's) and writes later sections as bigrams only; this release cannot tell, because the stamp still matches. Closing it would need a counter that this release's writers keep and a trigger on `doc_sections`, a change to every document write. Deleting the `doc_fts_format` row of `sch_meta` forces a rebuild.

**While the rebuild runs (MCP).** A document search (`search_documents` with `query`, and the document fallback of `explore` when no symbol matches) answers with one status line and no results, never the old table and never an empty-looking list:

```
status: rebuilding the document index (one time after an upgrade): 12,400 of 57,976 sections (21%), 41 s elapsed, about 2 min left (estimate); document search is unavailable until it finishes; code tools are unaffected
```

`search_documents` with `section=` and every code tool (`find_symbol`, `explore` on symbols, `find_referencing_symbols`, `analyze_impact`, `get_symbols_overview`, `read_ranges`, `find_code`) answer as usual; their only mark is the existing `pending:` banner, which names `<document index rebuilding>` and any edit not yet indexed, because the sync is held back until the rebuild is over (the file watcher records edits meanwhile and runs one catch-up after, also when the rebuild had to be retried: a sync that the rebuild holds back keeps its pending edits). The estimate reads `estimating...` until 2 s have passed and 2% of the work is done, `about N s / min / h left (estimate)` after that, `finishing...` from 99%, and `no progress for N s` instead of a stale estimate once the copy itself has not moved for 30 s; while it waits for a write lock another process holds it says `waiting for another process`, and while it sums the work up front `measuring the work`. The work is weighed by the bytes of each section's text, not counted in rows, because the cost per section is not uniform (Thai, Chinese and Japanese text costs much more than English of the same length, and a long section more than a short one). On the Thai MIRACL index (35,001 sections, 131 s in the background, release build, loaded host) the estimate was off by +4%, +8%, +16%, +4%, -2% and 0% at 5, 10, 25, 50, 75 and 90% done, where a plain `elapsed / done * remaining` over rows would have been off by +79%, +75%, +65%, +36%, +24% and +21%. On a copy of this project's index (57,988 sections, 9.8 s) the estimate is within 3.5 s of the truth but up to 64% off in relative terms, because the whole rebuild is short; the sections are not in cost order, so treat a short estimate as a rough one. `index_status` (full profile) carries a `rebuild` object (`state` idle, running, done or failed; `done`; `total`; `started_at`; `eta_seconds` or null; `error` or null) for a client that polls, and `scheherazade index` prints the same `status:` lines to stderr at most every 2 s (not when stderr is a file) and a last `status: document index rebuilt (N sections in T s)` line.

When the rebuild commits, the status line disappears with no restart, and the first document answer after it starts with `status: document index rebuilt (57,976 sections in 61.3 s)`, once. If an attempt fails, the old table stays whole and the answer reads `status: document index rebuild failed: <reason>; run scheherazade index`; the server tries again after 30 s, 2 min and 10 min (`<reason>; trying again in N s` while it waits, with no lock held; a retry starts again from zero) and then leaves it failed. The reason is one line of at most 300 characters. A server that is killed in the middle leaves the old index intact, and the next start rebuilds from the beginning.

Why it is a thread with its own connection and not something else, measured on the two indexes above: the rebuild takes 131 s (Thai) and 10 s (this project) of wall time whichever way it runs, so the only thing a design can change is who waits for it. The write lock is held for all of it, which is what makes it all or nothing, so readers (WAL) keep the old snapshot and only the writers have to be held back, which the server does by skipping its sync and bookkeeping writes. A shadow table filled without the lock and swapped in with `ALTER TABLE ... RENAME` was tried and rejected: SQLite does rename an FTS5 table, but a sync that writes into the live table while the shadow is filled is lost by the swap (`an_fts5_table_renames_but_a_swap_loses_what_was_written_during_the_shadow_build`), and keeping the two in step takes a change log of its own. A chunked, resumable rebuild was rejected too: it needs a progress marker the stamp cannot express, and a half-filled table would be searchable. The measurement on the 35,001 Thai sections: 17 ms to `initialize` and 0 ms to `tools/list` with the rebuild running, 131 s until the status line was gone; 135 s of blocked `initialize` before this change on the same copy. On this project's index: 24 ms against about 9 s.

**Going back to 0.5.x.** An older binary that opens an upgraded index sees policy `12:*`, re-extracts every file under its own policy `11:*`, and writes the rows into the new table without bigrams; it never rebuilds a table. The next 0.6.0 open notices the policy no longer covers the stamp and refills the table from the stored sections, so Chinese, Japanese and Thai search works again at once, and the next sync converts the rest. While an older binary is part-way through such a conversion (it records a blank policy and its own target), 0.6.0 cannot tell what it has written so far and rebuilds the table on every open until that conversion finishes. Until the first 0.6.0 open, an older binary's CJK and Thai results are the 0.5.x ones.

**Which code a document section links to.** A backtick mention links a symbol when exactly one symbol carries the name. A path (`src/a.rs::Foo`), a dotted chain or call parentheses is enough evidence by itself. A bare method, a prose-like free function and, since 0.6.0, a bare single-word class (`Review`, `Down`, `Skill`: one capitalised English word of 3 to 12 letters) link only when the section or one of its parents also cites the target's file, or another linked symbol of that file whose name has at least 5 characters. Graphify links every bare class without evidence; an independent audit of 25 such links in this project's own docs found 12 correct (precision 0.48), because words like `Review` and `Down` are prose or key names. The 5-character threshold was tuned on those 25 labels, so it is a tuned parameter, not a derived one. A second, held-out labeling of 64 links after the change (`linkaudit2/labels2.tsv` of the review session: all 34 bare single-word links, plus a random 30 of the single-word class links, 24 of them qualified and so unaffected by the rule) measured a precision of 0.94 [0.81, 0.98] for the 34 bare links (32 correct, 1 wrong, 1 unsure) and 0.97 for the random 30 (29 of 30). The 34 bare links sit on only 18 distinct symbols, so the real interval is wider than the stated one. The two wrong links were `Punct` (an enum of a third-party app linked to an Omnia Rust enum of the same name) and `Workspace` (see the known gap below). The links are recomputed on the next sync after an upgrade without parsing any file again (`doc_ref_rule_version` in `sch_meta`).

What the rule does not cover: acronyms (`HTTP`, `URL`) and names longer than 12 letters (`Configuration`) still link without evidence. That is deliberate and untested: the audit had no data on them, so the rule was not widened. A method accepted through the owner-type test (a bare method whose owner class the section cites) never counts as evidence for another link. Known gap: a qualified mention (`Omnia::Workspace`) is matched to a symbol by its last segment and a path suffix only, so it can link to a same-named symbol of another component (`Servitor::Workspace`); this is the `Workspace` link above and is not fixed yet.

**Documented in.** `explore` lists up to 3 sections that cite a symbol under it, as `doc: path:line (heading path)` (the line of the mention), with the same `(stale: ...)` marker `search_documents` prints. The rows use whatever room is left under `budget_chars` once every shown symbol is rendered in full and the `[!] TRUNCATED` banner, when more symbols matched than `max_symbols` shows, is counted: they are added for as many of the shown symbols (best match first) as fit, and a tight budget drops them without changing anything else and without cutting a symbol body. Only links that survive the rules above appear. It adds no argument and no tool text.

**Expand.** `search_documents expand=N` (default off, at most 10) follows the code symbols that the top 3 hits cite, the same `->` rows each hit already prints, to the other sections that cite one of them, and lists up to N of those after the direct hits as `related: ...` rows (`path:line (heading path) via Symbol`, with the stale marker). Sections sharing more symbols with the hits come first, then the better-ranked hit, then citation confidence. A symbol cited by more than 12 sections is skipped: 12 is the 99th percentile of the 5,266 symbols with any citation in this project's own index (median 1, maximum 82), and a hub says little about any one section. The idea comes from KAG's entity-to-chunk expansion (Apache-2.0, `kag/common/tools/algorithm_tool/chunk_retriever/ppr_chunk_retriever.py:67-109` and `kag/common/graphstore/memory_graph.py:296-363`): KAG ranks the chunks next to the query's entities with personalised PageRank, this takes one hop because the link graph is bipartite and sparse, and gets its entry points from the direct hits instead of an NER model and embeddings. Size on that index: of 2,000 random sections used as the only hit, 67% had at least one related section (mean 3.0, 90th percentile 8, maximum 22); a row is 181 characters on average (90th percentile 258), so `expand=3` adds about 540 characters and the cap of 10 about 1,800 to 2,600. The new argument grows `tools/list` by 28 characters (core 2,499 to 2,527, edit 2,954 to 2,982, full 4,695 to 4,723, recounted with `schema_chars`; this file said 2,498, 2,953 and 4,694 before, one character low). No tool description changed, but `SERVER_INSTRUCTIONS` (sent once in `initialize`) grew from 758 to 780 characters (`expand=N adds linked` after `section= reads one`). Headroom against the guards in the tests: 3 characters for `core` (2,530) and 7 for `full` (4,730); the instructions are at their cap of 780, so the next addition must make room first.

**When `explore` finds no symbol.** The answer still starts with the `no symbols match ...` line (and the did-you-mean hint, if any). Then up to 2 document sections that cover the query follow, each as in `search_documents` with its stale marker and linked `->` symbols. A section covers it when a strict majority of the query's terms occur in its heading path or its whole own text: a term must start a word of the section (`get` is not found inside `target`), a script term (a Han, Kana, Hangul or Thai bigram; the query's ICU words are not counted, because a one-character word such as the particle `是` would match by itself) is found as characters, stop words (`the`, `how`, ...) and Latin terms under 3 characters are not counted, and a query left with no counted term gets no fallback. So `valdiate_args` (terms `valdiate`, `args`) does not pull in a section that only says `args`, and `fetchUserProfle` (`fetchuserprofle`, `fetch`, `user`, `profle`) needs three of the four. The section's words are split like the query's before they are compared, so `SessionHookPolicy` in a section covers a `SessionHookPolicy` query (`sessionhookpolicy`, `session`, `hook`, `policy`). Known gaps: words are compared as written, and the index folds diacritics while this check does not, so `configuracion servidor` finds `configuración del servidor` but counts one of two terms and gets no fallback; the stop-word list is English only, so German `und` and `die` count as terms. The check reads each candidate's text (cut where the index cuts it) and tokenizes it: 23 ms for a 200,000-character section, about 190 ms when all 8 candidates are that large (release build, min of 11 runs; the time does not depend on the number of terms). They follow under a `docs fallback: ...` label and stay inside `budget_chars`: the pending banner and the label count against it, rows are cut by whole lines, and the label is written only when at least one row line fits after it. If the document index fails, the answer is the plain no-match one. A query that matches neither a symbol nor a document gets exactly the old answer. Id queries (`#123`) and a URL query that matches a route are not affected; a URL-shaped query that matches no route is searched like any other phrase. The Omnia hook does not receive the fallback: `scheherazade explore` still exits 4 when the answer opens with `no symbols match`, as before, and the hook returns on a non-zero exit, so only MCP callers and a person running the command see the document sections.

**Heading weight (measured, not shipped).** Weighting a heading match above a body match (a separate FTS column for the heading path, `bm25(fts, w, 1.0)`) was measured on MIRACL (11 languages) and two technical-docs sets for `w` of 1.5, 2, 3 and 5. It gains up to +0.030 nDCG@10 in Japanese, +0.021 in Thai and +0.017 in Russian, and loses beyond noise in Hindi (-0.004 to -0.017) and on queries copied from body text, so the ranking stays as it was. Numbers: `crates/sch-docbench/RESULTS.md`, "Heading weight in the FTS ranking".

**Naming aliases (measured, not shipped).** A rule was tried that lets a mention reach the one callable symbol with the same words in another naming convention (`session_hook_policy` for `SessionHookPolicy`, `beforeOffset` for `before_offset`; only when no symbol carries the exact name, never for a single word, a constant or a non-ASCII name, ambiguous when two names share the words, and with the same section evidence as a bare single-word class). On a copy of this project's own index (57,813 sections, 111,806 mentions) it added 85 links to 10,377 and changed none, in 58 distinct symbols. I labelled all 85 by reading the doc line and the symbol (one labeller, the author of the rule, strict identity: the mention must name that symbol): 6 correct, 41 wrong, 38 unsure, so precision is 0.07 and at best 0.52 if every unsure one counted. Most were a snake_case word that names a module, a test filter, a tool, a JSON key or an enum variant in the docs and happens to match a Pascal-case type or a function of the same words. A fresh random 30 of the existing 10,377 links, labelled the same way, gave 28 correct, 1 wrong and 1 unsure (0.93, Wilson 95% interval about [0.79, 0.98]; the earlier held-out audits above are the better estimate). Adding the 85 would have moved the overall figure by about 0.8 points downward, so the rule was dropped and the link rules above are unchanged. The other forms in the request were counted in the same docs (154,971 lines) and not built: `Type#method` appears in 10 code spans, a trailing `?` or `!` in 2, and `Full Name (ABBR)` with matching initials in 9 places, of which 1 names a symbol (a method `okf`); `Foo::bar` and `foo.bar` already give the same mention. The `Workspace` link to `Servitor::Workspace` from a qualified `Omnia::Workspace` mention (known gap above) is untouched, since no qualified rule changed. The 85 labels and the prototype diff are not committed.

### Cross-language links

Besides HTTP client-to-route links, the indexer connects the using side of a contract with its definition, so `explore` and `analyze_impact` show them (edge kinds `orm_map`, `grpc_link`, `graphql_link`, `event_link`; filter with `edge_types`). Each was ported from the matching seam of Auryn (MIT) and stays unlinked, with a reason, when a name fits more than one definition.

| Kind | Using side | Definition |
|---|---|---|
| `orm_map` | SQLAlchemy model with `__tablename__` | `CREATE TABLE` in a `.sql` file |
| `grpc_link` | `<Svc>Stub` / `<Svc>Client` call (Python, Rust, TypeScript/JavaScript, Ruby, Go `pb.New<Svc>Client`); server class, `impl` or Go struct embedding `Unimplemented<Svc>Server`; a type that defines every rpc of a service (method set); Node `server.addService(pkg.<Svc>.service, {rpc: handler})` | `rpc` in a `.proto` file |
| `graphql_link` | `gql` template or `gql()` call; resolver map, decorator or root-type class (`QueryType`, `Types::QueryType`, `<Type>Resolver`, Go gqlgen `queryResolver` receivers) | root field in a `.graphql` schema |
| `event_link` | subscriber of a literal topic string | publisher of the same topic (different file, at most 16 on a side) |

Event forms read: `.send/.produce/.publish`, `.subscribe`, Go `.Publish/.Subscribe` and the other NATS, amqp091, go-redis, franz-go, sarama and kafka-go calls (each argument is read in the slot the client gives it, so `Publish(subject, "payload")` names no topic), Kafka `Topic`/`GroupTopics` literals, Spring `convertAndSend` and `@KafkaListener`/`@RabbitListener`.

Java and Kotlin facts need a method symbol, and no Java or Kotlin grammar is compiled in: they are produced only where a grammar library is installed (see `treesit`). Without one those files yield no event facts; this was tested with hand-built symbols, not through the indexer.

Not built, because Auryn has no matching seam: Rails/ActiveRecord, Diesel and sqlx models (Auryn's ORM seam reads SQLAlchemy only), Go `pb.Register<Svc>Server(s, &impl{})` registrations, Go GraphQL operation documents (Auryn reads `.js`, `.ts`, `.py` and `.rb` hosts only), transitive Go struct embedding, and a registered Node handler defined in another file than its `addService` call (Auryn resolves it project-wide, a fact here hangs on a symbol of its own file). The method-set rule is Auryn's and can link a wrapper that merely mirrors the rpc names of a service (seen once on real code: a client wrapper with `Attach` and `Detach`). Two costs to know: link facts are re-extracted once after an upgrade (the extraction policy changed; an interrupted conversion resumes), and a project that has any `.sql`, `.proto` or `.graphql` file or any recorded fact rebuilds the whole graph on every incremental sync instead of only the changed files' part, because a contract can be edited far from its users. Every file that mentions `grpc`, `_pb` or `tonic` stores one `grpc.member` fact per method of each concrete type with two or more methods, which is the price of the method-set rule.

### Workspaces (links across repositories)

Each project keeps its own index. To see calls that cross repositories (an HTTP request, a gRPC client, a GraphQL operation, a published topic, an ORM model in one repo and the route, `.proto`, schema, subscriber or `CREATE TABLE` in another), list the siblings in `<project>/.scheherazade/workspace.json`:

```json
{"siblings": [{"name": "orders-service", "root": "../orders-service"}]}
```

`explore`, `analyze_impact` and `find_referencing_symbols` then print `cross-repo -> repo:path:line name` (this symbol depends on a sibling's) and `cross-repo <- ...` (a sibling's symbol depends on this one, so a change here can break it). Nothing of a sibling is copied or stored: its index is opened read-only, and what linking reads from it is kept in memory only until the sibling is indexed again, so a sibling that is re-indexed is picked up by the next query. A project without the file behaves exactly as before. A match that fits more than one repository stays unlinked and says why. A sibling that is missing, unreadable, stale, or whose index leaves its directory through a symlink is named in the answer instead of being left out silently. The file is per project: list each other to see links in both directions. The siblings' contracts, facts, calls and routes are read once per sibling index and kept in memory (at most 16 siblings) until the sibling is written again; the first query after a re-index pays the read, whose cost grows with the sibling's size. This project's own side is still read on every call.

#### Plain symbol references across repositories

Besides contracts, a call that names a module of a sibling links to the definition that module holds: `cross-repo -> sibling:path:line name [symbol_ref, 0.90] (billing.core#charge)`, and the same pair read from the other end (`cross-repo <- caller`) for the symbol being called. Nothing is stored, and the sibling is asked only for the one name, so a query stays cheap however large the sibling is, with one exception: a sibling whose index was written by 0.4.0 has no index of the hints by target, and is opened read-only so none is added. Looking up its callers would read every hint row for every symbol, so that sibling is skipped for plain references with the note `workspace: sibling <name> has no plain-reference index (re-index it with this version); plain references to it are not shown`. Its contract links keep working, and indexing it again with this version adds the index.

Ported from Auryn's linkage key resolution (ADR 0004 decisions 2, 3 and 6; `reconcile_linkages` in `linkage.py`, MIT). What follows from it:

- **Local first.** A call this project resolves itself, or whose module it defines itself, is never offered to a sibling.
- **A key is a module and a name, never a bare name.** `new`, `get`, `init`, a call on a variable, `Class.method` without a module, a relative import, a standard-library module and any single-part Python module never link. A class member links only through its class; a free function never binds a method.
- **Exact match.** Python: `from billing.core import charge` (also `import billing.core as bc; bc.charge()`) reaches `billing/core.py`, or a file whose module path merely ends in `billing.core` (`packages/x/src/billing/core.py`, shown with confidence 0.75) only when it is the one such file. Rust: `ledger::billing::charge` reaches `pub fn charge` in the module `billing` of the crate directory `ledger` (confidence 0.90), not through a re-export, not in `tests/`.
- **Only what a sibling exports.** Private names (`_helper`), test symbols and Rust items without a plain `pub` are never a target.
- **Two definitions are never merged.** When more than one definition fits (two siblings, or two in one), nothing links and the output says `cross-repo unlinked [symbol_ref] ...: 2 definitions fit this reference, in a, b`.

Not linked, because the index has no reference for them: TypeScript and JavaScript (a package name is not a path in the sibling), Go, Java and the other languages, Rust items re-exported at a crate root, and a Rust sibling that is a single crate at the repository root (its crate name is in `Cargo.toml`, which is not indexed). Auryn does not link them either.

Which tools show cross-repository lines: `explore` (each shown symbol), `analyze_impact` (the `cross_repo` field), and `find_referencing_symbols` (for the symbol at the position). `find_symbol`, `get_symbols_overview`, `find_code`, `read_ranges` and `search_documents` list or read code and have no per-symbol answer about who depends on what, so they show none.

`edge_types` accepts `symbol_ref` besides the stored kinds, and selects the cross-repository links by kind too: `edge_types=symbol_ref` lists only these links (and no local edges), `edge_types=calls` hides every cross-repository link.

#### Which siblings may be linked (the allowlist)

A sibling is opened only when its directory is allowed by a file in **your** configuration, not by the project:

- Path: `$SCHEHERAZADE_WORKSPACE_ALLOW_FILE` if set, else `${XDG_CONFIG_HOME:-$HOME/.config}/scheherazade/allowed-roots.json`.
- Form: `{"allowed_roots": ["/home/me/work", "/home/me/oss/auryn"]}`. Entries must be absolute and existing; others are ignored and named in the output. An entry that `allow` would refuse (below) is ignored the same way when the file is read, so a hand-edited file cannot grant more than the command.
- Rule: the sibling's real path (symlinks and `..` resolved) must be one of the listed directories or inside one. Otherwise the sibling is `REJECTED`, its index is never opened, and the note says `allow it with: scheherazade workspace allow <dir>`. With no file, nothing is allowed. A file that cannot be read or parsed rejects every sibling, and says so.
- A project without a `workspace.json` is unaffected and does not read the allowlist.

Commands (none of them reads anything from a sibling's index):

```
scheherazade workspace allow <dir>    # add <dir> (stored as its real path); creates the file 0600 in a 0700 directory; repeating it changes nothing
scheherazade workspace revoke <dir>   # remove it again
scheherazade workspace list           # the allowlist path and entries, and for this project each listed sibling: allowed, REJECTED or MISSING
```

`allow` refuses `/`, your home directory and any directory above it, any directory every local user can write to (such as `/tmp`, since another user could plant a sibling project in it), and anything that is not a directory: allow the folder that holds the projects you trust, not everything you own. `list --json` prints the same as JSON.

**Changed since 0.4.0 (breaking).** In 0.4.0 every sibling in `workspace.json` was opened. A `workspace.json` committed in a cloned repository could therefore list another project of yours by absolute path or `..` and make `explore` and `analyze_impact` read its index (read-only) and print its symbol names into the agent's output. The project's own file can no longer grant itself that access. If you used a workspace with 0.4.0, run `scheherazade workspace allow <dir>` once for each directory that holds your sibling projects (for example `scheherazade workspace allow ~/work`); until then those siblings show as `REJECTED` with that exact command.

**Changed since 0.4.0.** `edge_types` now also filters the cross-repository lines: `edge_types=calls` hides the contract lines (`http_call`, `grpc_link` and the other kinds) that 0.4.0 showed whatever the filter was, and `edge_types=symbol_ref` alone leaves the local walk empty.

## Architecture

| Crate | Role |
|---|---|
| `sch-core` | Config, 70+ language detector, BLAKE3 rev, atomic lock/edit, `slim_log` |
| `sch-store` | SQLite WAL store, lock-free TTL snapshots, FTS5, `symbols_seen`, vacuum/prune |
| `sch-ast` | 6 static Tree-sitter grammars + `libloading` dynamic `.dylib/.so/.dll` AST & syntax gate |
| `sch-graph` | Petgraph call graph, capped BFS `analyze_impact`, Tarjan SCC cycles |
| `sch-docs` | In-process PDF, DOCX, PPTX, XLSX, HWP, HWPX, Org, Markdown extractor |
| `sch-mason` | `mason-org/mason-registry` SHA-256 sync + dual Nvim/`mason.el` install/uninstall/upgrade |
| `sch-lsp` | LSP stdio client + `lsp-gateway` multi-backend multiplexer & diagnostics merger |
| `sch-emacs` | Bidirectional Unix Domain Socket IPC (`ediff`, context push, jump, pins) |
| `sch-render` | SVG, Org-mode, and interactive HTML/JS dashboard renderer |
| `sch-structural` | ast-grep (`ast-grep-core` 0.36.3) structural search, rule dump and test, path-confined to the project root |
| `sch-coverage` | Per-test coverage collection (pytest, lcov-dir, command), `tests_for` selection over stored `test_cover` rows |
| `sch-cli` | CLI, MCP stdio server (explore + 15 other tools behind profiles), rayon chunked indexer, 75-lang `treesit` builder |

## Local CI & Releases

CI builds run on **tags only** (`v*`) across 6 native GitHub runners. Before tagging, run:

```bash
./scripts/ci-local.sh
```

## License

MIT
