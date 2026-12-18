//! `scheherazade explore <query>`: print the text the MCP `explore` tool returns, for callers
//! that have no MCP session (hooks, scripts). It runs that tool's own code path.
//!
//! Exit codes: 0 answered, 3 no index yet and `--no-index` (a hook must never start a cold
//! index), 4 nothing matched. Any other failure is an error (exit 1).

use crate::mcp::{McpServer, NO_MATCH_PREFIX};
use anyhow::Result;
use sch_core::Config;
use sch_store::Store;
use serde_json::{Value, json};

pub const EXIT_NO_INDEX: i32 = 3;
pub const EXIT_NO_MATCH: i32 = 4;

/// True when the project already has an index with at least one file in it. Read-only: it
/// never creates the database.
fn has_index(config: &Config) -> bool {
    config.db_path.exists()
        && Store::open_readonly(&config.db_path)
            .and_then(|s| s.get_stats())
            .is_ok_and(|stats| stats.files > 0)
}

pub async fn run(
    mut config: Config,
    query: &str,
    budget_chars: Option<u64>,
    no_index: bool,
) -> Result<i32> {
    if no_index && !has_index(&config) {
        eprintln!("scheherazade explore: no index for this project yet (--no-index)");
        return Ok(EXIT_NO_INDEX);
    }
    config.frozen_index = no_index;
    let mut args = json!({ "query": query });
    if let Some(budget) = budget_chars {
        args["budget_chars"] = Value::from(budget);
    }
    let server = McpServer::one_shot(config).await?;
    let text = match server.dispatch_tool("explore", args).await? {
        Value::String(text) => text,
        other => other.to_string(),
    };
    print!("{text}");
    Ok(if is_no_match(&text) { EXIT_NO_MATCH } else { 0 })
}

/// The no-match line is the answer's first line, or its second when a one-line pending banner
/// comes first; an answer with matches opens with its own header instead.
fn is_no_match(text: &str) -> bool {
    text.lines()
        .take(2)
        .any(|line| line.starts_with(NO_MATCH_PREFIX))
}
