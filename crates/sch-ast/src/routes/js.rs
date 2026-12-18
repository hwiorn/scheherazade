//! Express/Koa-style `app.get('/x', handler)`, `router.post(...)` and the chained
//! `router.route('/x').get(a).put(b)` form, plus `app.use('/prefix', router)` mounts.
//!
//! Ported from codegraph's Express reader (`src/resolution/frameworks/express.ts` in
//! colbymchenry/codegraph, MIT): route head L446, chained form L478-510, handler choice L769,
//! mount composition L520-590, mount target L870, route receivers L243.

use super::{
    MountHit, RouteExtraction, RouteHit, collect, each, hit_at, node_text, string_value, walk,
};
use regex::Regex;
use sch_core::routes::{ANY_METHOD, HandlerRef};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use tree_sitter::Node;

const FRAMEWORK: &str = "express";
const VERBS: [&str; 7] = ["get", "post", "put", "patch", "delete", "all", "head"];
/// Receivers registered by name alone, as Express's own guide writes them.
const NAMED_RECEIVERS: [&str; 2] = ["app", "router"];

/// Response/array/promise helpers whose calls inside a handler body are noise, not the
/// business flow (codegraph `express.ts` L55-62).
const RESERVED_CALLS: &[&str] = &[
    "json",
    "jsonp",
    "send",
    "sendStatus",
    "sendFile",
    "status",
    "end",
    "redirect",
    "render",
    "set",
    "get",
    "header",
    "type",
    "format",
    "attachment",
    "download",
    "cookie",
    "clearCookie",
    "append",
    "location",
    "vary",
    "links",
    "accepts",
    "is",
    "next",
    "then",
    "catch",
    "finally",
    "resolve",
    "reject",
    "all",
    "race",
    "map",
    "filter",
    "forEach",
    "reduce",
    "find",
    "push",
    "pop",
    "slice",
    "splice",
    "includes",
    "keys",
    "values",
    "entries",
    "assign",
    "parse",
    "stringify",
    "log",
    "error",
    "warn",
    "info",
    "String",
    "Number",
    "Boolean",
    "Array",
    "Object",
    "Date",
    "Math",
    "JSON",
    "Promise",
    "require",
];

static EXPRESS_FACTORY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(?:express|Router|express\.Router|require\(\s*['"](?:express|express-promise-router)['"]\s*\)(?:\.Router)?)$"#,
    )
    .expect("static regex")
});
static ROUTER_TYPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^\w$])(?:Router|IRouter|Express|Application)(?:[^\w$]|$)")
        .expect("static regex")
});

pub(super) fn extract(root: Node<'_>, src: &[u8], rel_path: &str) -> RouteExtraction {
    let nodes = collect(
        root,
        &[
            "call_expression",
            "variable_declarator",
            "required_parameter",
            "optional_parameter",
            "public_field_definition",
            "import_statement",
        ],
    );
    let receivers = receivers(&nodes, src);
    let imports = import_specs(&nodes, src);
    let mut out = RouteExtraction::default();
    each(&nodes, &mut |n| {
        if n.kind() != "call_expression" {
            return;
        }
        let Some((func, args)) = member_call(n, src) else {
            return;
        };
        let property = node_text(func.child_by_field_name("property").unwrap_or(func), src);
        if let Some(path) = chain_origin(n, src, &receivers).filter(|_| VERBS.contains(&property)) {
            out.routes.push(route(n, src, property, path, &args));
            return;
        }
        if !registers(func, src, &receivers) || args.is_empty() {
            return;
        }
        let Some(path) = string_value(args[0], src).filter(|p| p.starts_with('/')) else {
            return;
        };
        if property == "use" {
            if let Some(stem) =
                mount_target(*args.last().expect("non-empty"), src, rel_path, &imports)
            {
                out.mounts.push(MountHit {
                    prefix: path,
                    target_stem: stem,
                    framework: FRAMEWORK,
                });
            }
            return;
        }
        if VERBS.contains(&property) {
            out.routes.push(route(n, src, property, path, &args[1..]));
        }
    });
    out.routes.sort_by_key(|h| h.byte_start);
    out
}

/// `(member_expression function, argument nodes)` of `a.b(...)`.
fn member_call<'t>(call: Node<'t>, _src: &[u8]) -> Option<(Node<'t>, Vec<Node<'t>>)> {
    let func = call.child_by_field_name("function")?;
    if func.kind() != "member_expression" {
        return None;
    }
    let args = call.child_by_field_name("arguments")?;
    let mut cursor = args.walk();
    let args = args.named_children(&mut cursor).collect();
    Some((func, args))
}

/// Whether the receiver of `recv.method(...)` is a router/app this file registers routes on.
/// Only a plain name (`app`, `this.router`) counts, never the result of a call.
fn registers(func: Node<'_>, src: &[u8], receivers: &HashSet<String>) -> bool {
    let Some(object) = func.child_by_field_name("object") else {
        return false;
    };
    let name = match object.kind() {
        "identifier" => node_text(object, src),
        "member_expression" => object
            .child_by_field_name("property")
            .map_or("", |p| node_text(p, src)),
        _ => return false,
    };
    receivers.contains(name) || NAMED_RECEIVERS.contains(&name.rsplit('$').next().unwrap_or(name))
}

/// For a link of `recv.route('/p').get(a).put(b)`: the path of the `.route('/p')` it hangs off.
fn chain_origin(call: Node<'_>, src: &[u8], receivers: &HashSet<String>) -> Option<String> {
    let mut cur = call
        .child_by_field_name("function")?
        .child_by_field_name("object")?;
    loop {
        if cur.kind() != "call_expression" {
            return None;
        }
        let (func, args) = member_call(cur, src)?;
        let property = node_text(func.child_by_field_name("property")?, src);
        if property == "route" {
            let path = string_value(*args.first()?, src)?;
            return (registers(func, src, receivers) && args.len() == 1).then_some(path);
        }
        if !VERBS.contains(&property) {
            return None;
        }
        cur = func.child_by_field_name("object")?;
    }
}

fn is_inline_function(kind: &str) -> bool {
    matches!(
        kind,
        "arrow_function" | "function_expression" | "function" | "generator_function"
    )
}

/// Builds the route for a registration; `rest` are the arguments after the path.
fn route(call: Node<'_>, src: &[u8], verb: &str, path: String, rest: &[Node<'_>]) -> RouteHit {
    let method = if verb == "all" {
        ANY_METHOD.to_string()
    } else {
        verb.to_uppercase()
    };
    let site = call
        .child_by_field_name("function")
        .and_then(|f| f.child_by_field_name("property"))
        .unwrap_or(call);
    let mut hit = hit_at(site, src, &method, path, FRAMEWORK, None);
    let mut parts: Vec<Node<'_>> = rest.to_vec();
    // A trailing options object is not the handler; a trailing array is read as its last element.
    while parts.len() > 1 && parts.last().is_some_and(|n| n.kind() == "object") {
        parts.pop();
    }
    if parts.last().is_some_and(|n| n.kind() == "array") {
        let array = parts.pop().expect("checked");
        let mut cursor = array.walk();
        if let Some(last) = array.named_children(&mut cursor).last() {
            parts.push(last);
        }
    }
    let Some(handler) = parts.last().copied() else {
        return hit;
    };
    match handler.kind() {
        "identifier" => hit.handler = Some(HandlerRef::plain(node_text(handler, src))),
        "member_expression" => {
            if let (Some(obj), Some(prop)) = (
                handler.child_by_field_name("object"),
                handler.child_by_field_name("property"),
            ) {
                let owner = node_text(obj, src);
                let owner = owner.rsplit('.').next().unwrap_or(owner);
                hit.handler = Some(HandlerRef::qualified(owner, node_text(prop, src)));
            }
        }
        k if is_inline_function(k) => hit.body_calls = body_calls(handler, src),
        "call_expression" => {
            // `asyncHandler(async (req, res) => ...)`: the wrapped function is the handler.
            if let Some(f) = first_inline_function(handler) {
                hit.body_calls = body_calls(f, src);
            }
        }
        _ => {}
    }
    hit
}

fn first_inline_function(node: Node<'_>) -> Option<Node<'_>> {
    if is_inline_function(node.kind()) {
        return Some(node);
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find_map(first_inline_function)
}

/// The calls an inline handler's body makes, each once, framework noise aside.
fn body_calls(func: Node<'_>, src: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    walk(func, &mut |n| {
        if n.kind() != "call_expression" {
            return;
        }
        if let Some(name) = crate::extract_callee_name(n, src) {
            let bare = name.rsplit("::").next().unwrap_or(&name);
            if !RESERVED_CALLS.contains(&bare) && !out.contains(&name) {
                out.push(name);
            }
        }
    });
    out
}

/// Names this file registers routes on: `app`/`router`, anything made by `express()` or
/// `Router()`, and anything typed `Router`/`IRouter`/`Express`/`Application`.
fn receivers(nodes: &[Node<'_>], src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::new();
    each(nodes, &mut |n| {
        let name_node = n
            .child_by_field_name("name")
            .or_else(|| n.child_by_field_name("pattern"));
        let Some(name_node) = name_node.filter(|x| x.kind() == "identifier") else {
            return;
        };
        let name = node_text(name_node, src);
        let made = n.kind() == "variable_declarator"
            && n.child_by_field_name("value")
                .filter(|v| v.kind() == "call_expression")
                .and_then(|v| v.child_by_field_name("function"))
                .is_some_and(|f| {
                    let text: String = node_text(f, src).split_whitespace().collect();
                    EXPRESS_FACTORY.is_match(&text)
                });
        let typed = n
            .child_by_field_name("type")
            .is_some_and(|t| ROUTER_TYPE.is_match(node_text(t, src)));
        if made || typed {
            out.insert(name.to_string());
        }
    });
    out
}

/// Local name -> module specifier, from `import x from './m'`, `import * as x`, `import {a as x}`
/// and `const x = require('./m')`.
fn import_specs(nodes: &[Node<'_>], src: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    each(nodes, &mut |n| match n.kind() {
        "import_statement" => {
            let Some(spec) = n
                .child_by_field_name("source")
                .and_then(|s| string_value(s, src))
            else {
                return;
            };
            walk(n, &mut |c| {
                if c.kind() == "identifier"
                    && c.parent().is_some_and(|p| {
                        matches!(
                            p.kind(),
                            "import_clause" | "namespace_import" | "import_specifier"
                        )
                    })
                {
                    // For `{ a as x }` the alias is the last identifier; later ones overwrite.
                    out.insert(node_text(c, src).to_string(), spec.clone());
                }
            });
        }
        "variable_declarator" => {
            if let (Some(name), Some(spec)) = (
                n.child_by_field_name("name")
                    .filter(|x| x.kind() == "identifier"),
                n.child_by_field_name("value")
                    .and_then(|v| require_spec(v, src)),
            ) {
                out.insert(node_text(name, src).to_string(), spec);
            }
        }
        _ => {}
    });
    out
}

fn require_spec(call: Node<'_>, src: &[u8]) -> Option<String> {
    if call.kind() != "call_expression"
        || node_text(call.child_by_field_name("function")?, src) != "require"
    {
        return None;
    }
    let args = call.child_by_field_name("arguments")?;
    string_value(args.named_child(0)?, src)
}

/// Module path stem a mount's last argument names: an inline `require('./x')`, or an identifier
/// (also `x.default` / `x.router` / `x.routes`) bound to an import or `require` of a relative path.
fn mount_target(
    last: Node<'_>,
    src: &[u8],
    rel_path: &str,
    imports: &HashMap<String, String>,
) -> Option<String> {
    let spec = if let Some(spec) = require_spec(last, src) {
        spec
    } else {
        let ident = match last.kind() {
            "identifier" => node_text(last, src),
            "member_expression"
                if last.child_by_field_name("property").is_some_and(|p| {
                    matches!(node_text(p, src), "default" | "router" | "routes")
                }) =>
            {
                node_text(last.child_by_field_name("object")?, src)
            }
            _ => return None,
        };
        imports.get(ident)?.clone()
    };
    let stem = module_stem(rel_path, &spec)?;
    (stem != sch_core::routes::module_stem_of_file(rel_path)).then_some(stem)
}

/// Normalized stem of a relative module specifier resolved against the importing file.
fn module_stem(rel_path: &str, spec: &str) -> Option<String> {
    if !spec.starts_with('.') {
        return None;
    }
    let mut parts: Vec<&str> = rel_path.split('/').collect();
    parts.pop();
    for seg in spec.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(sch_core::routes::module_stem_of_file(&parts.join("/")))
}

#[cfg(test)]
mod tests {
    use super::super::MountHit;
    use super::super::tests::{run, run_all, t, tuples};

    fn routes(lang: &str, src: &str) -> Vec<(String, String, Option<String>)> {
        tuples(&run(lang, "server.js", src))
    }

    #[test]
    fn express_named_member_and_inline_handlers() {
        let got = routes(
            "javascript",
            "const app = express();\napp.get('/users', listUsers);\nrouter.post('/users/:id', auth, ctrl.update);\napp.delete('/x', (req, res) => { res.end(); });\napp.all('/any', handler);\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/users", Some("listUsers")),
                t("POST", "/users/:id", Some("ctrl#update")),
                t("DELETE", "/x", None),
                t("ANY", "/any", Some("handler")),
            ]
        );
    }

    #[test]
    fn typescript_routes_are_found() {
        let got = routes(
            "typescript",
            "router.put('/items/:id', (req: Request, res: Response) => {});\nrouter.get('/h', health);\n",
        );
        assert_eq!(
            got,
            vec![t("PUT", "/items/:id", None), t("GET", "/h", Some("health"))]
        );
    }

    #[test]
    fn receivers_must_be_express_apps_or_routers() {
        let got = routes(
            "javascript",
            "const web = express();\nconst api = require('express').Router();\nconst users = express.Router({ mergeParams: true });\nweb.get('/a', a);\napi.get('/b', b);\nusers.get('/c', c);\naxios.get('/api/x', cb);\nmap.get('key', fn);\ncache.get('/k');\nclient.post('/p', handler);\nr.get('/p', handler);\nrequest(app).get('/q', handler);\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/a", Some("a")),
                t("GET", "/b", Some("b")),
                t("GET", "/c", Some("c")),
            ]
        );
    }

    #[test]
    fn typed_receivers_in_typescript_count() {
        let got = routes(
            "typescript",
            "export function mount(api: Router) {\n  api.get('/typed', typed);\n}\n",
        );
        assert_eq!(got, vec![t("GET", "/typed", Some("typed"))]);
    }

    #[test]
    fn handler_is_last_argument_ignoring_options_and_unwrapping_arrays() {
        let got = routes(
            "javascript",
            "router.get('/a', auth, listA, { cache: true });\nrouter.post('/b', [validate, ctrl.create]);\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/a", Some("listA")),
                t("POST", "/b", Some("ctrl#create")),
            ]
        );
    }

    #[test]
    fn chained_route_emits_one_route_per_method() {
        let got = routes(
            "javascript",
            "router.route('/:id')\n  .get(getProduct)\n  .put(protect, updateProduct)\n  .delete(remove);\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/:id", Some("getProduct")),
                t("PUT", "/:id", Some("updateProduct")),
                t("DELETE", "/:id", Some("remove")),
            ]
        );
    }

    #[test]
    fn inline_handler_body_calls_are_collected_without_response_noise() {
        let hits = run(
            "javascript",
            "server.js",
            "app.get('/u', asyncHandler(async (req, res) => {\n  const u = await userService.loadUser(req.params.id);\n  res.json(u);\n  audit(u);\n}));\n",
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].handler, None);
        assert_eq!(hits[0].body_calls, vec!["loadUser", "audit"]);
    }

    #[test]
    fn use_mounts_resolve_imports_and_requires_to_module_stems() {
        let all = run_all(
            "javascript",
            "src/app.js",
            "import usersRouter from './routes/users';\nconst admin = require('./routes/admin/index.js');\napp.use('/api', mw, usersRouter);\napp.use('/admin', admin);\napp.use('/inline', require('../lib/inline'));\napp.use('/pkg', cors());\napp.use(mw);\n",
        );
        assert!(all.routes.is_empty(), "use is a mount, not an endpoint");
        let mounts: Vec<(String, String)> = all
            .mounts
            .iter()
            .map(|m: &MountHit| (m.prefix.clone(), m.target_stem.clone()))
            .collect();
        assert_eq!(
            mounts,
            vec![
                ("/api".to_string(), "src/routes/users".to_string()),
                ("/admin".to_string(), "src/routes/admin".to_string()),
                ("/inline".to_string(), "lib/inline".to_string()),
            ]
        );
    }
}
