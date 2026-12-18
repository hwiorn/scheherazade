//! Persistent route bindings: one row per `route` symbol with its HTTP method, URL pattern,
//! framework, and the handler symbol it resolved to (or why it did not).

use super::{Store, retry_busy};
use anyhow::Result;
use rusqlite::{TransactionBehavior, params};
use sch_core::routes::{is_http_method, url_matches_template, verb_compatible};
use sch_core::{EdgeKind, FileKind};

use super::StoredEdgeHint;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteStatus {
    Resolved,
    /// The handler could not be pinned to exactly one symbol. Never a guess.
    Unresolved,
}

impl RouteStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::Unresolved => "unresolved",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        if s == "resolved" {
            Self::Resolved
        } else {
            Self::Unresolved
        }
    }
}

/// Row written by the graph rebuild for one route symbol.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteBinding {
    pub symbol_id: i64,
    pub method: String,
    pub path: String,
    pub framework: String,
    pub handler_ref: Option<String>,
    pub handler_symbol_id: Option<i64>,
    pub status: RouteStatus,
    /// Why the handler is unresolved (`None` when resolved).
    pub reason: Option<String>,
}

/// A stored route joined with where it is declared and the handler it binds.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteRecord {
    pub symbol_id: i64,
    pub method: String,
    pub path: String,
    pub framework: String,
    pub file_path: String,
    pub line: u32,
    pub handler_ref: Option<String>,
    pub handler_symbol_id: Option<i64>,
    pub handler_name: Option<String>,
    pub handler_file_path: Option<String>,
    pub handler_line: Option<u32>,
    pub status: RouteStatus,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RouteCounts {
    pub total: i64,
    pub resolved: i64,
}

pub(super) const ROUTES_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS routes (
        symbol_id INTEGER PRIMARY KEY REFERENCES symbols(id) ON DELETE CASCADE,
        method TEXT NOT NULL,
        path TEXT NOT NULL,
        framework TEXT NOT NULL,
        handler_ref TEXT,
        handler_symbol_id INTEGER REFERENCES symbols(id) ON DELETE SET NULL,
        status TEXT NOT NULL,
        reason TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_routes_handler ON routes(handler_symbol_id);
    CREATE INDEX IF NOT EXISTS idx_routes_path ON routes(path);
    PRAGMA user_version = 4;";

const SELECT_ROUTES: &str =
    "SELECT r.symbol_id, r.method, r.path, r.framework, f.path, s.start_line,
        r.handler_ref, r.handler_symbol_id, h.name, hf.path, h.start_line, r.status, r.reason
    FROM routes r
    JOIN symbols s ON s.id = r.symbol_id
    JOIN files f ON f.id = s.file_id
    LEFT JOIN symbols h ON h.id = r.handler_symbol_id
    LEFT JOIN files hf ON hf.id = h.file_id";

fn map_route(r: &rusqlite::Row<'_>) -> rusqlite::Result<RouteRecord> {
    Ok(RouteRecord {
        symbol_id: r.get(0)?,
        method: r.get(1)?,
        path: r.get(2)?,
        framework: r.get(3)?,
        file_path: r.get(4)?,
        line: r.get::<_, i64>(5)? as u32,
        handler_ref: r.get(6)?,
        handler_symbol_id: r.get(7)?,
        handler_name: r.get(8)?,
        handler_file_path: r.get(9)?,
        handler_line: r.get::<_, Option<i64>>(10)?.map(|l| l as u32),
        status: RouteStatus::from_str_lossy(&r.get::<_, String>(11)?),
        reason: r.get(12)?,
    })
}

impl Store {
    /// Edge hints of kind `route` only (handler references emitted by route extraction).
    pub fn route_edge_hints(&self) -> Result<Vec<StoredEdgeHint>> {
        let mut stmt = self.conn.prepare(
            "SELECT f.path, h.src_name, h.dst_name, h.kind
             FROM edge_hints h
             JOIN files f ON f.id = h.file_id
             WHERE h.kind = ?1 AND f.kind = ?2",
        )?;
        let rows = stmt.query_map(
            params![EdgeKind::Route.as_str(), FileKind::Code.as_str()],
            |r| {
                Ok(StoredEdgeHint {
                    file_path: r.get(0)?,
                    src_name: r.get(1)?,
                    dst_name: r.get(2)?,
                    kind: EdgeKind::Route,
                })
            },
        )?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Replaces every stored route binding in one transaction.
    pub fn replace_routes(&mut self, bindings: &[RouteBinding]) -> Result<()> {
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM routes", [])?;
            {
                let mut ins = tx.prepare_cached(
                    "INSERT INTO routes (symbol_id, method, path, framework, handler_ref,
                                         handler_symbol_id, status, reason)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )?;
                for b in bindings {
                    ins.execute(params![
                        b.symbol_id,
                        b.method,
                        b.path,
                        b.framework,
                        b.handler_ref,
                        b.handler_symbol_id,
                        b.status.as_str(),
                        b.reason,
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn route_counts(&self) -> Result<RouteCounts> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(status = 'resolved'), 0) FROM routes",
            [],
            |r| {
                Ok(RouteCounts {
                    total: r.get(0)?,
                    resolved: r.get(1)?,
                })
            },
        )?)
    }

    pub fn list_routes(&self, limit: usize) -> Result<Vec<RouteRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SELECT_ROUTES} ORDER BY r.path, r.method, r.symbol_id LIMIT ?1"
        ))?;
        let rows = stmt.query_map(params![limit as i64], map_route)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Routes bound to the handler symbol: answers "which URL reaches this function?".
    pub fn routes_for_handler(&self, handler_symbol_id: i64) -> Result<Vec<RouteRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SELECT_ROUTES} WHERE r.handler_symbol_id = ?1 ORDER BY r.path, r.method"
        ))?;
        let rows = stmt.query_map(params![handler_symbol_id], map_route)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// The binding of one route symbol.
    pub fn route_for_symbol(&self, symbol_id: i64) -> Result<Option<RouteRecord>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{SELECT_ROUTES} WHERE r.symbol_id = ?1"))?;
        let mut rows = stmt.query_map(params![symbol_id], map_route)?;
        Ok(rows.next().transpose()?)
    }

    /// Routes a concrete request `url` would reach: segment-wise match against each route
    /// template (`/users/42` reaches `/users/:id`), with `ANY` matching every method. Mirrors
    /// the matching in Auryn's `packages/http/src/auryn/ingestors/http/stitch.py` L186-205 (MIT).
    pub fn routes_for_url(
        &self,
        method: Option<&str>,
        url: &str,
        limit: usize,
    ) -> Result<Vec<RouteRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SELECT_ROUTES} ORDER BY r.path, r.method, r.symbol_id"
        ))?;
        let rows = stmt.query_map([], map_route)?;
        let mut out = Vec::new();
        for row in rows {
            let rec = row?;
            if method.is_none_or(|m| verb_compatible(m, &rec.method))
                && url_matches_template(url, &rec.path)
            {
                out.push(rec);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Routes whose URL pattern contains `query` (case-insensitive). A leading HTTP method
    /// word (`POST /users`) filters by method. Answers "which handler serves this URL?".
    pub fn routes_matching_path(&self, query: &str, limit: usize) -> Result<Vec<RouteRecord>> {
        let query = query.trim();
        let (method, needle) = match query.split_once(char::is_whitespace) {
            Some((first, rest)) if is_http_method(first) => {
                (Some(first.to_ascii_uppercase()), rest.trim())
            }
            _ => (None, query),
        };
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let like = format!(
            "%{}%",
            needle
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let mut stmt = self.conn.prepare(&format!(
            "{SELECT_ROUTES}
             WHERE r.path LIKE ?1 ESCAPE '\\' AND (?2 IS NULL OR r.method = ?2)
             ORDER BY length(r.path), r.path, r.method LIMIT ?3"
        ))?;
        let rows = stmt.query_map(params![like, method, limit as i64], map_route)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sch_core::{FileStat, SymbolRecord};

    fn sym(file_id: i64, path: &str, name: &str, kind: &str, line: u32) -> SymbolRecord {
        SymbolRecord {
            id: 0,
            file_id,
            file_path: path.into(),
            name: name.into(),
            fqname: format!("{path}::{name}"),
            kind: kind.into(),
            signature: name.into(),
            start_line: line,
            end_line: line,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    fn seeded() -> (Store, i64, i64, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let stat = FileStat {
            size: 1,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        };
        let f = store
            .upsert_file("app.py", FileKind::Code, "python", &stat, "h", "r")
            .unwrap();
        let ids = store
            .replace_file_symbols(
                f,
                "app.py",
                &[
                    sym(f, "app.py", "list_users", "function", 3),
                    sym(f, "app.py", "GET /users", "route", 1),
                    sym(f, "app.py", "POST /users/{id}", "route", 6),
                ],
            )
            .unwrap();
        (store, ids[0], ids[1], ids[2])
    }

    fn binding(id: i64, m: &str, p: &str, h: Option<i64>) -> RouteBinding {
        RouteBinding {
            symbol_id: id,
            method: m.into(),
            path: p.into(),
            framework: "flask".into(),
            handler_ref: Some("list_users".into()),
            handler_symbol_id: h,
            status: if h.is_some() {
                RouteStatus::Resolved
            } else {
                RouteStatus::Unresolved
            },
            reason: h.is_none().then(|| "not found".to_string()),
        }
    }

    #[test]
    fn bindings_round_trip_and_query_by_handler_and_path() {
        let (mut store, handler, r1, r2) = seeded();
        store
            .replace_routes(&[
                binding(r1, "GET", "/users", Some(handler)),
                binding(r2, "POST", "/users/{id}", None),
            ])
            .unwrap();

        let for_handler = store.routes_for_handler(handler).unwrap();
        assert_eq!(for_handler.len(), 1);
        let rec = &for_handler[0];
        assert_eq!((rec.method.as_str(), rec.path.as_str()), ("GET", "/users"));
        assert_eq!(rec.file_path, "app.py");
        assert_eq!(rec.line, 1);
        assert_eq!(rec.handler_name.as_deref(), Some("list_users"));
        assert_eq!(rec.handler_line, Some(3));
        assert_eq!(rec.status, RouteStatus::Resolved);

        let by_path = store.routes_matching_path("/users", 10).unwrap();
        assert_eq!(by_path.len(), 2);
        assert_eq!(by_path[0].path, "/users", "shorter path ranks first");
        let unresolved = store.route_for_symbol(r2).unwrap().unwrap();
        assert_eq!(unresolved.status, RouteStatus::Unresolved);
        assert_eq!(unresolved.reason.as_deref(), Some("not found"));
        assert_eq!(unresolved.handler_symbol_id, None);
        assert_eq!(
            store.route_counts().unwrap(),
            RouteCounts {
                total: 2,
                resolved: 1
            }
        );
    }

    #[test]
    fn path_query_filters_by_method_and_escapes_like_wildcards() {
        let (mut store, handler, r1, r2) = seeded();
        store
            .replace_routes(&[
                binding(r1, "GET", "/users", Some(handler)),
                binding(r2, "POST", "/users/{id}", None),
            ])
            .unwrap();
        let post = store.routes_matching_path("post /users", 10).unwrap();
        assert_eq!(post.len(), 1);
        assert_eq!(post[0].method, "POST");
        assert!(store.routes_matching_path("%", 10).unwrap().is_empty());
        assert!(store.routes_matching_path("   ", 10).unwrap().is_empty());
        assert_eq!(store.routes_matching_path("{id}", 10).unwrap().len(), 1);
    }

    #[test]
    fn concrete_url_reaches_templated_routes_with_method_compat() {
        let (mut store, handler, r1, r2) = seeded();
        store
            .replace_routes(&[
                binding(r1, "GET", "/users/:id", Some(handler)),
                binding(r2, "ANY", "/users/{id}/posts", None),
            ])
            .unwrap();
        let hit = store.routes_for_url(Some("get"), "/users/42", 10).unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].symbol_id, r1);
        assert!(
            store
                .routes_for_url(Some("POST"), "/users/42", 10)
                .unwrap()
                .is_empty()
        );
        let any = store
            .routes_for_url(Some("DELETE"), "/users/7/posts", 10)
            .unwrap();
        assert_eq!(any[0].symbol_id, r2);
        assert_eq!(
            store
                .routes_for_url(None, "/users/7/posts", 10)
                .unwrap()
                .len(),
            1
        );
        assert!(store.routes_for_url(None, "/users", 10).unwrap().is_empty());
    }

    #[test]
    fn replace_routes_overwrites_and_deleting_symbols_cascades() {
        let (mut store, handler, r1, _) = seeded();
        store
            .replace_routes(&[binding(r1, "GET", "/users", Some(handler))])
            .unwrap();
        store
            .replace_routes(&[binding(r1, "GET", "/v2/users", None)])
            .unwrap();
        assert_eq!(store.list_routes(10).unwrap().len(), 1);
        assert_eq!(store.list_routes(10).unwrap()[0].path, "/v2/users");
        let f = store.get_file("app.py").unwrap().unwrap().id;
        store.replace_file_symbols(f, "app.py", &[]).unwrap();
        assert_eq!(store.route_counts().unwrap().total, 0);
    }

    #[test]
    fn opening_a_v3_database_adds_the_routes_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("idx.db");
        {
            let store = Store::open(&path).unwrap();
            store
                .conn
                .execute_batch("DROP TABLE routes; PRAGMA user_version = 3;")
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.route_counts().unwrap(), RouteCounts::default());
        let ver: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 4);
    }
}
