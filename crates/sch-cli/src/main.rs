mod admission;
mod census;
mod coverage_cmd;
#[cfg(test)]
mod edge_types_e2e;
mod explore_cmd;
mod indexer;
mod mcp;
#[cfg(test)]
mod routes_e2e;
mod scan;
mod scip;
mod text;
mod tools;
mod treesit;
mod watcher;
mod workspace;
mod workspace_cmd;
#[cfg(test)]
mod workspace_e2e;
#[cfg(test)]
mod xlang_e2e;
#[cfg(test)]
mod xlink_e2e;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use sch_core::{Config, slim_log};
use sch_emacs::{EmacsBridge, default_socket_path, start_ondemand_http_dashboard};
use sch_graph::GraphEngine;
use sch_mason::MasonManager;
use sch_store::Store;
use serde_json::json;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "scheherazade",
    version,
    about = "Scheherazade: code navigation, document search and MCP for any editor"
)]
struct Cli {
    /// Explicit project root (otherwise discover the nearest project marker)
    #[arg(long, global = true)]
    project: Option<PathBuf>,

    /// Explicitly opt into indexing a private directory or temporary worktree
    #[arg(long, global = true, requires = "project")]
    allow_private_root: bool,

    /// Output JSON (for CLI-JSON parity with MCP tools)
    #[arg(long, global = true)]
    json: bool,

    /// Enable Emacs IPC and editor integration in the MCP server or dashboard
    #[arg(long, global = true)]
    emacs: bool,

    /// Compatibility flag for clients that explicitly disabled Emacs
    #[arg(long, global = true, hide = true, conflicts_with = "emacs")]
    no_emacs: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the MCP stdio server
    Mcp {
        /// Enable host-overlapping basic tools (read_file)
        #[arg(long)]
        enable_basic_tools: bool,
    },
    /// Print what the MCP `explore` tool returns for a query (exit 3: no index and --no-index, 4: no match)
    Explore {
        /// Symbol name, file path or phrase
        query: String,
        /// Character budget of the answer (MCP `budget_chars`)
        #[arg(long)]
        budget_chars: Option<u64>,
        /// Exit 3 instead of building an index when the project has none
        #[arg(long)]
        no_index: bool,
    },
    /// Print a compact marker-fenced agent guidance snippet for AGENTS.md / CLAUDE.md
    Hint,
    /// Inspect repository composition (code/test/fixture/generated, languages, SCIP hints) before indexing
    Census,
    /// Build or incrementally synchronize the SQLite code & document index
    Index {
        /// Apply deletions even when they would remove more than half of the indexed files
        #[arg(long)]
        allow_mass_delete: bool,
        /// Overlay compiler-exact edges from one or more .scip files or directories
        #[arg(long = "scip")]
        scip: Vec<PathBuf>,
        /// Allow a non-SCIP index run to overwrite an index that previously had SCIP coverage
        #[arg(long)]
        no_scip_guard: bool,
    },
    /// Query indexed symbols, documents, or graph analytics
    Query {
        #[command(subcommand)]
        kind: QueryKind,
    },
    /// Manage shared ~/.local/share/nvim/mason LSP installations
    Mason {
        #[command(subcommand)]
        action: MasonAction,
    },
    /// Export a portable interactive HTML graph without starting a server
    Visualize {
        /// New HTML file; an existing file will not be overwritten
        #[arg(short, long, default_value = "graph.html")]
        output: PathBuf,
    },
    /// Start the on-demand interactive HTML/JS dashboard on 127.0.0.1:0
    Dashboard,
    /// Compact stdin build/test log and pin the primary fault to Line 1
    SlimLog {
        #[arg(long, default_value_t = 40)]
        max_lines: usize,
    },
    /// Inspect or prune old reviews and excess session and telemetry records
    Prune {
        /// Report space usage and eligible counts without deleting or vacuuming
        #[arg(long)]
        dry_run: bool,
        /// Retain completed reviews for this many days; pending reviews are kept
        #[arg(long, default_value_t = 7, value_parser = clap::value_parser!(i64).range(1..))]
        retention_days: i64,
        #[arg(long, default_value_t = 5000, value_parser = clap::value_parser!(i64).range(1..))]
        max_telemetry: i64,
        #[arg(long)]
        full_vacuum: bool,
    },
    /// Run a unified LSP gateway / multi-backend multiplexer (stdio by default, or --port for TCP)
    LspGateway {
        /// Auto-resolve default Mason LSP backend for this language (e.g. rust, python, typescript)
        #[arg(long)]
        lang: Option<String>,
        /// Explicit backend spec: `name=program [arg1 arg2...]` (repeatable)
        #[arg(long = "backend")]
        backends: Vec<String>,
        /// Lossless JSON backend spec: `["name","program","arg1",...]` (repeatable)
        #[arg(long = "backend-json")]
        backends_json: Vec<String>,
        /// Method routing rule: `method=backend1,backend2` (repeatable)
        #[arg(long = "route")]
        routes: Vec<String>,
        /// Listen on 127.0.0.1:<port> (0 for ephemeral) instead of stdio
        #[arg(long)]
        port: Option<u16>,
        /// Disable automatic SQLite index sync on textDocument/didSave
        #[arg(long)]
        no_index_on_save: bool,
    },
    /// Per-test coverage: collect which tests ran which functions, and list the tests a change needs
    Coverage {
        #[command(subcommand)]
        action: coverage_cmd::CoverageAction,
    },
    /// Choose which directories a project's workspace.json may link to (user-level allowlist)
    Workspace {
        #[command(subcommand)]
        action: workspace_cmd::WorkspaceAction,
    },
    /// Manage Emacs Tree-sitter grammar shared libraries (`libtree-sitter-*.{dylib,so,dll}`)
    Treesit {
        #[command(subcommand)]
        action: TreesitAction,
    },
}

#[derive(Subcommand)]
enum QueryKind {
    Status,
    Symbol {
        query: String,
        #[arg(long)]
        exact: bool,
        #[arg(long)]
        regex: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Docs {
        query: String,
    },
    GodNodes {
        #[arg(long, default_value_t = 15)]
        limit: usize,
    },
    Cycles,
    Impact {
        /// Symbol name or relative file path
        target: String,
        #[arg(long, default_value_t = 3)]
        depth: usize,
    },
    /// Direct 1-hop callers/references for a symbol (used by Emacs xref-backend-references)
    References {
        symbol: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    SocketPath,
}

#[derive(Subcommand)]
enum TreesitAction {
    /// List installed grammars and built-in catalog
    Status {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Ensure one or more Tree-sitter grammars are compiled and installed
    Ensure {
        langs: Vec<String>,
        /// Install all built-in catalog grammars
        #[arg(long)]
        all: bool,
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        force: bool,
        /// Override upstream git repository URL (requires exactly one language)
        #[arg(long)]
        repo: Option<String>,
        /// Override git branch, tag, or commit SHA (requires exactly one language)
        #[arg(long)]
        rev: Option<String>,
        /// Override relative path to parser.c directory inside repo (default: src)
        #[arg(long)]
        subdir: Option<String>,
    },
    /// Remove an installed Tree-sitter grammar library
    Remove {
        lang: String,
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum MasonAction {
    Status,
    Sync,
    /// Ensure one or more Mason packages are installed (skips if already installed)
    Ensure {
        #[arg(required = true)]
        packages: Vec<String>,
    },
    /// Uninstall a Mason package and remove its bin symlinks
    Uninstall {
        package: String,
    },
    /// Refresh registry and upgrade a Mason package to latest
    Upgrade {
        package: String,
    },
    /// Show installer toolchains (npm, python3, go, cargo) and which default language servers are installable now
    Doctor,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let explicit = cli.project.is_some();
    let mut project_root = match cli.project {
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    if !matches!(
        cli.command,
        Commands::Hint
            | Commands::SlimLog { .. }
            | Commands::Mason { .. }
            | Commands::Treesit { .. }
            | Commands::Workspace { .. }
            | Commands::LspGateway {
                no_index_on_save: true,
                ..
            }
            | Commands::Query {
                kind: QueryKind::SocketPath
            }
    ) {
        project_root = admission::resolve(&project_root, explicit, cli.allow_private_root)?;
    }
    let mut config = Config::for_project(&project_root);
    config.emacs_enabled =
        cli.emacs && !std::env::var("SCHEHERAZADE_NO_EMACS").is_ok_and(|v| v == "1");

    match cli.command {
        Commands::Coverage { action } => {
            let code = coverage_cmd::run(&config, action, cli.json)?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Commands::Workspace { action } => {
            let code = workspace_cmd::run(&config, action, cli.json)?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Commands::Explore {
            query,
            budget_chars,
            no_index,
        } => {
            let code = explore_cmd::run(config, &query, budget_chars, no_index).await?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Commands::Hint => {
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "hint": tools::SUBAGENT_HINT
                    }))?
                );
            } else {
                println!("{}", tools::SUBAGENT_HINT);
            }
        }
        Commands::Census => {
            let report = census::run_census(&config.project_root, &config.db_path);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.render_text());
            }
        }
        Commands::Mcp { enable_basic_tools } => {
            config.enable_basic_tools = enable_basic_tools;
            let _watch = watcher::spawn(&config, watcher::WatchOptions::from_env());
            let srv = mcp::McpServer::new(config).await?;
            srv.serve_stdio().await?;
        }
        Commands::Index {
            allow_mass_delete,
            scip,
            no_scip_guard,
        } => {
            let Some(lock) = sch_core::try_acquire_named_lock("sync", &config.db_path)? else {
                // A writer might still be creating the schema. Never open for writing or
                // wait for it just to report optional stats alongside the busy marker.
                let stats = if config.db_path.exists() {
                    Store::open_readonly(&config.db_path)
                        .and_then(|store| {
                            store.connection().busy_timeout(std::time::Duration::ZERO)?;
                            store.with_read_snapshot(Store::get_stats)
                        })
                        .map(|(stats, _)| stats)
                        .map_err(|e| tracing::warn!("index busy; stats unavailable: {e:#}"))
                        .ok()
                } else {
                    None
                };
                let out = json!({"freshness": indexer::sync_busy(), "stats": stats});
                println!("{}", serde_json::to_string_pretty(&out)?);
                return Ok(());
            };
            report_rebuild_progress_on_stderr();
            let mut store = Store::open(&config.db_path)?;
            let drop_scip = scip::check_scip_guard(&store, &scip, no_scip_guard)?;
            let freshness =
                indexer::sync_index_locked(&config, &mut store, allow_mass_delete, &lock)?;
            let mut scip_stats = None;
            if !freshness.stale {
                if drop_scip {
                    scip::drop_scip_and_rebuild(&mut store)?;
                }
                if !scip.is_empty() {
                    scip_stats = Some(scip::apply_scip_overlay(&mut store, &scip)?);
                }
            }
            let stats = store.get_stats()?;
            if !freshness.stale {
                store.wal_heal()?;
            }
            drop(lock);
            let out = if let Some(scip_overlay) = scip_stats {
                json!({ "freshness": freshness, "stats": stats, "scip": scip_overlay })
            } else {
                json!({ "freshness": freshness, "stats": stats })
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Commands::Query { kind } => {
            if matches!(kind, QueryKind::SocketPath) {
                let sock = default_socket_path(&config.project_root);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "socket_path": sock.display().to_string()
                    }))?
                );
                return Ok(());
            }
            // Lock-free fast path: if DB exists and is fresh within TTL (or another process is indexing),
            // serve directly from a read-only WAL snapshot with ZERO write locks and ZERO filesystem walk.
            let (store, freshness) = if config.db_path.exists() {
                if let Ok(ro) = Store::open_readonly(&config.db_path)
                    && indexer::is_index_fresh_within_ttl(&ro)
                {
                    (
                        ro,
                        sch_core::FreshnessEnvelope {
                            stale: false,
                            stale_files: Vec::new(),
                            ..Default::default()
                        },
                    )
                } else if sch_core::try_acquire_named_lock("sync", &config.db_path)?.is_none() {
                    (
                        Store::open_readonly(&config.db_path)?,
                        sch_core::FreshnessEnvelope {
                            stale: true,
                            stale_files: vec!["<indexing_in_progress>".to_string()],
                            ..Default::default()
                        },
                    )
                } else {
                    let mut s = Store::open(&config.db_path)?;
                    let f = indexer::sync_index(&config, &mut s)?;
                    (s, f)
                }
            } else {
                let mut s = Store::open(&config.db_path)?;
                let f = indexer::sync_index(&config, &mut s)?;
                (s, f)
            };
            let out = match kind {
                QueryKind::Status => {
                    let ((stats, savings), snap_stale) =
                        store.with_read_snapshot(|s| Ok((s.get_stats()?, s.get_savings()?)))?;
                    let mut f = freshness;
                    if snap_stale {
                        f.stale = true;
                        if !f.stale_files.iter().any(|s| s == "<indexing_in_progress>") {
                            f.stale_files.push("<indexing_in_progress>".to_string());
                        }
                    }
                    json!({ "freshness": f, "stats": stats, "savings": savings })
                }
                QueryKind::Symbol {
                    query,
                    exact,
                    regex,
                    limit,
                } => {
                    let (symbols, snap_stale) = store.with_read_snapshot(|s| {
                        if exact {
                            s.get_symbols_by_exact_name(&query, limit)
                        } else if regex {
                            let re = regex::Regex::new(&query)?;
                            let mut hits: Vec<_> = s
                                .all_symbols()?
                                .into_iter()
                                .filter(|sym| {
                                    re.is_match(&sym.name)
                                        || re.is_match(&sym.fqname)
                                        || re.is_match(&sym.signature)
                                })
                                .take(limit)
                                .collect();
                            hits.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
                            Ok(hits)
                        } else {
                            s.search_symbols(&query, limit)
                        }
                    })?;
                    let mut f = freshness;
                    if snap_stale {
                        f.stale = true;
                        if !f.stale_files.iter().any(|s| s == "<indexing_in_progress>") {
                            f.stale_files.push("<indexing_in_progress>".to_string());
                        }
                    }
                    json!({ "freshness": f, "symbols": symbols })
                }
                QueryKind::Docs { query } => {
                    let (hits, snap_stale) =
                        store.with_read_snapshot(|s| s.search_doc_hits(&query, 20))?;
                    let mut f = freshness;
                    if snap_stale {
                        f.stale = true;
                        if !f.stale_files.iter().any(|s| s == "<indexing_in_progress>") {
                            f.stale_files.push("<indexing_in_progress>".to_string());
                        }
                    }
                    json!({ "freshness": f, "hits": hits })
                }
                QueryKind::GodNodes { limit } => {
                    let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
                    let mut f = freshness;
                    if snap_stale {
                        f.stale = true;
                        if !f.stale_files.iter().any(|s| s == "<indexing_in_progress>") {
                            f.stale_files.push("<indexing_in_progress>".to_string());
                        }
                    }
                    json!({ "freshness": f, "god_nodes": eng.god_nodes(limit) })
                }
                QueryKind::Cycles => {
                    let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
                    let mut f = freshness;
                    if snap_stale {
                        f.stale = true;
                        if !f.stale_files.iter().any(|s| s == "<indexing_in_progress>") {
                            f.stale_files.push("<indexing_in_progress>".to_string());
                        }
                    }
                    json!({ "freshness": f, "cycles": eng.detect_cycles() })
                }
                QueryKind::Impact { target, depth } => {
                    let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
                    let mut f = freshness;
                    if snap_stale {
                        f.stale = true;
                        if !f.stale_files.iter().any(|s| s == "<indexing_in_progress>") {
                            f.stale_files.push("<indexing_in_progress>".to_string());
                        }
                    }
                    // Resolve target symbols from the exact same loaded graph snapshot
                    let file_syms = eng.symbols_in_file(&target);
                    let syms = if !file_syms.is_empty() {
                        file_syms
                    } else {
                        eng.search_symbols_in_snapshot(&target, 20)
                    };
                    let reports: Vec<_> = syms
                        .iter()
                        .filter_map(|s| eng.analyze_impact(s.id, depth))
                        .collect();
                    json!({ "freshness": f, "target": target, "reports": reports })
                }
                QueryKind::References { symbol, limit } => {
                    let (eng, snap_stale) = GraphEngine::from_store_with_stale(&store)?;
                    let mut f = freshness;
                    if snap_stale {
                        f.stale = true;
                        if !f.stale_files.iter().any(|s| s == "<indexing_in_progress>") {
                            f.stale_files.push("<indexing_in_progress>".to_string());
                        }
                    }
                    let targets = eng.exact_symbols_in_snapshot(&symbol);
                    let mut seen = std::collections::HashSet::new();
                    let mut refs = Vec::new();
                    for t in &targets {
                        for caller in eng.callers(t.id, 1) {
                            let key = (
                                caller.file_path.clone(),
                                caller.start_line,
                                caller.name.clone(),
                            );
                            if seen.insert(key) {
                                refs.push(caller);
                                if refs.len() >= limit {
                                    break;
                                }
                            }
                        }
                        if refs.len() >= limit {
                            break;
                        }
                    }
                    json!({ "freshness": f, "symbol": symbol, "references": refs })
                }
                QueryKind::SocketPath => {
                    let sock = default_socket_path(&config.project_root);
                    json!({ "socket_path": sock.display().to_string() })
                }
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Commands::Mason { action } => {
            let mgr = MasonManager::new(config.mason_root.clone());
            let out = match action {
                MasonAction::Status => json!(mgr.status()),
                MasonAction::Sync => {
                    let entries = mgr.sync_registry().await?;
                    json!({ "synced_packages": entries.len(), "cache": mgr.registry_cache_path() })
                }
                MasonAction::Ensure { packages } => {
                    let mut results = Vec::with_capacity(packages.len());
                    for pkg in &packages {
                        let info = mgr.ensure_package(pkg).await?;
                        results.push(info);
                    }
                    json!({ "ensured": results })
                }
                MasonAction::Uninstall { package } => {
                    let removed = mgr.uninstall_package(&package)?;
                    json!({ "package": package, "removed": removed })
                }
                MasonAction::Upgrade { package } => {
                    let info = mgr.upgrade_package(&package).await?;
                    json!({ "upgraded": info })
                }
                MasonAction::Doctor => {
                    println!("{}", mgr.doctor().await.render_table());
                    return Ok(());
                }
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Commands::Visualize { output } => {
            let mut store = Store::open(&config.db_path)?;
            let freshness = indexer::sync_index(&config, &mut store)?;
            let snap = store.load_graph_snapshot_with_meta()?;
            let stale = freshness.stale || snap.is_stale();
            let (nodes, edges) = sch_emacs::dashboard_graph(snap);
            let name = config
                .project_root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("scheherazade");
            let html = sch_render::render_dashboard_html_with_data(name, &nodes, &edges)?;
            let dir = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(std::path::Path::new("."));
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(html.as_bytes())?;
            file.persist_noclobber(&output).with_context(|| {
                format!("cannot create {} without overwriting", output.display())
            })?;
            if cli.json {
                println!(
                    "{}",
                    json!({"path":output, "nodes":nodes.len(), "edges":edges.len(), "stale":stale})
                );
            } else {
                if stale {
                    eprintln!("Warning: the index was not fully up to date during export.");
                }
                println!(
                    "{} ({} nodes, {} edges)",
                    output.display(),
                    nodes.len(),
                    edges.len()
                );
            }
        }
        Commands::Dashboard => {
            let mut store = Store::open(&config.db_path)?;
            let _ = indexer::sync_index(&config, &mut store)?;
            drop(store);
            let sock = default_socket_path(&config.project_root);
            let bridge = Arc::new(EmacsBridge::new(sock).enabled(config.emacs_enabled));
            if let Err(err) = bridge.clone().start_ipc_listener().await {
                tracing::warn!("Emacs IPC unavailable: {err}");
            }
            let proj_name = config
                .project_root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("scheherazade")
                .to_string();
            let addr = start_ondemand_http_dashboard(proj_name, config.db_path, bridge).await?;
            println!("Scheherazade interactive dashboard: http://{addr}");
            println!("Press Ctrl+C to stop.");
            tokio::signal::ctrl_c().await?;
        }
        Commands::SlimLog { max_lines } => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            let res = slim_log(&buf, max_lines);
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "slim_log": res }))?
                );
            } else {
                println!("{res}");
            }
        }
        Commands::Prune {
            dry_run,
            retention_days,
            max_telemetry,
            full_vacuum,
        } => {
            let mut store = if dry_run {
                Store::open_readonly(&config.db_path)?
            } else {
                Store::open(&config.db_path)?
            };
            let before = store.maintenance_status(retention_days, max_telemetry)?;
            let response = if dry_run {
                json!({"dry_run":true,"before":before})
            } else {
                let report = store.prune_and_vacuum(retention_days, max_telemetry, full_vacuum)?;
                let after = store.maintenance_status(retention_days, max_telemetry)?;
                json!({"dry_run":false,"before":before,"maintenance":report,"after":after,"stats":store.get_stats()?})
            };
            println!("{}", serde_json::to_string_pretty(&response)?);
        }
        Commands::LspGateway {
            lang,
            backends,
            backends_json,
            routes,
            port,
            no_index_on_save,
        } => {
            let mgr = MasonManager::new(config.mason_root.clone());
            let mut specs: Vec<sch_lsp::gateway::BackendSpec> = Vec::new();
            for raw_json in &backends_json {
                let arr: Vec<String> = serde_json::from_str(raw_json).map_err(|e| {
                    anyhow::anyhow!(
                        "invalid --backend-json '{raw_json}': expected JSON string array [name, program, args...]: {e}"
                    )
                })?;
                if arr.len() < 2 {
                    anyhow::bail!(
                        "invalid --backend-json '{raw_json}': need at least [name, program]"
                    );
                }
                let program = mgr
                    .find_existing_binary(&arr[1])
                    .unwrap_or_else(|| PathBuf::from(&arr[1]));
                specs.push(sch_lsp::gateway::BackendSpec {
                    name: arr[0].clone(),
                    program,
                    args: arr[2..].to_vec(),
                });
            }
            for raw in &backends {
                let (name, cmd_str) = raw.split_once('=').ok_or_else(|| {
                    anyhow::anyhow!("invalid --backend '{raw}': expected `name=program [args...]`")
                })?;
                let mut parts = cmd_str.split_whitespace();
                let prog_raw = parts
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("empty command in --backend '{raw}'"))?;
                let program = mgr
                    .find_existing_binary(prog_raw)
                    .unwrap_or_else(|| PathBuf::from(prog_raw));
                let args: Vec<String> = parts.map(str::to_string).collect();
                specs.push(sch_lsp::gateway::BackendSpec {
                    name: name.trim().to_string(),
                    program,
                    args,
                });
            }
            if specs.is_empty()
                && let Some(lang_name) = lang.as_deref()
            {
                let bin = mgr.resolve_or_install_for_lang(lang_name).await?;
                let args = sch_lsp::lsp_stdio_args(&bin)
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect();
                specs.push(sch_lsp::gateway::BackendSpec {
                    name: lang_name.to_string(),
                    program: bin,
                    args,
                });
            }
            if specs.is_empty() {
                anyhow::bail!(
                    "lsp-gateway requires --lang <lang> or at least one --backend / --backend-json"
                );
            }

            let mut method_routes: std::collections::HashMap<String, Vec<String>> =
                std::collections::HashMap::new();
            for raw in &routes {
                let (method, targets) = raw.split_once('=').ok_or_else(|| {
                    anyhow::anyhow!("invalid --route '{raw}': expected `method=b1,b2`")
                })?;
                let list: Vec<String> = targets
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                method_routes.insert(method.trim().to_string(), list);
            }

            // Coalesced single-worker on-save sync (P2-09: never spawns unbounded threads on rapid saves)
            let on_save: Option<sch_lsp::gateway::OnSaveCallback> = if no_index_on_save {
                None
            } else {
                let notify = Arc::new(tokio::sync::Notify::new());
                let notify_worker = Arc::clone(&notify);
                let cfg_clone = config.clone();
                tokio::spawn(async move {
                    loop {
                        notify_worker.notified().await;
                        let cfg_run = cfg_clone.clone();
                        let res = tokio::task::spawn_blocking(move || {
                            let mut store = Store::open(&cfg_run.db_path)?;
                            indexer::sync_index_force(&cfg_run, &mut store)
                        })
                        .await;
                        match res {
                            Ok(Ok(_)) => {}
                            Ok(Err(err)) => {
                                tracing::warn!(error = %err, "lsp-gateway on-save index sync failed");
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "lsp-gateway on-save worker join error");
                            }
                        }
                    }
                });
                Some(Arc::new(move |_saved_path| {
                    notify.notify_one();
                }))
            };

            let gw_cfg = sch_lsp::gateway::GatewayConfig {
                workspace_root: config.project_root.clone(),
                backends: specs,
                method_routes,
                on_save,
            };
            if let Some(p) = port {
                sch_lsp::gateway::run_tcp_gateway(gw_cfg, &format!("127.0.0.1:{p}")).await?;
            } else {
                sch_lsp::gateway::run_stdio_gateway(gw_cfg).await?;
            }
        }
        Commands::Treesit { action } => {
            let out = match action {
                TreesitAction::Status { dir } => {
                    let target_dir = dir.unwrap_or_else(treesit::default_treesit_dir);
                    let installed = treesit::list_installed_grammars(&target_dir)?;
                    json!({
                        "dir": target_dir,
                        "installed": installed,
                        "catalog": treesit::GRAMMAR_CATALOG
                    })
                }
                TreesitAction::Ensure {
                    langs,
                    all,
                    dir,
                    force,
                    repo,
                    rev,
                    subdir,
                } => {
                    let target_dir = dir.unwrap_or_else(treesit::default_treesit_dir);
                    let has_override = repo.is_some() || rev.is_some() || subdir.is_some();
                    if all && has_override {
                        anyhow::bail!("--all cannot be combined with --repo/--rev/--subdir");
                    }
                    if all && !langs.is_empty() {
                        anyhow::bail!("--all cannot be combined with explicit language names");
                    }
                    if !all && langs.is_empty() {
                        anyhow::bail!("specify one or more languages or pass --all");
                    }
                    if has_override && langs.len() != 1 {
                        anyhow::bail!(
                            "--repo/--rev/--subdir requires specifying exactly one language"
                        );
                    }
                    let target_langs: Vec<String> = if all {
                        treesit::GRAMMAR_CATALOG
                            .iter()
                            .map(|s| s.lang.to_string())
                            .collect()
                    } else {
                        langs
                    };
                    let mut results = Vec::with_capacity(target_langs.len());
                    let mut failed = Vec::new();
                    for lang in &target_langs {
                        match treesit::ensure_grammar_with_override(
                            &target_dir,
                            lang,
                            force,
                            repo.as_deref(),
                            rev.as_deref(),
                            subdir.as_deref(),
                        ) {
                            Ok(status) => results.push(status),
                            Err(err) if all => {
                                failed.push(json!({ "lang": lang, "error": err.to_string() }));
                            }
                            Err(err) => return Err(err),
                        }
                    }
                    let summary = json!({
                        "dir": target_dir,
                        "ensured": results,
                        "failed": failed
                    });
                    if !failed.is_empty() {
                        println!("{}", serde_json::to_string_pretty(&summary)?);
                        anyhow::bail!("{} tree-sitter grammar(s) failed to install", failed.len());
                    }
                    summary
                }
                TreesitAction::Remove { lang, dir } => {
                    let target_dir = dir.unwrap_or_else(treesit::default_treesit_dir);
                    let removed = treesit::remove_grammar(&target_dir, &lang)?;
                    json!({ "dir": target_dir, "lang": lang, "removed": removed })
                }
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
    }
    Ok(())
}

/// The one-time rebuild of the document index prints the same status line an MCP client sees, at
/// most every 2 s, unless stderr is a file (a log would fill with them).
fn report_rebuild_progress_on_stderr() {
    let to_file = std::fs::metadata("/dev/stderr").is_ok_and(|m| m.is_file());
    if !to_file {
        sch_store::set_progress_sink(
            std::time::Duration::from_secs(2),
            std::sync::Arc::new(|line| eprintln!("{line}")),
        );
    }
}
