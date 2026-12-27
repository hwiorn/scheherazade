pub mod calls;
pub mod routes;
pub mod xlang;
pub mod xlink;

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub mod sizing;

#[derive(Debug, Error)]
pub enum SchError {
    #[error("revision conflict on {path}: expected {expected}, found {actual}")]
    RevConflict {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("syntax validation failed ({lang}): {message}")]
    SyntaxInvalid { lang: String, message: String },
    #[error("not found: {0}")]
    NotFound(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("other error: {0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, SchError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Code,
    Doc,
    Config,
}

impl FileKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Doc => "doc",
            Self::Config => "config",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "doc" => Self::Doc,
            "config" => Self::Config,
            _ => Self::Code,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Calls,
    Imports,
    Implements,
    References,
    Route,
    Ipc,
    DocRef,
    HttpCall,
    /// ORM model class -> the SQL table it maps to.
    OrmMap,
    /// gRPC client, `.proto` rpc and server handler, linked by service and method name.
    GrpcLink,
    /// GraphQL operation, schema root field and resolver, linked by schema coordinate.
    GraphqlLink,
    /// Message-bus subscriber -> publisher of the same literal topic.
    EventLink,
    /// A per-file fact about one side of a contract above (stored as an edge hint, never as an
    /// edge); the graph rebuild pairs the facts up.
    XlinkFact,
}

impl EdgeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Calls => "calls",
            Self::Imports => "imports",
            Self::Implements => "implements",
            Self::References => "references",
            Self::Route => "route",
            Self::Ipc => "ipc",
            Self::DocRef => "doc_ref",
            Self::HttpCall => "http_call",
            Self::OrmMap => "orm_map",
            Self::GrpcLink => "grpc_link",
            Self::GraphqlLink => "graphql_link",
            Self::EventLink => "event_link",
            Self::XlinkFact => "xlink_fact",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "imports" => Self::Imports,
            "implements" => Self::Implements,
            "references" => Self::References,
            "route" => Self::Route,
            "ipc" => Self::Ipc,
            "doc_ref" => Self::DocRef,
            "http_call" => Self::HttpCall,
            "orm_map" => Self::OrmMap,
            "grpc_link" => Self::GrpcLink,
            "graphql_link" => Self::GraphqlLink,
            "event_link" => Self::EventLink,
            "xlink_fact" => Self::XlinkFact,
            _ => Self::Calls,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EdgeProvenance {
    Extracted,
    LspResolved,
    Scip,
    Inferred,
}

impl EdgeProvenance {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Extracted => "EXTRACTED",
            Self::LspResolved => "LSP_RESOLVED",
            Self::Scip => "SCIP",
            Self::Inferred => "INFERRED",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "LSP_RESOLVED" => Self::LspResolved,
            "SCIP" => Self::Scip,
            "INFERRED" => Self::Inferred,
            _ => Self::Extracted,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStat {
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub inode: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub id: i64,
    pub path: String,
    pub kind: FileKind,
    pub lang: String,
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub inode: u64,
    pub blake3: String,
    pub rev: String,
    pub indexed_at: i64,
    /// The extraction policy this file's rows were written under; empty when never stamped.
    pub extraction_policy: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolRecord {
    pub id: i64,
    pub file_id: i64,
    pub file_path: String,
    pub name: String,
    pub fqname: String,
    pub kind: String,
    pub signature: String,
    pub start_line: u32,
    pub end_line: u32,
    pub byte_start: usize,
    pub byte_end: usize,
    pub parent_id: Option<i64>,
    pub is_test: bool,
    pub deprioritize_weight: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeRecord {
    pub src_id: i64,
    pub dst_id: i64,
    pub kind: EdgeKind,
    pub provenance: EdgeProvenance,
    pub confidence: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocLine {
    pub line_no: u32,
    pub page_or_sheet: String,
    pub section_path: String,
    pub text: String,
}

/// A file the watcher saw change that the index does not reflect yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingEdit {
    pub path: String,
    /// Milliseconds since the most recent event for this path.
    pub age_ms: u64,
    /// True while a sync that started after the last event is running, so the next
    /// completed sync absorbs the edit.
    pub indexing: bool,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Whether the index reflects the working tree.
///
/// `stale_files` lists only what is wrong (`extract_failed:<path>`, `<indexing_in_progress>`),
/// never the files a sync successfully refreshed, so it stays small on a cold index.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FreshnessEnvelope {
    pub stale: bool,
    pub stale_files: Vec<String>,
    /// Files parsed by the sync that produced this envelope.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub synced_files: usize,
    /// Files whose re-extraction failed; their last good records are kept. Capped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extract_failed: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub extract_failed_count: usize,
    /// Edits seen by the watcher and not yet indexed, oldest first. Capped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_edits: Vec<PendingEdit>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pending_count: usize,
    /// Why deletions were not applied (shrink guard), when they were refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions_refused: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdiffReview {
    pub review_id: String,
    pub file_path: String,
    pub base_rev: String,
    pub proposed_content: String,
    pub final_content: Option<String>,
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavingsSummary {
    pub total_calls: i64,
    pub full_file_tokens: i64,
    pub returned_tokens: i64,
    pub saved_tokens: i64,
    pub savings_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub tool_profile: ToolProfile,
    pub max_code_file_bytes: u64,
    pub project_root: PathBuf,
    pub db_path: PathBuf,
    pub mason_root: PathBuf,
    pub lsp_idle_timeout_secs: u64,
    pub max_response_bytes: usize,
    pub enable_basic_tools: bool,
    /// Opt in to Emacs commands and editor IPC.
    #[serde(default)]
    pub emacs_enabled: bool,
    pub deprioritize_patterns: Vec<String>,
    /// Serve the index as it is: no tree walk and no sync before a read (`explore --no-index`).
    pub frozen_index: bool,
    /// Where the user-level list of roots a workspace may link to is read. `None`: the
    /// environment variable `SCHEHERAZADE_WORKSPACE_ALLOW_FILE`, then the XDG config directory.
    pub workspace_allow_file: Option<PathBuf>,
}

/// Resolve the project-local data directory name from `SCHEHERAZADE_DIR`, defaulting to
/// `.scheherazade`. Only `.scheherazade` or a single `.scheherazade-<suffix>` segment is
/// accepted (no slashes, colons, `..`, or control characters), guaranteeing the scanner and
/// watcher always exclude it.
pub fn resolve_data_dir_name(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim) else {
        return ".scheherazade".to_string();
    };
    let valid_prefix = s == ".scheherazade"
        || (s.starts_with(".scheherazade-") && s.len() > ".scheherazade-".len());
    if !valid_prefix
        || s.contains('/')
        || s.contains('\\')
        || s.contains(':')
        || s.contains("..")
        || s.chars().any(char::is_control)
    {
        return ".scheherazade".to_string();
    }
    s.to_string()
}

impl Config {
    pub fn for_project(project_root: impl AsRef<Path>) -> Self {
        let supplied = project_root.as_ref();
        let root = supplied
            .canonicalize()
            .or_else(|_| std::path::absolute(supplied))
            .unwrap_or_else(|_| supplied.to_path_buf());
        let data_dir = resolve_data_dir_name(std::env::var("SCHEHERAZADE_DIR").ok().as_deref());
        let db_path = root.join(data_dir).join("index.db");
        let mason_root = default_mason_root();
        Self {
            project_root: root,
            db_path,
            mason_root,
            lsp_idle_timeout_secs: 900,    // 15 minutes default
            max_response_bytes: 32 * 1024, // 32 KiB adaptive fallback threshold
            enable_basic_tools: false,
            emacs_enabled: false,
            tool_profile: ToolProfile::from_env(),
            max_code_file_bytes: env_u64("SCHEHERAZADE_MAX_CODE_FILE_BYTES")
                .unwrap_or(DEFAULT_MAX_CODE_FILE_BYTES),
            deprioritize_patterns: vec![
                "tests/".to_string(),
                "test_".to_string(),
                "_test.".to_string(),
                ".spec.".to_string(),
                ".d.ts".to_string(),
                "fixtures/".to_string(),
            ],
            frozen_index: false,
            workspace_allow_file: None,
        }
    }

    pub fn deprioritize_weight_for(&self, rel_path: &str, is_test: bool) -> f64 {
        if is_test {
            return 0.35;
        }
        for pat in &self.deprioritize_patterns {
            if rel_path.contains(pat) {
                return 0.4;
            }
        }
        1.0
    }
}

/// Largest code file the indexer reads; bigger files are skipped and reported by `index_status`.
pub const DEFAULT_MAX_CODE_FILE_BYTES: u64 = 1024 * 1024;

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse().ok()
}

/// Which MCP tools `tools/list` exposes and `tools/call` accepts. Profiles nest:
/// `Core` (navigation) is inside `Edit` (plus atomic symbol edits), which is inside `Full`
/// (plus graph, log, index, mason, Emacs and render tools).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ToolProfile {
    #[default]
    Core,
    Edit,
    Full,
}

impl ToolProfile {
    pub const ENV_VAR: &'static str = "SCHEHERAZADE_TOOL_PROFILE";

    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "core" => Ok(Self::Core),
            "edit" => Ok(Self::Edit),
            "full" => Ok(Self::Full),
            other => Err(format!(
                "{}='{other}' is not a profile; use core|edit|full",
                Self::ENV_VAR
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Edit => "edit",
            Self::Full => "full",
        }
    }

    /// True when a tool that needs `required` is available under `self`.
    pub fn includes(self, required: ToolProfile) -> bool {
        self >= required
    }

    /// Unset or empty selects `Core`. An invalid value also selects `Core`, but says so on stderr
    /// because stdout carries the MCP stream.
    pub fn from_env() -> Self {
        match std::env::var(Self::ENV_VAR) {
            Ok(v) if !v.trim().is_empty() => Self::parse(&v).unwrap_or_else(|e| {
                eprintln!("scheherazade: {e}; falling back to core");
                Self::Core
            }),
            _ => Self::Core,
        }
    }
}

pub fn default_mason_root() -> PathBuf {
    if let Ok(env_dir) = std::env::var("SCHEHERAZADE_MASON_DIR")
        && !env_dir.trim().is_empty()
    {
        return PathBuf::from(env_dir);
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("nvim").join("mason");
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".local").join("share").join("nvim").join("mason");
    }
    PathBuf::from(".local/share/nvim/mason")
}

pub fn compute_blake3(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub fn compute_rev(bytes: &[u8]) -> String {
    let full = compute_blake3(bytes);
    full[..16].to_string()
}

pub fn estimate_tokens(text: &str) -> i64 {
    ((text.len() as f64) / 4.0).ceil() as i64
}

/// Resolve a relative path strictly inside `project_root`, blocking `..` or absolute path escapes.
pub fn safe_resolve_path(project_root: &Path, rel_path: &str) -> Result<PathBuf> {
    use std::path::Component;
    if rel_path.trim().is_empty() {
        return Err(SchError::Other("file_path must not be empty".into()));
    }
    let rel = Path::new(rel_path);
    if rel.is_absolute() {
        return Err(SchError::Other(format!(
            "absolute path not allowed: {rel_path}"
        )));
    }
    let mut normalized = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(c) => normalized.push(c),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(SchError::Other(format!(
                    "path traversal rejected: {rel_path}"
                )));
            }
        }
    }
    let joined = project_root.join(&normalized);
    if let (Ok(canon_root), Ok(canon_target)) = (project_root.canonicalize(), joined.canonicalize())
        && !canon_target.starts_with(&canon_root)
    {
        return Err(SchError::Other(format!(
            "symlink escapes project root: {rel_path}"
        )));
    }
    Ok(joined)
}

pub fn stat_file(path: &Path) -> Result<FileStat> {
    let meta = fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(FileStat {
            size: meta.size(),
            mtime_ns: meta.mtime() * 1_000_000_000 + meta.mtime_nsec(),
            ctime_ns: meta.ctime() * 1_000_000_000 + meta.ctime_nsec(),
            inode: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        Ok(FileStat {
            size: meta.len(),
            mtime_ns,
            ctime_ns: mtime_ns,
            inode: 0,
        })
    }
}

/// An advisory lock held until dropped.
///
/// Dropping unlocks explicitly instead of relying on the close: a thread that spawns a process
/// while the lock is held gives the child a copy of the descriptor until its `exec`, and
/// `flock` stays held while any copy is open, so a lock merely closed can still look taken
/// for as long as the child takes to reach `exec`.
#[derive(Debug)]
pub struct NamedLock(fs::File);

impl Drop for NamedLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn open_named_lock(namespace: &str, key_path: &Path) -> Result<fs::File> {
    let canon = key_path
        .canonicalize()
        .unwrap_or_else(|_| key_path.to_path_buf());
    let lock_path = match namespace {
        "sync" => {
            // The DB may not exist on the first sync. Its sibling is shared across
            // processes even when they have private TMPDIRs.
            if let Some(parent) = canon.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut path = canon.into_os_string();
            path.push(".sync.lock");
            PathBuf::from(path)
        }
        #[cfg(unix)]
        "edit" => {
            // A file lock would follow the old inode across rename. Lock the stable
            // parent only for publication, without leaving per-file lock artifacts.
            let parent = canon
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            return Ok(fs::File::open(parent)?);
        }
        #[cfg(not(unix))]
        "edit" => {
            // Directory descriptors cannot be locked on Windows. Bound the number
            // of persistent locks per user and keep them out of the source tree.
            let dir = dirs::data_local_dir()
                .ok_or_else(|| SchError::Other("no local data directory for edit locks".into()))?
                .join("scheherazade")
                .join("locks");
            fs::create_dir_all(&dir)?;
            let hash = compute_rev(canon.to_string_lossy().as_bytes());
            dir.join(format!("edit-{}.lock", &hash[..2]))
        }
        _ => {
            let hash = compute_rev(canon.to_string_lossy().as_bytes());
            std::env::temp_dir().join(format!("sch-{namespace}-{hash}.lock"))
        }
    };
    Ok(fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)?)
}

/// Acquire a persistent advisory exclusive lock for serializing cooperating writers.
pub fn acquire_named_lock(namespace: &str, key_path: &Path) -> Result<NamedLock> {
    let lock_file = open_named_lock(namespace, key_path)?;
    lock_file.lock()?;
    Ok(NamedLock(lock_file))
}

/// Return immediately when another writer holds this lock.
pub fn try_acquire_named_lock(namespace: &str, key_path: &Path) -> Result<Option<NamedLock>> {
    let lock_file = open_named_lock(namespace, key_path)?;
    match lock_file.try_lock() {
        Ok(()) => Ok(Some(NamedLock(lock_file))),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn check_revision(path: &Path, expected_rev: &str) -> Result<()> {
    let actual = compute_rev(&fs::read(path)?);
    if actual != expected_rev {
        return Err(SchError::RevConflict {
            path: path.display().to_string(),
            expected: expected_rev.to_string(),
            actual,
        });
    }
    Ok(())
}

fn publish_if_current(path: &Path, expected_rev: &str, staged: &Path) -> Result<()> {
    let _lock = acquire_named_lock("edit", path)?;
    fs::set_permissions(staged, fs::metadata(path)?.permissions())?;
    // An outside editor may have saved while we were preparing the replacement.
    check_revision(path, expected_rev)?;
    fs::rename(staged, path)?;
    Ok(())
}

pub fn apply_atomic_edit(path: &Path, expected_rev: &str, new_content: &str) -> Result<String> {
    use std::io::Write;
    check_revision(path, expected_rev)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_path = parent.join(format!(".sch-tmp-{}", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut staged = options.open(&tmp_path)?;
    let result = staged.write_all(new_content.as_bytes());
    drop(staged);
    if let Err(err) = result
        .map_err(SchError::from)
        .and_then(|_| publish_if_current(path, expected_rev, &tmp_path))
    {
        if let Err(cleanup) = fs::remove_file(&tmp_path)
            && cleanup.kind() != std::io::ErrorKind::NotFound
        {
            return Err(SchError::Other(format!(
                "{err}; could not remove {}: {cleanup}",
                tmp_path.display()
            )));
        }
        return Err(err);
    }
    Ok(compute_rev(new_content.as_bytes()))
}

pub fn detect_language(path: &Path) -> (FileKind, String) {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match file_name.as_str() {
        "dockerfile" | "containerfile" => return (FileKind::Config, "dockerfile".into()),
        "makefile" | "gnumakefile" => return (FileKind::Config, "make".into()),
        "cmakelists.txt" => return (FileKind::Config, "cmake".into()),
        "go.mod" => return (FileKind::Config, "gomod".into()),
        "go.work" => return (FileKind::Config, "gowork".into()),
        "commit_editmsg" => return (FileKind::Doc, "gitcommit".into()),
        _ => {}
    }
    if file_name.starts_with("dockerfile.") {
        return (FileKind::Config, "dockerfile".into());
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => (FileKind::Code, "rust".into()),
        "py" | "pyi" => (FileKind::Code, "python".into()),
        "ts" | "mts" | "cts" => (FileKind::Code, "typescript".into()),
        "tsx" => (FileKind::Code, "tsx".into()),
        "js" | "mjs" | "cjs" => (FileKind::Code, "javascript".into()),
        "jsx" => (FileKind::Code, "jsx".into()),
        "go" => (FileKind::Code, "go".into()),
        "el" => (FileKind::Code, "elisp".into()),
        "c" | "h" => (FileKind::Code, "c".into()),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => (FileKind::Code, "cpp".into()),
        "cs" => (FileKind::Code, "c-sharp".into()),
        "rb" | "rake" | "gemspec" => (FileKind::Code, "ruby".into()),
        "java" => (FileKind::Code, "java".into()),
        "kt" | "kts" => (FileKind::Code, "kotlin".into()),
        "scala" | "sc" => (FileKind::Code, "scala".into()),
        "swift" => (FileKind::Code, "swift".into()),
        "ex" | "exs" => (FileKind::Code, "elixir".into()),
        "heex" => (FileKind::Code, "heex".into()),
        "erl" | "hrl" => (FileKind::Code, "erlang".into()),
        "zig" => (FileKind::Code, "zig".into()),
        "lua" => (FileKind::Code, "lua".into()),
        "php" => (FileKind::Code, "php".into()),
        "dart" => (FileKind::Code, "dart".into()),
        "hs" => (FileKind::Code, "haskell".into()),
        "clj" | "cljs" | "cljc" | "edn" => (FileKind::Code, "clojure".into()),
        "lisp" | "lsp" | "cl" | "asd" => (FileKind::Code, "commonlisp".into()),
        "scm" | "ss" | "rkt" => (FileKind::Code, "scheme".into()),
        "ml" => (FileKind::Code, "ocaml".into()),
        "mli" => (FileKind::Code, "ocaml-interface".into()),
        "nix" => (FileKind::Config, "nix".into()),
        "nu" => (FileKind::Code, "nu".into()),
        "pl" | "pm" => (FileKind::Code, "perl".into()),
        "r" => (FileKind::Code, "r".into()),
        "jl" => (FileKind::Code, "julia".into()),
        "sql" => (FileKind::Code, "sql".into()),
        "proto" => (FileKind::Code, "proto".into()),
        "sol" => (FileKind::Code, "solidity".into()),
        "graphql" | "gql" => (FileKind::Code, "graphql".into()),
        "tf" | "tfvars" | "hcl" => (FileKind::Config, "hcl".into()),
        "vue" => (FileKind::Code, "vue".into()),
        "svelte" => (FileKind::Code, "svelte".into()),
        "html" | "htm" => (FileKind::Code, "html".into()),
        "css" => (FileKind::Code, "css".into()),
        "scss" => (FileKind::Code, "scss".into()),
        "sh" | "bash" | "zsh" => (FileKind::Code, "bash".into()),
        "awk" => (FileKind::Code, "awk".into()),
        "cmake" => (FileKind::Config, "cmake".into()),
        "mk" => (FileKind::Config, "make".into()),
        "glsl" | "vert" | "frag" | "comp" => (FileKind::Code, "glsl".into()),
        "wgsl" => (FileKind::Code, "wgsl".into()),
        "v" | "sv" | "svh" => (FileKind::Code, "verilog".into()),
        "vhd" | "vhdl" => (FileKind::Code, "vhdl".into()),
        "wat" => (FileKind::Code, "wat".into()),
        "wast" => (FileKind::Code, "wast".into()),
        "tsp" => (FileKind::Code, "typespec".into()),
        "typ" => (FileKind::Doc, "typst".into()),
        "tex" | "sty" | "cls" => (FileKind::Doc, "latex".into()),
        "bib" => (FileKind::Doc, "bibtex".into()),
        "cob" | "cbl" => (FileKind::Code, "cobol".into()),
        "janet" => (FileKind::Code, "janet-simple".into()),
        "md" | "markdown" => (FileKind::Doc, "markdown".into()),
        "org" => (FileKind::Doc, "org".into()),
        "pdf" => (FileKind::Doc, "pdf".into()),
        "docx" => (FileKind::Doc, "docx".into()),
        "pptx" => (FileKind::Doc, "pptx".into()),
        "xlsx" => (FileKind::Doc, "xlsx".into()),
        "hwpx" => (FileKind::Doc, "hwpx".into()),
        "hwp" => (FileKind::Doc, "hwp".into()),
        "toml" | "yaml" | "yml" | "json" | "ini" => (
            FileKind::Config,
            if ext == "yml" { "yaml".into() } else { ext },
        ),
        _ => (FileKind::Code, "text".into()),
    }
}

/// Compact repetitive build/test logs and pin the first project-owned `file:line` fault frame to Line 1.
pub fn slim_log(raw: &str, max_lines: usize) -> String {
    let fault_re = Regex::new(
        r"(?i)(error(\[E\d+\])?:|FAILED|panicked at|Traceback|Exception|-->\s*[^\s]+:\d+|\b[\w./-]+\.(rs|py|ts|tsx|js|go|el|c|cpp):\d+)",
    )
    .expect("valid fault regex");
    let noise_re = Regex::new(
        r"(?i)^\s*(Compiling |Downloading |Checking |Finished |Running |test .+ \.\.\. ok|PASS |\s*\.\.\.\s*$)",
    )
    .expect("valid noise regex");

    let mut primary_fault: Option<String> = None;
    let mut kept = Vec::new();
    let mut seen = HashSet::new();
    let mut folded_count = 0usize;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if primary_fault.is_none() && fault_re.is_match(line) {
            primary_fault = Some(line.to_string());
        }
        if noise_re.is_match(line) {
            folded_count += 1;
            continue;
        }
        if !seen.insert(trimmed.to_string()) {
            folded_count += 1;
            continue;
        }
        kept.push(line.to_string());
    }

    let mut out = Vec::new();
    if let Some(ref fault) = primary_fault {
        out.push(format!("[PRIMARY FAULT] {fault}"));
    }
    for line in kept.into_iter().take(max_lines.saturating_sub(2)) {
        if primary_fault.as_deref() == Some(line.as_str()) {
            continue;
        }
        out.push(line);
    }
    if folded_count > 0 {
        out.push(format!(
            "[slim_log: folded {folded_count} repetitive/progress lines]"
        ));
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_profile_parses_known_names_and_rejects_the_rest() {
        assert_eq!(ToolProfile::parse("core"), Ok(ToolProfile::Core));
        assert_eq!(ToolProfile::parse(" Edit "), Ok(ToolProfile::Edit));
        assert_eq!(ToolProfile::parse("FULL"), Ok(ToolProfile::Full));
        let err = ToolProfile::parse("everything").unwrap_err();
        assert!(err.contains("SCHEHERAZADE_TOOL_PROFILE") && err.contains("core|edit|full"));
    }

    #[test]
    fn tool_profiles_nest_core_inside_edit_inside_full() {
        assert!(ToolProfile::Full.includes(ToolProfile::Edit));
        assert!(ToolProfile::Edit.includes(ToolProfile::Core));
        assert!(!ToolProfile::Core.includes(ToolProfile::Edit));
        assert!(!ToolProfile::Edit.includes(ToolProfile::Full));
        assert_eq!(ToolProfile::default(), ToolProfile::Core);
    }

    #[test]
    fn save_during_staging_is_not_overwritten() {
        // allium:ConcurrentReadsAndWrites
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lib.rs");
        let staged = dir.path().join("staged");
        fs::write(&file, "original").unwrap();
        let rev = compute_rev(&fs::read(&file).unwrap());
        fs::write(&staged, "machine proposal").unwrap();
        fs::write(&file, "outside editor").unwrap();
        assert!(matches!(
            publish_if_current(&file, &rev, &staged),
            Err(SchError::RevConflict { .. })
        ));
        assert_eq!(fs::read_to_string(&file).unwrap(), "outside editor");
    }

    #[test]
    fn rev_is_deterministic_and_atomic_edit_enforces_lock() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.rs");
        fs::write(&file, "fn main() {}\n").unwrap();

        let rev1 = compute_rev(b"fn main() {}\n");
        let err = apply_atomic_edit(
            &file,
            "deadbeef00000000",
            "fn main() { println!(\"hi\"); }\n",
        );
        assert!(matches!(err, Err(SchError::RevConflict { .. })));

        let rev2 = apply_atomic_edit(&file, &rev1, "fn main() { println!(\"hi\"); }\n").unwrap();
        assert_ne!(rev1, rev2);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "fn main() { println!(\"hi\"); }\n"
        );
    }

    #[test]
    fn slim_log_pins_fault_to_line_one_and_folds_noise() {
        let raw = "\
   Compiling a v0.1.0
   Compiling b v0.1.0
   Compiling c v0.1.0
test foo ... ok
test bar ... ok
error[E0425]: cannot find value `x` in this scope
  --> src/lib.rs:42:5
  --> src/lib.rs:42:5
";
        let slim = slim_log(raw, 20);
        let first = slim.lines().next().unwrap();
        assert!(first.starts_with("[PRIMARY FAULT] error[E0425]"));
        assert!(slim.contains("folded 6 repetitive/progress lines"));
    }

    #[test]
    fn detects_extended_languages_and_special_filenames() {
        assert_eq!(detect_language(Path::new("Dockerfile")).1, "dockerfile");
        assert_eq!(detect_language(Path::new("Makefile")).1, "make");
        assert_eq!(detect_language(Path::new("CMakeLists.txt")).1, "cmake");
        assert_eq!(detect_language(Path::new("go.mod")).1, "gomod");
        assert_eq!(detect_language(Path::new("App.kt")).1, "kotlin");
        assert_eq!(detect_language(Path::new("Program.cs")).1, "c-sharp");
        assert_eq!(detect_language(Path::new("server.ex")).1, "elixir");
        assert_eq!(detect_language(Path::new("main.zig")).1, "zig");
        assert_eq!(detect_language(Path::new("Main.scala")).1, "scala");
        assert_eq!(detect_language(Path::new("init.lua")).1, "lua");
        assert_eq!(detect_language(Path::new("flake.nix")).1, "nix");
        assert_eq!(detect_language(Path::new("deploy.sh")).1, "bash");
        assert_eq!(detect_language(Path::new("ci.yml")).1, "yaml");
    }

    #[test]
    fn resolve_data_dir_name_accepts_single_segment_and_rejects_traversal() {
        assert_eq!(resolve_data_dir_name(None), ".scheherazade");
        assert_eq!(resolve_data_dir_name(Some("")), ".scheherazade");
        assert_eq!(resolve_data_dir_name(Some("..")), ".scheherazade");
        assert_eq!(resolve_data_dir_name(Some(".")), ".scheherazade");
        assert_eq!(resolve_data_dir_name(Some("a/b")), ".scheherazade");
        assert_eq!(resolve_data_dir_name(Some("a\\b")), ".scheherazade");
        assert_eq!(resolve_data_dir_name(Some("C:foo")), ".scheherazade");
        assert_eq!(resolve_data_dir_name(Some("sch_data")), ".scheherazade");
        assert_eq!(
            resolve_data_dir_name(Some(".scheherazade-")),
            ".scheherazade"
        );
        assert_eq!(
            resolve_data_dir_name(Some(".scheherazade-a:b")),
            ".scheherazade"
        );
        assert_eq!(
            resolve_data_dir_name(Some(".scheherazade-wsl")),
            ".scheherazade-wsl"
        );
    }
}
