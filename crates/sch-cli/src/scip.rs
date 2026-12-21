//! Zero-dependency proto3 SCIP wire decoder and overlay applier (`scheherazade index --scip`).
//!
//! Architecture (absorbed from SpannerCG `src/extraction/scip-adapter.ts` & `scip-guard.ts`):
//! - Tree-sitter remains the sole producer of symbols (IDs, spans, FTS).
//! - For SCIP-covered files, SCIP supplies compiler-exact cross-file `CALLS` / `REFERENCES` /
//!   `IMPLEMENTS` edges (`provenance = 'SCIP'`, `confidence = 1.0`), replacing heuristic edges
//!   originating from those covered files while leaving uncovered files untouched.
//! - `check_scip_guard` refuses accidentally overwriting a SCIP-covered index with a plain
//!   `scheherazade index` unless `--scip <path>` or `--no-scip-guard` is passed.

use anyhow::{Context, Result, bail};
use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, SymbolRecord};
use sch_store::Store;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

const SCIP_META_COVERED_FILES: &str = "scip_covered_files";
const SCIP_ROLE_DEFINITION: u64 = 1;
const DEF_LINE_TOLERANCE: i64 = 2;

#[derive(Debug, Clone, Default, Serialize)]
pub struct ScipOverlayStats {
    pub scip_files_read: usize,
    pub documents_seen: usize,
    pub covered_files: usize,
    pub bound_definitions: usize,
    pub edges_written: usize,
}

#[derive(Debug, Clone)]
struct ScipDocument {
    relative_path: String,
    occurrences: Vec<ScipOccurrence>,
    symbols: Vec<ScipSymbolInfo>,
}

#[derive(Debug, Clone)]
struct ScipOccurrence {
    /// 0-based start line from SCIP `Occurrence.range[0]`.
    start_line: u32,
    symbol: String,
    roles: u64,
}

#[derive(Debug, Clone)]
struct ScipSymbolInfo {
    symbol: String,
    implementations: Vec<String>,
}

/// Minimal zero-dependency proto3 wire reader for the SCIP schema subset.
struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn read_varint(&mut self) -> Result<u64> {
        let mut out = 0u64;
        let mut shift = 0u32;
        while self.pos < self.buf.len() {
            let b = self.buf[self.pos];
            self.pos += 1;
            if shift >= 64 || (shift == 63 && (b & 0x7f) > 1) {
                bail!("malformed protobuf varint (overflow)");
            }
            out |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
        }
        bail!("unexpected EOF while reading protobuf varint")
    }

    fn read_tag(&mut self) -> Result<(u32, u8)> {
        let key = self.read_varint()?;
        let field = u32::try_from(key >> 3).context("malformed protobuf tag (field overflow)")?;
        let wire_type = (key & 0x07) as u8;
        if field == 0 {
            bail!("malformed protobuf tag (field 0)");
        }
        Ok((field, wire_type))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8]> {
        let len = usize::try_from(self.read_varint()?).context("protobuf length overflow")?;
        let end = self
            .pos
            .checked_add(len)
            .filter(|&e| e <= self.buf.len())
            .ok_or_else(|| anyhow::anyhow!("unexpected EOF in length-delimited protobuf field"))?;
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_string(&mut self) -> Result<String> {
        let bytes = self.read_bytes()?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn skip_field(&mut self, wire_type: u8) -> Result<()> {
        match wire_type {
            0 => {
                let _ = self.read_varint()?;
            }
            1 => {
                let end = self
                    .pos
                    .checked_add(8)
                    .filter(|&e| e <= self.buf.len())
                    .ok_or_else(|| anyhow::anyhow!("unexpected EOF skipping 64-bit field"))?;
                self.pos = end;
            }
            2 => {
                let _ = self.read_bytes()?;
            }
            5 => {
                let end = self
                    .pos
                    .checked_add(4)
                    .filter(|&e| e <= self.buf.len())
                    .ok_or_else(|| anyhow::anyhow!("unexpected EOF skipping 32-bit field"))?;
                self.pos = end;
            }
            other => bail!("unsupported protobuf wire type {other}"),
        }
        Ok(())
    }
}

fn decode_scip_index(bytes: &[u8]) -> Result<Vec<ScipDocument>> {
    let mut r = WireReader::new(bytes);
    let mut docs = Vec::new();
    while !r.is_eof() {
        let (field, wt) = r.read_tag()?;
        if field == 2 && wt == 2 {
            let doc_bytes = r.read_bytes()?;
            docs.push(decode_scip_document(doc_bytes)?);
        } else {
            r.skip_field(wt)?;
        }
    }
    Ok(docs)
}

fn decode_scip_document(bytes: &[u8]) -> Result<ScipDocument> {
    let mut r = WireReader::new(bytes);
    let mut relative_path = String::new();
    let mut occurrences = Vec::new();
    let mut symbols = Vec::new();
    while !r.is_eof() {
        let (field, wt) = r.read_tag()?;
        match (field, wt) {
            (1, 2) => relative_path = r.read_string()?.replace('\\', "/"),
            (2, 2) => {
                if let Some(occ) = decode_scip_occurrence(r.read_bytes()?)? {
                    occurrences.push(occ);
                }
            }
            (3, 2) => {
                let info = decode_scip_symbol_info(r.read_bytes()?)?;
                if !info.symbol.is_empty() && !info.implementations.is_empty() {
                    symbols.push(info);
                }
            }
            _ => r.skip_field(wt)?,
        }
    }
    Ok(ScipDocument {
        relative_path,
        occurrences,
        symbols,
    })
}

fn decode_scip_occurrence(bytes: &[u8]) -> Result<Option<ScipOccurrence>> {
    let mut r = WireReader::new(bytes);
    let mut range: Vec<u32> = Vec::new();
    let mut symbol = String::new();
    let mut roles = 0u64;
    while !r.is_eof() {
        let (field, wt) = r.read_tag()?;
        match (field, wt) {
            (1, 2) => {
                let mut pr = WireReader::new(r.read_bytes()?);
                while !pr.is_eof() {
                    let raw = pr.read_varint()?;
                    let val = i32::try_from(raw)
                        .ok()
                        .and_then(|v| u32::try_from(v).ok())
                        .ok_or_else(|| {
                            anyhow::anyhow!("negative or out-of-range SCIP range value")
                        })?;
                    range.push(val);
                }
            }
            (1, 0) => {
                let raw = r.read_varint()?;
                let val = i32::try_from(raw)
                    .ok()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| anyhow::anyhow!("negative or out-of-range SCIP range value"))?;
                range.push(val);
            }
            (2, 2) => symbol = r.read_string()?,
            (3, 0) => roles = r.read_varint()?,
            _ => r.skip_field(wt)?,
        }
    }
    if symbol.is_empty() || range.is_empty() || symbol.starts_with("local ") {
        return Ok(None);
    }
    Ok(Some(ScipOccurrence {
        start_line: range[0],
        symbol,
        roles,
    }))
}

fn decode_scip_symbol_info(bytes: &[u8]) -> Result<ScipSymbolInfo> {
    let mut r = WireReader::new(bytes);
    let mut symbol = String::new();
    let mut implementations = Vec::new();
    while !r.is_eof() {
        let (field, wt) = r.read_tag()?;
        match (field, wt) {
            (1, 2) => symbol = r.read_string()?,
            (4, 2) => {
                let (rel_sym, is_impl) = decode_scip_relationship(r.read_bytes()?)?;
                if is_impl && !rel_sym.is_empty() {
                    implementations.push(rel_sym);
                }
            }
            _ => r.skip_field(wt)?,
        }
    }
    Ok(ScipSymbolInfo {
        symbol,
        implementations,
    })
}

fn decode_scip_relationship(bytes: &[u8]) -> Result<(String, bool)> {
    let mut r = WireReader::new(bytes);
    let mut symbol = String::new();
    let mut is_impl = false;
    while !r.is_eof() {
        let (field, wt) = r.read_tag()?;
        match (field, wt) {
            (1, 2) => symbol = r.read_string()?,
            (3, 0) => is_impl = r.read_varint()? != 0,
            _ => r.skip_field(wt)?,
        }
    }
    Ok((symbol, is_impl))
}

/// Extract the terminal identifier name from a SCIP symbol string (e.g.
/// `rust-analyzer cargo pkg 0.1.0 mod/Foo#run().` -> `run`, `...mod/Foo#` -> `Foo`).
pub fn parse_scip_symbol_name(symbol: &str) -> Option<String> {
    if symbol.is_empty() || symbol.starts_with("local ") {
        return None;
    }
    // Strip trailing descriptor suffix: `(...).` (method), `#` (type), `.` (term), `/` (ns)
    let trimmed = if let Some(no_dot) = symbol.strip_suffix(").") {
        let open = no_dot.rfind('(')?;
        &no_dot[..open]
    } else {
        symbol.trim_end_matches(['#', '.', '/', '!'])
    };
    if trimmed.is_empty() {
        return None;
    }
    // Handle backtick-quoted descriptor names
    if let Some(without_end) = trimmed.strip_suffix('`')
        && let Some(start) = without_end.rfind('`')
    {
        let name = &without_end[start + 1..];
        return (!name.is_empty()).then(|| name.to_string());
    }
    let start = trimmed.rfind(['/', '#', '.', ' ']).map_or(0, |idx| idx + 1);
    let name = &trimmed[start..];
    (!name.is_empty()).then(|| name.to_string())
}

fn expand_scip_inputs(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for p in paths {
        if p.is_file() {
            files.push(p.clone());
        } else if p.is_dir() {
            let mut dir_files: Vec<PathBuf> = fs::read_dir(p)
                .with_context(|| format!("cannot read SCIP directory {}", p.display()))?
                .flatten()
                .map(|e| e.path())
                .filter(|path| {
                    path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("scip")
                })
                .collect();
            dir_files.sort();
            files.extend(dir_files);
        } else {
            bail!("SCIP input path does not exist: {}", p.display());
        }
    }
    if files.is_empty() {
        bail!("no .scip files found in provided --scip paths");
    }
    Ok(files)
}

fn is_callable_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "function" | "method" | "constructor" | "fn"
    )
}

fn enclosing_symbol(syms: &[SymbolRecord], line_1based: u32) -> Option<&SymbolRecord> {
    syms.iter()
        .filter(|s| s.start_line <= line_1based && line_1based <= s.end_line)
        .min_by_key(|s| (s.end_line.saturating_sub(s.start_line), s.start_line))
}

/// Pure preflight guard against accidentally wiping SCIP coverage during a plain
/// `scheherazade index`. Returns `Ok(true)` when `--no-scip-guard` was explicitly passed on a
/// SCIP-covered store so the caller can drop SCIP edges and rebuild heuristic edges *after*
/// `sync_index_force` succeeds.
pub fn check_scip_guard(
    store: &Store,
    scip_paths: &[PathBuf],
    no_scip_guard: bool,
) -> Result<bool> {
    if !scip_paths.is_empty() {
        return Ok(false);
    }
    let covered: usize = store
        .get_meta(SCIP_META_COVERED_FILES)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if covered == 0 {
        return Ok(false);
    }
    if !no_scip_guard {
        bail!(
            "refusing to overwrite SCIP-covered index ({covered} files) without --scip; pass --scip <path> or --no-scip-guard to drop SCIP coverage"
        );
    }
    Ok(true)
}

/// Drop SCIP overlay edges + metadata atomically and rebuild heuristic edges so previously
/// SCIP-covered files recover their heuristic call graph even when 0 source files changed.
pub fn drop_scip_and_rebuild(store: &mut Store) -> Result<()> {
    let _ = store.clear_scip_edges_and_meta()?;
    crate::indexer::rebuild_graph(store)?;
    Ok(())
}

/// Decode one or more `.scip` files and overlay compiler-exact edges onto the SQLite store.
pub fn apply_scip_overlay(store: &mut Store, scip_paths: &[PathBuf]) -> Result<ScipOverlayStats> {
    let files = expand_scip_inputs(scip_paths)?;
    let mut hash_material = Vec::new();
    let mut docs_by_path: BTreeMap<String, ScipDocument> = BTreeMap::new();
    let mut documents_seen = 0usize;

    for path in &files {
        let bytes = fs::read(path)
            .with_context(|| format!("failed to read SCIP file {}", path.display()))?;
        hash_material.extend_from_slice(path.to_string_lossy().as_bytes());
        hash_material.push(0);
        hash_material.extend_from_slice(sch_core::compute_blake3(&bytes).as_bytes());
        hash_material.push(b'\n');
        for doc in decode_scip_index(&bytes)
            .with_context(|| format!("failed to decode SCIP protobuf {}", path.display()))?
        {
            if !doc.relative_path.is_empty() {
                documents_seen += 1;
                // Later SCIP inputs override earlier ones for the same relative_path.
                docs_by_path.insert(doc.relative_path.clone(), doc);
            }
        }
    }

    let snapshot = store.load_graph_snapshot_with_meta()?;
    let mut syms_by_file: HashMap<String, Vec<SymbolRecord>> = HashMap::new();
    let mut sym_by_id: HashMap<i64, SymbolRecord> = HashMap::new();
    for s in snapshot.symbols {
        sym_by_id.insert(s.id, s.clone());
        syms_by_file.entry(s.file_path.clone()).or_default().push(s);
    }

    // Pass 1: bind SCIP definition occurrences to tree-sitter symbols (±2 line tolerance).
    let mut def_map: HashMap<String, i64> = HashMap::new();
    let mut covered_file_ids: HashSet<i64> = HashSet::new();
    for (rel_path, doc) in &docs_by_path {
        let Some(file_syms) = syms_by_file.get(rel_path) else {
            continue;
        };
        if let Some(first) = file_syms.first() {
            covered_file_ids.insert(first.file_id);
        }
        for occ in &doc.occurrences {
            if occ.roles & SCIP_ROLE_DEFINITION == 0 {
                continue;
            }
            let Some(name) = parse_scip_symbol_name(&occ.symbol) else {
                continue;
            };
            let target_line = i64::from(occ.start_line) + 1;
            let best = file_syms
                .iter()
                .filter(|s| s.name == name)
                .filter_map(|s| {
                    let dist = (i64::from(s.start_line) - target_line).abs();
                    (dist <= DEF_LINE_TOLERANCE).then_some((dist, s.id))
                })
                .min_by_key(|&(dist, id)| (dist, id));
            if let Some((_, sym_id)) = best {
                def_map.insert(occ.symbol.clone(), sym_id);
            }
        }
    }

    // Pass 2: emit compiler-exact edges from occurrences and symbol relationships.
    let mut seen_edges: HashSet<(i64, i64, EdgeKind)> = HashSet::new();
    let mut edges: Vec<EdgeRecord> = Vec::new();
    for (rel_path, doc) in &docs_by_path {
        let Some(file_syms) = syms_by_file.get(rel_path) else {
            continue;
        };
        for occ in &doc.occurrences {
            if occ.roles & SCIP_ROLE_DEFINITION != 0 {
                continue;
            }
            let Some(&dst_id) = def_map.get(&occ.symbol) else {
                continue;
            };
            let occ_line = occ.start_line.saturating_add(1);
            let Some(caller) = enclosing_symbol(file_syms, occ_line) else {
                continue;
            };
            if caller.id == dst_id {
                continue;
            }
            let kind = sym_by_id
                .get(&dst_id)
                .filter(|s| is_callable_kind(&s.kind))
                .map_or(EdgeKind::References, |_| EdgeKind::Calls);
            if seen_edges.insert((caller.id, dst_id, kind)) {
                edges.push(EdgeRecord {
                    src_id: caller.id,
                    dst_id,
                    kind,
                    provenance: EdgeProvenance::Scip,
                    confidence: 1.0,
                });
            }
        }
        for info in &doc.symbols {
            let Some(&src_id) = def_map.get(&info.symbol) else {
                continue;
            };
            for target_sym in &info.implementations {
                let Some(&dst_id) = def_map.get(target_sym) else {
                    continue;
                };
                if src_id != dst_id && seen_edges.insert((src_id, dst_id, EdgeKind::Implements)) {
                    edges.push(EdgeRecord {
                        src_id,
                        dst_id,
                        kind: EdgeKind::Implements,
                        provenance: EdgeProvenance::Scip,
                        confidence: 1.0,
                    });
                }
            }
        }
    }

    edges.sort_by_key(|e| (e.src_id, e.dst_id, e.kind.as_str()));
    let mut covered_ids: Vec<i64> = covered_file_ids.into_iter().collect();
    covered_ids.sort_unstable();
    let inputs_hash = sch_core::compute_blake3(&hash_material);
    let edges_written = store.replace_scip_overlay_edges(&covered_ids, &edges, &inputs_hash)?;

    Ok(ScipOverlayStats {
        scip_files_read: files.len(),
        documents_seen,
        covered_files: covered_ids.len(),
        bound_definitions: def_map.len(),
        edges_written,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer;
    use sch_core::Config;
    use sch_graph::{EdgeConfidence, GraphEngine};
    use tempfile::tempdir;

    fn write_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
    }

    fn write_bytes_field(out: &mut Vec<u8>, field: u32, data: &[u8]) {
        write_varint(out, (u64::from(field) << 3) | 2);
        write_varint(out, data.len() as u64);
        out.extend_from_slice(data);
    }

    fn write_varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
        write_varint(out, u64::from(field) << 3);
        write_varint(out, v);
    }

    fn encode_occ(line_0based: u32, symbol: &str, roles: u64) -> Vec<u8> {
        let mut range = Vec::new();
        write_varint(&mut range, u64::from(line_0based));
        write_varint(&mut range, 0);
        write_varint(&mut range, 5);
        let mut out = Vec::new();
        write_bytes_field(&mut out, 1, &range);
        write_bytes_field(&mut out, 2, symbol.as_bytes());
        if roles != 0 {
            write_varint_field(&mut out, 3, roles);
        }
        out
    }

    fn encode_doc(rel_path: &str, occs: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        write_bytes_field(&mut out, 1, rel_path.as_bytes());
        for o in occs {
            write_bytes_field(&mut out, 2, o);
        }
        out
    }

    fn encode_index(docs: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for d in docs {
            write_bytes_field(&mut out, 2, d);
        }
        out
    }

    #[test]
    fn parses_scip_symbol_names_across_descriptor_forms() {
        assert_eq!(
            parse_scip_symbol_name("rust-analyzer cargo pkg 0.1.0 mod/Foo#run().").as_deref(),
            Some("run")
        );
        assert_eq!(
            parse_scip_symbol_name("scip-typescript npm pkg 1.0 `src/a.ts`/Bar#").as_deref(),
            Some("Bar")
        );
        assert_eq!(
            parse_scip_symbol_name("scip-python python pkg 1.0 mod/helper().").as_deref(),
            Some("helper")
        );
        assert_eq!(parse_scip_symbol_name("local 42"), None);
    }

    #[test]
    fn scip_overlay_resolves_ambiguous_calls_and_enforces_guard() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/foo.rs"),
            "pub struct Foo;\nimpl Foo {\n    pub fn execute(&self) {}\n}\npub fn helper() {}\n",
        )
        .unwrap();
        fs::write(
            root.join("src/bar.rs"),
            "pub struct Bar;\nimpl Bar {\n    pub fn execute(&self) {}\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("src/main.rs"),
            "pub fn entry(f: &crate::foo::Foo) {\n    f.execute();\n    crate::foo::helper();\n}\n",
        )
        .unwrap();

        let cfg = Config::for_project(root);
        let mut store = Store::open(&cfg.db_path).unwrap();
        let _ = indexer::sync_index_force(&cfg, &mut store).unwrap();

        let foo_sym = "rust-analyzer cargo app 0.1.0 foo/Foo#execute().";
        let bar_sym = "rust-analyzer cargo app 0.1.0 bar/Bar#execute().";
        let entry_sym = "rust-analyzer cargo app 0.1.0 main/entry().";

        let scip_bytes = encode_index(&[
            encode_doc(
                "src/foo.rs",
                &[encode_occ(2, foo_sym, SCIP_ROLE_DEFINITION)],
            ),
            encode_doc(
                "src/bar.rs",
                &[encode_occ(2, bar_sym, SCIP_ROLE_DEFINITION)],
            ),
            encode_doc(
                "src/main.rs",
                &[
                    encode_occ(0, entry_sym, SCIP_ROLE_DEFINITION),
                    encode_occ(1, foo_sym, 0),
                ],
            ),
        ]);
        let scip_path = root.join("index.scip");
        fs::write(&scip_path, scip_bytes).unwrap();

        let stats = apply_scip_overlay(&mut store, std::slice::from_ref(&scip_path)).unwrap();
        assert_eq!(stats.covered_files, 3);
        assert_eq!(stats.bound_definitions, 3);
        assert_eq!(stats.edges_written, 1);

        let snap = store.load_graph_snapshot_with_meta().unwrap();
        let entry_id = snap.symbols.iter().find(|s| s.name == "entry").unwrap().id;
        let foo_exec_id = snap
            .symbols
            .iter()
            .find(|s| s.name == "execute" && s.file_path == "src/foo.rs")
            .unwrap()
            .id;
        let eng = GraphEngine::from_parts(snap.symbols, snap.edges);
        let callees = eng.callees(entry_id, 1);
        assert_eq!(callees.len(), 1);
        assert_eq!(callees[0].id, foo_exec_id);
        assert_eq!(callees[0].confidence, Some(EdgeConfidence::Extracted));

        // Guard must refuse plain non-SCIP index unless --no-scip-guard is set, leaving SCIP intact.
        assert!(check_scip_guard(&store, &[], false).is_err());
        assert_eq!(
            store.get_meta(SCIP_META_COVERED_FILES).unwrap().as_deref(),
            Some("3")
        );
        assert!(check_scip_guard(&store, &[], true).unwrap());
        drop_scip_and_rebuild(&mut store).unwrap();
        assert_eq!(
            store.get_meta(SCIP_META_COVERED_FILES).unwrap().as_deref(),
            Some("0")
        );
        let after = store.all_edges().unwrap();
        assert!(!after.iter().any(|e| e.provenance == EdgeProvenance::Scip));
        assert!(
            after
                .iter()
                .any(|e| e.src_id == entry_id && e.kind == EdgeKind::Calls)
        );
    }

    #[test]
    fn wire_reader_rejects_malformed_and_adversarial_inputs_without_panicking() {
        let mut huge_len = Vec::new();
        write_varint(&mut huge_len, (2 << 3) | 2);
        write_varint(&mut huge_len, u64::MAX);
        assert!(decode_scip_index(&huge_len).is_err());

        let overflow_varint = vec![0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02];
        assert!(decode_scip_index(&overflow_varint).is_err());

        assert!(decode_scip_index(&[0x00]).is_err());
        assert!(decode_scip_index(&[(2 << 3) | 3]).is_err());

        let mut neg_range = Vec::new();
        write_varint(&mut neg_range, u64::MAX);
        let mut occ = Vec::new();
        write_bytes_field(&mut occ, 1, &neg_range);
        write_bytes_field(&mut occ, 2, b"pkg mod/f().");
        let idx = encode_index(&[encode_doc("src/a.rs", &[occ])]);
        assert!(decode_scip_index(&idx).is_err());
    }

    #[test]
    fn scip_overlay_emits_implements_and_preserves_lsp_and_structural_edges() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/iface.rs"),
            "pub trait Runner {\n    fn run(&self);\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("src/impls.rs"),
            "pub struct Worker;\nimpl Worker {\n    pub fn run(&self) {}\n}\n",
        )
        .unwrap();

        let cfg = Config::for_project(root);
        let mut store = Store::open(&cfg.db_path).unwrap();
        let _ = indexer::sync_index_force(&cfg, &mut store).unwrap();

        let snap = store.load_graph_snapshot_with_meta().unwrap();
        let runner_id = snap.symbols.iter().find(|s| s.name == "Runner").unwrap().id;
        let worker_id = snap.symbols.iter().find(|s| s.name == "Worker").unwrap().id;

        store
            .upsert_edge(&EdgeRecord {
                src_id: worker_id,
                dst_id: runner_id,
                kind: EdgeKind::Calls,
                provenance: EdgeProvenance::LspResolved,
                confidence: 1.0,
            })
            .unwrap();
        store
            .upsert_edge(&EdgeRecord {
                src_id: worker_id,
                dst_id: runner_id,
                kind: EdgeKind::Imports,
                provenance: EdgeProvenance::Extracted,
                confidence: 1.0,
            })
            .unwrap();

        let runner_sym = "rust-analyzer cargo app 0.1.0 iface/Runner#";
        let worker_sym = "rust-analyzer cargo app 0.1.0 impls/Worker#";
        let mut rel = Vec::new();
        write_bytes_field(&mut rel, 1, runner_sym.as_bytes());
        write_varint_field(&mut rel, 3, 1);
        let mut sym_info = Vec::new();
        write_bytes_field(&mut sym_info, 1, worker_sym.as_bytes());
        write_bytes_field(&mut sym_info, 4, &rel);

        let mut impl_doc = encode_doc(
            "src/impls.rs",
            &[encode_occ(0, worker_sym, SCIP_ROLE_DEFINITION)],
        );
        write_bytes_field(&mut impl_doc, 3, &sym_info);
        let iface_doc = encode_doc(
            "src/iface.rs",
            &[encode_occ(0, runner_sym, SCIP_ROLE_DEFINITION)],
        );
        let scip_path = root.join("impls.scip");
        fs::write(&scip_path, encode_index(&[iface_doc, impl_doc])).unwrap();

        let stats = apply_scip_overlay(&mut store, std::slice::from_ref(&scip_path)).unwrap();
        assert_eq!(stats.edges_written, 1);
        assert_eq!(
            store.get_meta("communities_stale").unwrap().as_deref(),
            Some("1")
        );

        let edges = store.all_edges().unwrap();
        assert!(edges.iter().any(|e| {
            e.src_id == worker_id
                && e.dst_id == runner_id
                && e.kind == EdgeKind::Implements
                && e.provenance == EdgeProvenance::Scip
        }));
        assert!(edges.iter().any(|e| {
            e.src_id == worker_id
                && e.dst_id == runner_id
                && e.kind == EdgeKind::Calls
                && e.provenance == EdgeProvenance::LspResolved
        }));
        assert!(edges.iter().any(|e| {
            e.src_id == worker_id
                && e.dst_id == runner_id
                && e.kind == EdgeKind::Imports
                && e.provenance == EdgeProvenance::Extracted
        }));
    }
}
