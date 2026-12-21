# Cross-Language Links and Workspaces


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

## Workspaces (links across repositories)

Each project keeps its own index. To see calls that cross repositories (an HTTP request, a gRPC client, a GraphQL operation, a published topic, an ORM model in one repo and the route, `.proto`, schema, subscriber or `CREATE TABLE` in another), list the siblings in `<project>/.scheherazade/workspace.json`:

```json
{"siblings": [{"name": "orders-service", "root": "../orders-service"}]}
```

`explore`, `analyze_impact` and `find_referencing_symbols` then print `cross-repo -> repo:path:line name` (this symbol depends on a sibling's) and `cross-repo <- ...` (a sibling's symbol depends on this one, so a change here can break it). Nothing of a sibling is copied or stored: its index is opened read-only, and what linking reads from it is kept in memory only until the sibling is indexed again, so a sibling that is re-indexed is picked up by the next query. A project without the file behaves exactly as before. A match that fits more than one repository stays unlinked and says why. A sibling that is missing, unreadable, stale, or whose index leaves its directory through a symlink is named in the answer instead of being left out silently. The file is per project: list each other to see links in both directions. The siblings' contracts, facts, calls and routes are read once per sibling index and kept in memory (at most 16 siblings) until the sibling is written again; the first query after a re-index pays the read, whose cost grows with the sibling's size. This project's own side is still read on every call.

### Plain symbol references across repositories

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

### Which siblings may be linked (the allowlist)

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

