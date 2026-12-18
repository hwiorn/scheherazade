//! Route lines for answers: which URL reaches a handler, and which handler serves a URL.
//!
//! A route is printed as `GET /api/users (src/routes/users.js:3)`: the verb and path of the route
//! node plus where it is registered, the same split codegraph's routing manifest keeps between the
//! route (`routeFile`/`routeLine`, `ui-server/api/routes.ts:57`) and the handler that serves it
//! (`file`/`line`, :53). The `route:` prefix and the `->` handler tail have no reference.

use anyhow::Result;
use sch_core::routes::is_http_method;
use sch_store::{RouteRecord, RouteStatus, Store};

/// Routes listed for one query before the rest are dropped.
pub(super) const ROUTES_SHOWN: usize = 10;

/// `GET /api/users (src/routes/users.js:3)`.
pub(super) fn route_label(r: &RouteRecord) -> String {
    format!("{} {} ({}:{})", r.method, r.path, r.file_path, r.line)
}

/// The routes bound to `handler_id`, as labels.
pub(super) fn handler_routes(store: &Store, handler_id: i64) -> Result<Vec<String>> {
    Ok(store
        .routes_for_handler(handler_id)?
        .iter()
        .map(route_label)
        .collect())
}

/// `(method, path)` when `query` is a URL path (`/api/users`) or `METHOD /path`; `None` for a
/// symbol name, file path or phrase.
pub(super) fn url_query(query: &str) -> Option<(Option<String>, &str)> {
    let query = query.trim();
    if query.starts_with('/') && !query.contains(char::is_whitespace) {
        return Some((None, query));
    }
    let (verb, rest) = query.split_once(char::is_whitespace)?;
    let rest = rest.trim();
    (is_http_method(verb) && rest.starts_with('/') && !rest.contains(char::is_whitespace))
        .then(|| (Some(verb.to_ascii_uppercase()), rest))
}

/// The routes a URL-looking `query` reaches: templates the concrete URL fits first
/// (`/users/42` reaches `/users/:id`), else routes whose pattern contains the text. Empty when
/// `query` is not URL-shaped or nothing matches.
pub(super) fn routes_for_query(store: &Store, query: &str) -> Result<Vec<RouteRecord>> {
    let Some((method, path)) = url_query(query) else {
        return Ok(Vec::new());
    };
    let by_url = store.routes_for_url(method.as_deref(), path, ROUTES_SHOWN)?;
    if !by_url.is_empty() {
        return Ok(by_url);
    }
    store.routes_matching_path(query, ROUTES_SHOWN)
}

/// One line per route: the route label, then the handler (`-> path:line name #id`) or the stored
/// reason the handler is unresolved.
pub(super) fn route_lines(routes: &[RouteRecord]) -> String {
    let mut out = String::new();
    for r in routes {
        let tail = match (
            r.status,
            &r.handler_name,
            &r.handler_file_path,
            r.handler_line,
            r.handler_symbol_id,
        ) {
            (RouteStatus::Resolved, Some(name), Some(file), Some(line), Some(id)) => {
                format!("{file}:{line} {name} #{id}")
            }
            _ => format!(
                "unresolved: {}",
                r.reason.as_deref().unwrap_or("no reason recorded")
            ),
        };
        out.push_str(&format!("route: {} -> {tail}\n", route_label(r)));
    }
    out
}

/// Ids of the resolved handlers, in route order, without repeats.
pub(super) fn handler_ids(routes: &[RouteRecord]) -> Vec<i64> {
    let mut ids: Vec<i64> = Vec::new();
    for id in routes.iter().filter_map(|r| r.handler_symbol_id) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::url_query;

    #[test]
    fn only_url_shaped_queries_are_routes() {
        assert_eq!(url_query("/api/users"), Some((None, "/api/users")));
        assert_eq!(
            url_query("get /api/users/42"),
            Some((Some("GET".into()), "/api/users/42"))
        );
        assert_eq!(
            url_query("POST  /v1/items"),
            Some((Some("POST".into()), "/v1/items"))
        );
        for not_a_route in [
            "listUsers",
            "src/routes/users.js",
            "GET users",
            "fetch /x",
            "/a b",
            "how do users login",
            "",
        ] {
            assert_eq!(url_query(not_a_route), None, "{not_a_route}");
        }
    }
}
