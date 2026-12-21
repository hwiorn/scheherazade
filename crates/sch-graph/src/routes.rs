//! Route-to-handler resolution. Handler references arrive as `Route` edge hints from
//! extraction; a handler is bound only when exactly one symbol matches. Anything else is
//! recorded as unresolved with the reason, never guessed.
//!
//! Framework rules follow codegraph (colbymchenry/codegraph, MIT): Rails `controller#action`
//! convention paths (`ruby.ts` L378-400), Spring's handler is the method whose span holds the
//! mapping annotation (`java.ts` L743-757), Express mount prefixes composed over the mount tree
//! up to 8 rounds with ambiguous files left alone (`express.ts` L520-590).

use anyhow::Result;
use sch_core::routes::{
    HandlerRef, ROUTE_KIND, decode_mount_hint_source, decode_route_hint, join_path,
    module_stem_of_file, split_route_name,
};
use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, SymbolRecord};
use sch_store::{RouteBinding, RouteCounts, RouteStatus, Store, StoredEdgeHint};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Default)]
pub struct RouteResolution {
    pub bindings: Vec<RouteBinding>,
    pub edges: Vec<EdgeRecord>,
}

/// Replaces the guessed `Route` edges in `resolved` with exact route-to-handler edges and
/// persists the bindings. Single entry point for the index rebuild.
pub fn apply_routes(
    store: &mut Store,
    syms: &[SymbolRecord],
    resolved: &mut Vec<EdgeRecord>,
) -> Result<RouteCounts> {
    resolved.retain(|e| e.kind != EdgeKind::Route);
    let hints = store.route_edge_hints()?;
    let resolution = resolve_routes(syms, &hints);
    resolved.extend(resolution.edges);
    if resolution.bindings.is_empty() && store.route_counts()?.total == 0 {
        return Ok(RouteCounts::default());
    }
    store.replace_routes(&resolution.bindings)?;
    store.route_counts()
}

pub fn resolve_routes(syms: &[SymbolRecord], hints: &[StoredEdgeHint]) -> RouteResolution {
    let index = Index::new(syms);
    let hint_by_route: HashMap<(&str, &str), &str> = hints
        .iter()
        .filter(|h| decode_mount_hint_source(&h.src_name).is_none())
        .map(|h| {
            (
                (h.file_path.as_str(), h.src_name.as_str()),
                h.dst_name.as_str(),
            )
        })
        .collect();
    let mount_prefixes = mount_prefixes(hints);

    let mut out = RouteResolution::default();
    for route in syms.iter().filter(|s| s.kind == ROUTE_KIND) {
        let Some(dst) = hint_by_route.get(&(route.file_path.as_str(), route.name.as_str())) else {
            continue;
        };
        let Some((method, mut path)) = split_route_name(&route.name) else {
            continue;
        };
        let (framework, handler) =
            decode_route_hint(dst).unwrap_or_else(|| ("unknown".to_string(), None));
        if framework == "express"
            && path.starts_with('/')
            && let Some(prefix) = mount_prefixes.get(&module_stem_of_file(&route.file_path))
        {
            path = join_path(prefix, &path);
        }
        let outcome = match &handler {
            Some(h) => index.resolve(route, &framework, h),
            None => Err("no statically nameable handler (inline, anonymous, or computed)".into()),
        };
        let (handler_symbol_id, status, reason) = match outcome {
            Ok(id) => (Some(id), RouteStatus::Resolved, None),
            Err(reason) => (None, RouteStatus::Unresolved, Some(reason)),
        };
        if let Some(dst_id) = handler_symbol_id {
            out.edges.push(EdgeRecord {
                src_id: route.id,
                dst_id,
                kind: EdgeKind::Route,
                provenance: EdgeProvenance::Extracted,
                confidence: 1.0,
            });
        }
        out.bindings.push(RouteBinding {
            symbol_id: route.id,
            method,
            path,
            framework,
            handler_ref: handler.as_ref().map(HandlerRef::encode),
            handler_symbol_id,
            status,
            reason,
        });
    }
    out
}

/// URL prefix each router module is mounted under, keyed by module stem. Prefixes compose down
/// the mount tree; a module reached at two different prefixes is left out (one name cannot be
/// two paths).
fn mount_prefixes(hints: &[StoredEdgeHint]) -> HashMap<String, String> {
    let mut mounts: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for h in hints {
        let Some(prefix) = decode_mount_hint_source(&h.src_name) else {
            continue;
        };
        let Some((_, target)) = h.dst_name.split_once(':') else {
            continue;
        };
        mounts
            .entry(module_stem_of_file(&h.file_path))
            .or_default()
            .push((prefix.to_string(), target.to_string()));
    }
    let mut prefix_of: HashMap<String, String> = HashMap::new();
    for _ in 0..8 {
        let mut next: HashMap<String, String> = HashMap::new();
        let mut ambiguous: Vec<String> = Vec::new();
        for (file, list) in &mounts {
            let base = prefix_of.get(file).map_or("", String::as_str);
            for (prefix, target) in list {
                let full = join_path(base, prefix);
                match next.get(target) {
                    Some(seen) if *seen != full => ambiguous.push(target.clone()),
                    _ => {
                        next.insert(target.clone(), full);
                    }
                }
            }
        }
        for a in ambiguous {
            next.remove(&a);
        }
        let done = next == prefix_of;
        prefix_of = next;
        if done {
            break;
        }
    }
    prefix_of.retain(|_, p| p != "/" && !p.is_empty());
    prefix_of
}

struct Index<'a> {
    by_name: HashMap<&'a str, Vec<&'a SymbolRecord>>,
}

/// Extensions that can hold handlers for one another (`app.js` route, `ctl.ts` handler).
fn lang_group(path: &str) -> String {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    match ext {
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" => "js".to_string(),
        other => other.to_string(),
    }
}

fn is_container(kind: &str) -> bool {
    !matches!(kind, "function" | "method" | ROUTE_KIND)
}

fn camelize(s: &str) -> String {
    s.split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        })
        .collect()
}

fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

impl<'a> Index<'a> {
    fn new(syms: &'a [SymbolRecord]) -> Self {
        let mut by_name: HashMap<&str, Vec<&SymbolRecord>> = HashMap::new();
        for s in syms.iter().filter(|s| s.kind != ROUTE_KIND) {
            by_name.entry(s.name.as_str()).or_default().push(s);
        }
        Self { by_name }
    }

    fn named(&self, name: &str, route_file: &str) -> Vec<&'a SymbolRecord> {
        let group = lang_group(route_file);
        self.by_name
            .get(name)
            .map(|v| {
                v.iter()
                    .copied()
                    .filter(|s| lang_group(&s.file_path) == group)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn resolve(
        &self,
        route: &SymbolRecord,
        framework: &str,
        handler: &HandlerRef,
    ) -> std::result::Result<i64, String> {
        match (framework, &handler.qualifier) {
            ("rails", Some(ctrl)) => self.resolve_rails(&route.file_path, ctrl, &handler.name),
            ("spring", None) => self.resolve_by_position(route, &handler.name),
            (_, None) => self.resolve_plain(&route.file_path, &handler.name),
            (_, Some(q)) => self.resolve_qualified(&route.file_path, q, &handler.name),
        }
    }

    /// Rails `controller#action`: the controller class by convention path, then by name; the
    /// action is a method inside that class.
    fn resolve_rails(
        &self,
        route_file: &str,
        ctrl: &str,
        action: &str,
    ) -> std::result::Result<i64, String> {
        let last = ctrl.rsplit('/').next().unwrap_or(ctrl);
        let class_name = format!("{}Controller", camelize(last));
        let all: Vec<&SymbolRecord> = self
            .named(&class_name, route_file)
            .into_iter()
            .filter(|s| is_container(&s.kind))
            .collect();
        let conventional = format!("/app/controllers/{ctrl}_controller.rb");
        let tail = format!("/{ctrl}_controller.rb");
        let tiers = [
            all.iter()
                .copied()
                .filter(|c| format!("/{}", c.file_path).ends_with(&conventional))
                .collect::<Vec<_>>(),
            if ctrl.contains('/') {
                all.iter()
                    .copied()
                    .filter(|c| format!("/{}", c.file_path).ends_with(&tail))
                    .collect()
            } else {
                Vec::new()
            },
            all.clone(),
        ];
        let Some(classes) = tiers.into_iter().find(|t| !t.is_empty()) else {
            return Err(format!("controller class {class_name} not found"));
        };
        self.member_of(&classes, route_file, action, &class_name)
    }

    /// Spring: the handler is the innermost method named `name` whose span holds the route's
    /// mapping annotation.
    fn resolve_by_position(
        &self,
        route: &SymbolRecord,
        name: &str,
    ) -> std::result::Result<i64, String> {
        let holding: Vec<&SymbolRecord> = self
            .named(name, &route.file_path)
            .into_iter()
            .filter(|s| {
                s.file_path == route.file_path
                    && matches!(s.kind.as_str(), "method" | "function")
                    && s.start_line <= route.start_line
                    && route.start_line <= s.end_line
            })
            .collect();
        let Some(innermost) = holding.iter().map(|s| s.start_line).max() else {
            return Err(format!(
                "no method {name} holds the mapping annotation at line {}",
                route.start_line
            ));
        };
        unique(
            holding
                .iter()
                .filter(|s| s.start_line == innermost)
                .map(|s| s.id),
            name,
            "at the annotation",
        )
    }

    fn member_of(
        &self,
        classes: &[&SymbolRecord],
        route_file: &str,
        member: &str,
        class_label: &str,
    ) -> std::result::Result<i64, String> {
        let mut members: Vec<i64> = Vec::new();
        for class in classes {
            for m in self.named(member, route_file) {
                if m.file_id == class.file_id
                    && m.id != class.id
                    && m.byte_start >= class.byte_start
                    && m.byte_end <= class.byte_end
                    && !members.contains(&m.id)
                {
                    members.push(m.id);
                }
            }
        }
        unique(
            members.into_iter(),
            member,
            &format!("inside class {class_label}"),
        )
    }

    fn resolve_plain(&self, route_file: &str, name: &str) -> std::result::Result<i64, String> {
        let all = self.named(name, route_file);
        let same_file: Vec<_> = all.iter().filter(|s| s.file_path == route_file).collect();
        if !same_file.is_empty() {
            return unique(same_file.iter().map(|s| s.id), name, "in the route file");
        }
        unique(all.iter().map(|s| s.id), name, "in the index")
    }

    fn resolve_qualified(
        &self,
        route_file: &str,
        qualifier: &str,
        name: &str,
    ) -> std::result::Result<i64, String> {
        let segs: Vec<&str> = qualifier
            .split("::")
            .flat_map(|p| p.split('.'))
            .filter(|s| !s.is_empty())
            .collect();
        let Some((last, lead)) = segs.split_last() else {
            return Err(format!("empty qualifier for handler {name}"));
        };
        let mut classes: Vec<&SymbolRecord> = self
            .named(last, route_file)
            .into_iter()
            .filter(|s| is_container(&s.kind))
            .collect();
        if !classes.is_empty() {
            if classes.len() > 1 && !lead.is_empty() {
                let narrowed: Vec<_> = classes
                    .iter()
                    .copied()
                    .filter(|c| {
                        let p = norm(&c.file_path);
                        lead.iter().all(|seg| p.contains(&norm(seg)))
                    })
                    .collect();
                if !narrowed.is_empty() {
                    classes = narrowed;
                }
            }
            return self.member_of(&classes, route_file, name, last);
        }
        let in_module: Vec<i64> = self
            .named(name, route_file)
            .into_iter()
            .filter(|s| {
                let p = Path::new(&s.file_path);
                p.file_stem().and_then(|x| x.to_str()) == Some(last)
                    || p.parent()
                        .and_then(|d| d.file_name())
                        .and_then(|x| x.to_str())
                        == Some(last)
            })
            .map(|s| s.id)
            .collect();
        unique(in_module.into_iter(), name, &format!("in module {last}"))
    }
}

fn unique(
    ids: impl Iterator<Item = i64>,
    name: &str,
    scope: &str,
) -> std::result::Result<i64, String> {
    let ids: Vec<i64> = ids.collect();
    match ids.as_slice() {
        [one] => Ok(*one),
        [] => Err(format!("handler {name} not found {scope}")),
        many => Err(format!(
            "handler {name} is ambiguous {scope} ({} candidates)",
            many.len()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym(id: i64, file: &str, name: &str, kind: &str, bytes: (usize, usize)) -> SymbolRecord {
        SymbolRecord {
            id,
            file_id: file.bytes().map(i64::from).sum(),
            file_path: file.into(),
            name: name.into(),
            fqname: format!("{file}::{name}"),
            kind: kind.into(),
            signature: name.into(),
            start_line: 1,
            end_line: 1,
            byte_start: bytes.0,
            byte_end: bytes.1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    fn route(id: i64, file: &str, name: &str) -> SymbolRecord {
        sym(id, file, name, "route", (0, 1))
    }

    fn hint(file: &str, route: &str, dst: &str) -> StoredEdgeHint {
        StoredEdgeHint {
            file_path: file.into(),
            src_name: route.into(),
            dst_name: dst.into(),
            kind: EdgeKind::Route,
        }
    }

    fn one(syms: &[SymbolRecord], hints: &[StoredEdgeHint]) -> RouteBinding {
        let r = resolve_routes(syms, hints);
        assert_eq!(r.bindings.len(), 1);
        r.bindings.into_iter().next().unwrap()
    }

    #[test]
    fn plain_handler_prefers_same_file_and_links_an_edge() {
        let syms = [
            route(1, "app.py", "GET /u"),
            sym(2, "app.py", "list_users", "function", (10, 50)),
            sym(3, "other.py", "list_users", "function", (0, 40)),
        ];
        let r = resolve_routes(&syms, &[hint("app.py", "GET /u", "flask:list_users")]);
        assert_eq!(r.bindings[0].handler_symbol_id, Some(2));
        assert_eq!(r.bindings[0].status, RouteStatus::Resolved);
        assert_eq!(r.bindings[0].method, "GET");
        assert_eq!(r.bindings[0].path, "/u");
        assert_eq!(r.bindings[0].framework, "flask");
        assert_eq!(r.edges.len(), 1);
        assert_eq!((r.edges[0].src_id, r.edges[0].dst_id), (1, 2));
        assert_eq!(r.edges[0].kind, EdgeKind::Route);
    }

    #[test]
    fn unique_cross_file_handler_resolves_but_ambiguous_does_not() {
        let mut syms = vec![
            route(1, "routes.js", "GET /a"),
            sym(2, "ctrl.js", "show", "function", (0, 9)),
        ];
        let h = hint("routes.js", "GET /a", "express:show");
        assert_eq!(
            one(&syms, std::slice::from_ref(&h)).handler_symbol_id,
            Some(2)
        );
        syms.push(sym(3, "ctrl2.js", "show", "function", (0, 9)));
        let b = one(&syms, &[h]);
        assert_eq!(b.status, RouteStatus::Unresolved);
        assert_eq!(b.handler_symbol_id, None);
        assert!(b.reason.unwrap().contains("ambiguous"));
    }

    #[test]
    fn missing_handler_and_none_handler_are_unresolved_with_reason() {
        let syms = [route(1, "a.js", "GET /a"), route(2, "a.js", "GET /b")];
        let r = resolve_routes(
            &syms,
            &[
                hint("a.js", "GET /a", "express:ghost"),
                hint("a.js", "GET /b", "express:"),
            ],
        );
        assert!(r.edges.is_empty());
        assert!(
            r.bindings[0]
                .reason
                .as_deref()
                .unwrap()
                .contains("not found")
        );
        assert_eq!(r.bindings[1].handler_ref, None);
        assert!(r.bindings[1].reason.as_deref().unwrap().contains("inline"));
    }

    #[test]
    fn handlers_in_other_languages_are_never_candidates() {
        let syms = [
            route(1, "app.js", "GET /a"),
            sym(2, "ctrl.rb", "list", "method", (0, 9)),
        ];
        let b = one(&syms, &[hint("app.js", "GET /a", "express:list")]);
        assert_eq!(b.status, RouteStatus::Unresolved);
    }

    #[test]
    fn class_qualified_handler_finds_the_method_inside_the_class_range() {
        let syms = [
            route(1, "config/routes.rb", "GET /users"),
            sym(
                2,
                "app/controllers/users_controller.rb",
                "UsersController",
                "class",
                (0, 200),
            ),
            sym(
                3,
                "app/controllers/users_controller.rb",
                "index",
                "method",
                (20, 60),
            ),
            sym(
                4,
                "app/controllers/posts_controller.rb",
                "PostsController",
                "class",
                (0, 200),
            ),
            sym(
                5,
                "app/controllers/posts_controller.rb",
                "index",
                "method",
                (20, 60),
            ),
        ];
        let b = one(
            &syms,
            &[hint("config/routes.rb", "GET /users", "rails:users#index")],
        );
        assert_eq!(b.handler_symbol_id, Some(3));
        assert_eq!(b.handler_ref.as_deref(), Some("users#index"));
    }

    #[test]
    fn missing_action_in_known_class_is_unresolved_not_guessed() {
        let syms = [
            route(1, "config/routes.rb", "GET /users"),
            sym(
                2,
                "users_controller.rb",
                "UsersController",
                "class",
                (0, 200),
            ),
            sym(3, "posts_controller.rb", "index", "method", (0, 60)),
        ];
        let b = one(
            &syms,
            &[hint("config/routes.rb", "GET /users", "rails:users#index")],
        );
        assert_eq!(b.status, RouteStatus::Unresolved);
        assert!(b.reason.unwrap().contains("inside class UsersController"));
    }

    #[test]
    fn rails_module_prefix_disambiguates_same_named_controllers() {
        let syms = [
            route(1, "config/routes.rb", "GET /admin/users"),
            sym(
                2,
                "app/controllers/users_controller.rb",
                "UsersController",
                "class",
                (0, 100),
            ),
            sym(
                3,
                "app/controllers/users_controller.rb",
                "index",
                "method",
                (10, 50),
            ),
            sym(
                4,
                "app/controllers/admin/users_controller.rb",
                "UsersController",
                "class",
                (0, 100),
            ),
            sym(
                5,
                "app/controllers/admin/users_controller.rb",
                "index",
                "method",
                (10, 50),
            ),
        ];
        let b = one(
            &syms,
            &[hint(
                "config/routes.rb",
                "GET /admin/users",
                "rails:admin/users#index",
            )],
        );
        assert_eq!(b.handler_symbol_id, Some(5));
    }

    #[test]
    fn module_qualified_handler_matches_file_stem() {
        let syms = [
            route(1, "src/main.rs", "GET /u"),
            sym(2, "src/handlers.rs", "create_user", "function", (0, 30)),
            sym(3, "src/other.rs", "create_user", "function", (0, 30)),
        ];
        let b = one(
            &syms,
            &[hint("src/main.rs", "GET /u", "axum:handlers#create_user")],
        );
        assert_eq!(b.handler_symbol_id, Some(2));
    }

    #[test]
    fn disambiguated_route_names_still_split_into_method_and_path() {
        let syms = [
            route(1, "a.js", "GET /x"),
            route(2, "a.js", "GET /x@L9"),
            sym(3, "a.js", "h", "function", (0, 5)),
        ];
        let r = resolve_routes(
            &syms,
            &[
                hint("a.js", "GET /x", "express:h"),
                hint("a.js", "GET /x@L9", "express:h"),
            ],
        );
        assert_eq!(r.bindings.len(), 2);
        assert!(
            r.bindings
                .iter()
                .all(|b| b.path == "/x" && b.method == "GET")
        );
    }

    #[test]
    fn rails_prefers_the_conventional_controller_path_over_same_named_classes() {
        let syms = [
            route(1, "config/routes.rb", "GET /users"),
            sym(
                2,
                "app/controllers/users_controller.rb",
                "UsersController",
                "class",
                (0, 100),
            ),
            sym(
                3,
                "app/controllers/users_controller.rb",
                "index",
                "method",
                (10, 50),
            ),
            sym(
                4,
                "app/controllers/admin/users_controller.rb",
                "UsersController",
                "class",
                (0, 100),
            ),
            sym(
                5,
                "app/controllers/admin/users_controller.rb",
                "index",
                "method",
                (10, 50),
            ),
        ];
        let plain = one(
            &syms,
            &[hint("config/routes.rb", "GET /users", "rails:users#index")],
        );
        assert_eq!(plain.handler_symbol_id, Some(3));
        let ambiguous_syms = [
            syms[0].clone(),
            syms[3].clone(),
            syms[4].clone(),
            sym(
                6,
                "lib/engine/users_controller.rb",
                "UsersController",
                "class",
                (0, 100),
            ),
            sym(
                7,
                "lib/engine/users_controller.rb",
                "index",
                "method",
                (10, 50),
            ),
        ];
        let b = one(
            &ambiguous_syms,
            &[hint("config/routes.rb", "GET /users", "rails:users#index")],
        );
        assert_eq!(
            b.status,
            RouteStatus::Unresolved,
            "no conventional file, two candidates"
        );
    }

    #[test]
    fn spring_handler_is_the_innermost_method_holding_the_annotation_line() {
        let mut outer = sym(2, "UserController.java", "list", "method", (0, 9));
        outer.start_line = 5;
        outer.end_line = 12;
        let mut other = sym(3, "UserController.java", "list", "method", (0, 9));
        other.start_line = 20;
        other.end_line = 30;
        let mut r = route(1, "UserController.java", "GET /users");
        r.start_line = 6;
        let b = one(
            &[r.clone(), outer, other.clone()],
            &[hint("UserController.java", "GET /users", "spring:list")],
        );
        assert_eq!(b.handler_symbol_id, Some(2));
        r.start_line = 40;
        let miss = one(
            &[r, other],
            &[hint("UserController.java", "GET /users", "spring:list")],
        );
        assert_eq!(miss.status, RouteStatus::Unresolved);
    }

    fn mount(file: &str, prefix: &str, target: &str) -> StoredEdgeHint {
        hint(
            file,
            &sch_core::routes::mount_hint_source(prefix),
            &format!("express:{target}"),
        )
    }

    #[test]
    fn express_mount_prefixes_compose_down_the_mount_tree() {
        let syms = [
            route(1, "src/routes/users.js", "GET /"),
            route(2, "src/routes/users.js", "POST /:id"),
        ];
        let hints = [
            hint("src/routes/users.js", "GET /", "express:"),
            hint("src/routes/users.js", "POST /:id", "express:"),
            mount("src/app.js", "/api", "src/routes"),
            mount("src/routes/index.js", "/users", "src/routes/users"),
        ];
        let r = resolve_routes(&syms, &hints);
        let paths: Vec<&str> = r.bindings.iter().map(|b| b.path.as_str()).collect();
        assert_eq!(paths, vec!["/api/users", "/api/users/:id"]);
    }

    #[test]
    fn express_file_mounted_at_two_prefixes_is_left_unprefixed() {
        let syms = [route(1, "src/routes/users.js", "GET /x")];
        let hints = [
            hint("src/routes/users.js", "GET /x", "express:"),
            mount("src/app.js", "/a", "src/routes/users"),
            mount("src/app.js", "/b", "src/routes/users"),
        ];
        assert_eq!(resolve_routes(&syms, &hints).bindings[0].path, "/x");
    }

    #[test]
    fn mounts_do_not_prefix_other_frameworks() {
        let syms = [route(1, "src/routes/users.py", "GET /x")];
        let hints = [
            hint("src/routes/users.py", "GET /x", "flask:"),
            mount("src/app.js", "/a", "src/routes/users"),
        ];
        assert_eq!(resolve_routes(&syms, &hints).bindings[0].path, "/x");
    }

    #[test]
    fn apply_routes_replaces_guessed_route_edges_and_persists_bindings() {
        use sch_core::{FileKind, FileStat};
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
        let mk = |name: &str, kind: &str, line: u32| SymbolRecord {
            file_id: f,
            ..{
                let mut s = sym(0, "app.py", name, kind, (0, 5));
                s.start_line = line;
                s
            }
        };
        let ids = store
            .replace_file_symbols(
                f,
                "app.py",
                &[
                    mk("list_users", "function", 3),
                    mk("GET /users", "route", 1),
                ],
            )
            .unwrap();
        store
            .commit_code_file(
                "app.py",
                "python",
                &stat,
                "h",
                "r",
                &[
                    mk("list_users", "function", 3),
                    mk("GET /users", "route", 1),
                ],
                &[(
                    "GET /users".into(),
                    "flask:list_users".into(),
                    EdgeKind::Route,
                )],
            )
            .unwrap();
        let all = store.all_symbols().unwrap();
        let (handler, route_id) = (
            all.iter().find(|s| s.name == "list_users").unwrap().id,
            all.iter().find(|s| s.kind == "route").unwrap().id,
        );
        let mut resolved = vec![EdgeRecord {
            src_id: route_id,
            dst_id: 999,
            kind: EdgeKind::Route,
            provenance: EdgeProvenance::Extracted,
            confidence: 0.5,
        }];
        let counts = apply_routes(&mut store, &all, &mut resolved).unwrap();
        assert_eq!(
            counts,
            RouteCounts {
                total: 1,
                resolved: 1
            }
        );
        assert_eq!(resolved.len(), 1, "guessed edge dropped, exact edge added");
        assert_eq!(resolved[0].dst_id, handler);
        let rec = store.routes_for_handler(handler).unwrap();
        assert_eq!(rec[0].path, "/users");
        let _ = ids;
    }
}
