//! Rust web routes: axum/actix `.route("/x", get(handler))`, actix `web::resource("/x")`
//! builders, and actix/rocket attribute macros (`#[get("/x")]`, `#[route("/x", method = "GET")]`).
//!
//! Ported from codegraph's Rust reader (`src/resolution/frameworks/rust.ts` in
//! colbymchenry/codegraph, MIT): attribute macros L109-146, axum `.route` L152-210, actix
//! `web::resource` L244-277, app-level `.route(.., web::get().to(h))` L280.

use super::{RouteHit, hit_at, node_text, string_value, walk};
use regex::Regex;
use sch_core::routes::{ANY_METHOD, HandlerRef};
use std::sync::LazyLock;
use tree_sitter::Node;

const METHODS: [&str; 8] = [
    "get", "post", "put", "patch", "delete", "head", "options", "trace",
];

static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)^#\[\s*(?:[\w]+::)*(get|post|put|patch|delete|head|options|route)\s*\(\s*"((?:[^"\\]|\\.)*)"(.*)\)\s*\]$"#,
    )
    .expect("static regex")
});
static ATTR_METHOD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"method\s*=\s*"(\w+)""#).expect("static regex"));

pub(super) fn extract(root: Node<'_>, src: &[u8], source: &str) -> Vec<RouteHit> {
    let attr_framework = if source.contains("rocket") {
        "rocket"
    } else {
        "actix"
    };
    let mut out = Vec::new();
    walk(root, &mut |n| match n.kind() {
        "call_expression" => {
            router_route(n, src, &mut out);
            actix_resource(n, src, &mut out);
        }
        "function_item" => attribute_routes(n, src, attr_framework, &mut out),
        _ => {}
    });
    out.sort_by_key(|h| h.byte_start);
    out
}

fn router_route(call: Node<'_>, src: &[u8], out: &mut Vec<RouteHit>) {
    let Some(func) = call.child_by_field_name("function") else {
        return;
    };
    if func.kind() != "field_expression"
        || func
            .child_by_field_name("field")
            .is_none_or(|f| node_text(f, src) != "route")
    {
        return;
    }
    let Some(args) = call.child_by_field_name("arguments") else {
        return;
    };
    let mut cursor = args.walk();
    let args: Vec<Node<'_>> = args.named_children(&mut cursor).collect();
    let (Some(path_node), Some(router)) = (args.first(), args.get(1)) else {
        return;
    };
    let Some(path) = string_value(*path_node, src).filter(|p| p.starts_with('/')) else {
        return;
    };
    let mut bindings = Vec::new();
    method_router(*router, src, &mut bindings);
    let site = func.child_by_field_name("field").unwrap_or(call);
    for (method, handler, framework) in bindings {
        out.push(hit_at(site, src, &method, path.clone(), framework, handler));
    }
}

/// `web::resource("/p")` followed by `.route(web::get().to(h))` links or a direct `.to(h)`
/// (every method). The chain stops at the call that closes the resource expression.
fn actix_resource(call: Node<'_>, src: &[u8], out: &mut Vec<RouteHit>) {
    let Some(func) = call.child_by_field_name("function") else {
        return;
    };
    if func.kind() != "scoped_identifier" || !node_text(func, src).ends_with("::resource") {
        return;
    }
    let Some(path) = call
        .child_by_field_name("arguments")
        .and_then(|a| a.named_child(0))
        .and_then(|a| string_value(a, src))
        .filter(|p| p.starts_with('/'))
    else {
        return;
    };
    let mut bindings = Vec::new();
    let mut direct = None;
    let mut cur = call;
    while let Some(field) = cur
        .parent()
        .filter(|p| p.kind() == "field_expression" && p.child_by_field_name("value") == Some(cur))
    {
        let Some(outer) = field.parent().filter(|p| {
            p.kind() == "call_expression" && p.child_by_field_name("function") == Some(field)
        }) else {
            break;
        };
        let arg = outer
            .child_by_field_name("arguments")
            .and_then(|a| a.named_child(0));
        match field
            .child_by_field_name("field")
            .map(|f| node_text(f, src))
        {
            Some("route") => {
                if let Some(a) = arg {
                    method_router(a, src, &mut bindings);
                }
            }
            Some("to") => direct = arg.and_then(|a| handler_ref(a, src)),
            _ => {}
        }
        cur = outer;
    }
    if bindings.is_empty() {
        if let Some(h) = direct {
            bindings.push((ANY_METHOD.to_string(), Some(h), "actix"));
        }
    }
    for (method, handler, framework) in bindings {
        out.push(hit_at(call, src, &method, path.clone(), framework, handler));
    }
}

/// Collects `(METHOD, handler, framework)` from a method-router expression such as
/// `get(a).post(b)` (axum) or `web::get().to(a)` (actix). Layers and other wrappers are
/// looked through.
fn method_router(
    expr: Node<'_>,
    src: &[u8],
    out: &mut Vec<(String, Option<HandlerRef>, &'static str)>,
) {
    if expr.kind() != "call_expression" {
        return;
    }
    let (Some(func), Some(args)) = (
        expr.child_by_field_name("function"),
        expr.child_by_field_name("arguments"),
    ) else {
        return;
    };
    let first_arg = args.named_child(0);
    match func.kind() {
        "identifier" | "scoped_identifier" => {
            let full = node_text(func, src);
            let last = full.rsplit("::").next().unwrap_or(full);
            if METHODS.contains(&last) {
                let framework = if func.kind() == "scoped_identifier" {
                    "actix"
                } else {
                    "axum"
                };
                out.push((
                    last.to_uppercase(),
                    first_arg.and_then(|a| handler_ref(a, src)),
                    framework,
                ));
            }
        }
        "field_expression" => {
            let (Some(value), Some(field)) = (
                func.child_by_field_name("value"),
                func.child_by_field_name("field"),
            ) else {
                return;
            };
            let field = node_text(field, src);
            let before = out.len();
            method_router(value, src, out);
            if field == "to" {
                if let Some(entry) = out[before..].last_mut() {
                    entry.1 = first_arg.and_then(|a| handler_ref(a, src));
                }
            } else if METHODS.contains(&field) && out.len() > before {
                let framework = out[before].2;
                out.push((
                    field.to_uppercase(),
                    first_arg.and_then(|a| handler_ref(a, src)),
                    framework,
                ));
            }
        }
        _ => {}
    }
}

fn handler_ref(n: Node<'_>, src: &[u8]) -> Option<HandlerRef> {
    match n.kind() {
        "identifier" => Some(HandlerRef::plain(node_text(n, src))),
        "scoped_identifier" => {
            let name = node_text(n.child_by_field_name("name")?, src);
            let qualifier = node_text(n.child_by_field_name("path")?, src);
            Some(HandlerRef::qualified(qualifier, name))
        }
        _ => None,
    }
}

fn attribute_routes(func: Node<'_>, src: &[u8], framework: &'static str, out: &mut Vec<RouteHit>) {
    let Some(name) = func.child_by_field_name("name").map(|n| node_text(n, src)) else {
        return;
    };
    let mut prev = func.prev_sibling();
    while let Some(sib) = prev {
        match sib.kind() {
            "attribute_item" => {
                let text = node_text(sib, src).trim();
                if let Some(caps) = ATTRIBUTE.captures(text) {
                    let verb = &caps[1];
                    let path = caps[2].split('?').next().unwrap_or("").to_string();
                    let methods: Vec<String> = if verb == "route" {
                        let listed: Vec<String> = ATTR_METHOD
                            .captures_iter(&caps[3])
                            .map(|c| c[1].to_uppercase())
                            .collect();
                        if listed.is_empty() {
                            vec![ANY_METHOD.to_string()]
                        } else {
                            listed
                        }
                    } else {
                        vec![verb.to_uppercase()]
                    };
                    for m in methods {
                        out.push(hit_at(
                            sib,
                            src,
                            &m,
                            path.clone(),
                            framework,
                            Some(HandlerRef::plain(name)),
                        ));
                    }
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        prev = sib.prev_sibling();
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{run, t, tuples};

    fn routes(src: &str) -> Vec<(String, String, Option<String>)> {
        tuples(&run("rust", "src/main.rs", src))
    }

    #[test]
    fn axum_route_with_bare_scoped_chained_and_closure_handlers() {
        let got = routes(
            "fn app() -> Router {\n    Router::new()\n        .route(\"/users\", get(list_users).post(handlers::create_user))\n        .route(\"/users/:id\", delete(|| async {}))\n        .route(\"/health\", get(health))\n}\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/users", Some("list_users")),
                t("POST", "/users", Some("handlers#create_user")),
                t("DELETE", "/users/:id", None),
                t("GET", "/health", Some("health")),
            ]
        );
    }

    #[test]
    fn axum_layers_are_looked_through() {
        let got = routes("fn a() { r.route(\"/x\", get(h).layer(L)); }\n");
        assert_eq!(got, vec![t("GET", "/x", Some("h"))]);
    }

    #[test]
    fn actix_route_with_web_method_to_handler() {
        let got = routes("fn a() { App::new().route(\"/\", web::get().to(index)); }\n");
        assert_eq!(got, vec![t("GET", "/", Some("index"))]);
    }

    #[test]
    fn actix_web_resource_with_route_links_and_direct_to() {
        let got = routes(
            "fn cfg(c: &mut ServiceConfig) {\n    c.service(web::resource(\"/a\").route(web::get().to(get_a)).route(web::post().to(post_a)));\n    c.service(web::resource(\"/b\").to(any_b));\n    c.route(\"/c\", web::put().to(put_c));\n}\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/a", Some("get_a")),
                t("POST", "/a", Some("post_a")),
                t("ANY", "/b", Some("any_b")),
                t("PUT", "/c", Some("put_c")),
            ]
        );
    }

    #[test]
    fn actix_attribute_macro_binds_the_following_function() {
        let got = routes(
            "use actix_web::get;\n#[get(\"/hello/{name}\")]\nasync fn hello(name: Path<String>) -> String { name.0 }\n\n#[actix_web::post(\"/echo\")]\n#[allow(dead_code)]\nasync fn echo() {}\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/hello/{name}", Some("hello")),
                t("POST", "/echo", Some("echo")),
            ]
        );
    }

    #[test]
    fn rocket_attribute_drops_the_query_template_and_route_macro_lists_methods() {
        let got = routes(
            "use rocket::get;\n#[get(\"/search?<q>\")]\nfn search(q: String) {}\n\n#[route(\"/multi\", method = \"GET\", method = \"POST\")]\nfn multi() {}\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/search", Some("search")),
                t("GET", "/multi", Some("multi")),
                t("POST", "/multi", Some("multi")),
            ]
        );
    }

    #[test]
    fn unrelated_attributes_and_route_calls_without_literal_paths_are_ignored() {
        let got = routes(
            "#[derive(Debug)]\nstruct S;\n#[test]\nfn t() {}\nfn a() { r.route(PATH, get(h)); r.route(\"nolead\", get(h)); }\n",
        );
        assert!(got.is_empty(), "{got:?}");
    }
}
