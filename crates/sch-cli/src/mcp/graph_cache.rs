//! One graph per long-lived MCP store. Never share change counters between connections.
use super::McpServer;
use anyhow::Result;
use sch_graph::GraphEngine;
use sch_store::Store;
use std::sync::Arc;

struct CachedGraph {
    version: (i64, u64),
    engine: Arc<GraphEngine>,
}

pub(super) struct GraphCache {
    budget: usize,
    current: Option<CachedGraph>,
}

impl GraphCache {
    pub(super) fn new(budget: usize) -> Self {
        Self {
            budget,
            current: None,
        }
    }

    pub(super) fn load(&mut self, store: &Store) -> Result<(Arc<GraphEngine>, bool)> {
        if self.budget == 0 {
            let (engine, stale) = GraphEngine::from_store_with_stale(store)?;
            return Ok((Arc::new(engine), stale));
        }
        let version = store.snapshot_version()?;
        if let Some(cached) = &self.current
            && cached.version == version
        {
            return Ok((Arc::clone(&cached.engine), false));
        }
        // Do not retain the old adjacency lists while rebuilding the new ones.
        self.current = None;
        let (engine, stale) = GraphEngine::from_store_with_stale(store)?;
        let engine = Arc::new(engine);
        if !stale && version == store.snapshot_version()? && engine.estimated_bytes() <= self.budget
        {
            self.current = Some(CachedGraph {
                version,
                engine: Arc::clone(&engine),
            });
        }
        Ok((engine, stale))
    }
}

impl McpServer {
    /// Call only with this server's store locked, after synchronizing the index.
    pub(super) fn graph_snapshot(&self, store: &Store) -> Result<(Arc<GraphEngine>, bool)> {
        self.graph_cache
            .lock()
            .map_err(|_| anyhow::anyhow!("graph cache lock poisoned"))?
            .load(store)
    }
}
