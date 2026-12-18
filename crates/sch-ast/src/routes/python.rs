//! Django `path()/re_path()` URL confs, DRF `router.register`, and Flask/FastAPI routes
//! (decorators, Flask-RESTful `add_resource`, `add_url_rule`).
//!
//! Ported from codegraph's Python readers (`src/resolution/frameworks/python.ts` in
//! colbymchenry/codegraph, MIT): Django L72-110, DRF register L112-140, decorator routes L432,
//! Flask-RESTful L500, `add_url_rule` L545.

use super::{RouteHit, collect, each, hit_at, join_path, node_text, string_value, walk};
use sch_core::routes::{ANY_METHOD, HandlerRef, is_http_method};
use std::collections::HashMap;
use tree_sitter::Node;

pub(super) fn extract(root: Node<'_>, src: &[u8], source: &str, rel_path: &str) -> Vec<RouteHit> {
    let mut out = Vec::new();
    let nodes = collect(root, &["call", "decorated_definition", "assignment"]);
    if rel_path.ends_with("urls.py") || source.contains("urlpatterns") {
        django(&nodes, src, &mut out);
    }
    decorator_routes(&nodes, src, source, &mut out);
    registered_routes(&nodes, src, &mut out);
    out.sort_by_key(|h| h.byte_start);
    out
}

fn keyword<'t>(call: Node<'t>, src: &[u8], key: &str) -> Option<Node<'t>> {
    let args = call.child_by_field_name("arguments")?;
    let mut cursor = args.walk();
    args.named_children(&mut cursor).find_map(|c| {
        (c.kind() == "keyword_argument"
            && c.child_by_field_name("name")
                .is_some_and(|n| node_text(n, src) == key))
        .then(|| c.child_by_field_name("value"))
        .flatten()
    })
}

fn positional_args<'t>(call: Node<'t>) -> Vec<Node<'t>> {
    let Some(args) = call.child_by_field_name("arguments") else {
        return Vec::new();
    };
    let mut cursor = args.walk();
    args.named_children(&mut cursor)
        .filter(|c| !matches!(c.kind(), "keyword_argument" | "comment"))
        .collect()
}

fn django(nodes: &[Node<'_>], src: &[u8], out: &mut Vec<RouteHit>) {
    each(nodes, &mut |n| {
        if n.kind() != "call" {
            return;
        }
        let Some(func) = n.child_by_field_name("function") else {
            return;
        };
        let name = node_text(func, src);
        if !matches!(name, "path" | "re_path" | "url") {
            return;
        }
        let args = positional_args(n);
        let (Some(first), Some(view)) = (args.first(), args.get(1)) else {
            return;
        };
        let Some(raw) = string_value(*first, src) else {
            return;
        };
        if is_include(*view, src) {
            return;
        }
        let path = if name == "path" {
            join_path("", &raw)
        } else {
            let trimmed = raw.trim_start_matches('^').trim_end_matches('$');
            join_path("", trimmed)
        };
        out.push(hit_at(
            n,
            src,
            ANY_METHOD,
            path,
            "django",
            view_handler(*view, src),
        ));
    });
}

fn is_include(view: Node<'_>, src: &[u8]) -> bool {
    view.kind() == "call"
        && view
            .child_by_field_name("function")
            .is_some_and(|f| node_text(f, src) == "include")
}

/// Handler named by a Django view argument: `index`, `views.index`, `View.as_view()`,
/// `views.View.as_view(...)`. Lambdas and other expressions yield `None`.
fn view_handler(view: Node<'_>, src: &[u8]) -> Option<HandlerRef> {
    match view.kind() {
        "identifier" => Some(HandlerRef::plain(node_text(view, src))),
        "attribute" => dotted_ref(view, src),
        "call" => {
            let func = view.child_by_field_name("function")?;
            if func.kind() == "attribute"
                && func
                    .child_by_field_name("attribute")
                    .is_some_and(|a| node_text(a, src) == "as_view")
            {
                let target = func.child_by_field_name("object")?;
                return match target.kind() {
                    "identifier" => Some(HandlerRef::plain(node_text(target, src))),
                    "attribute" => dotted_ref(target, src),
                    _ => None,
                };
            }
            None
        }
        _ => None,
    }
}

fn dotted_ref(attr: Node<'_>, src: &[u8]) -> Option<HandlerRef> {
    let object = attr.child_by_field_name("object")?;
    let name = node_text(attr.child_by_field_name("attribute")?, src);
    let qualifier = node_text(object, src);
    if qualifier.is_empty() || qualifier.contains(['(', ' ', '[']) {
        return None;
    }
    Some(HandlerRef::qualified(qualifier, name))
}

fn string_items(n: Node<'_>, src: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    walk(n, &mut |s| {
        if s.kind() == "string"
            && let Some(v) = string_value(s, src)
        {
            out.push(v);
        }
    });
    out
}

/// `router.register(r'articles', ArticleViewSet)` (DRF), `api.add_resource(Cls, '/p', ...)`
/// (Flask-RESTful), and `bp.add_url_rule('/p', 'n', view_func=View.as_view('n'))` or a wrapper
/// handing a list of paths and a `view_func=`.
fn registered_routes(nodes: &[Node<'_>], src: &[u8], out: &mut Vec<RouteHit>) {
    each(nodes, &mut |n| {
        if n.kind() != "call" {
            return;
        }
        let Some(func) = n.child_by_field_name("function") else {
            return;
        };
        let attr = if func.kind() == "attribute" {
            func.child_by_field_name("attribute")
                .map(|a| node_text(a, src))
                .unwrap_or("")
        } else {
            ""
        };
        let args = positional_args(n);
        if attr == "register" {
            drf_register(n, src, &args, out);
        } else if attr.starts_with("add") && attr.ends_with("esource") {
            flask_restful(n, src, &args, out);
        } else if attr == "add_url_rule" || keyword(n, src, "view_func").is_some() {
            flask_url_rule(n, src, &args, attr == "add_url_rule", out);
        }
    });
}

fn drf_register(call: Node<'_>, src: &[u8], args: &[Node<'_>], out: &mut Vec<RouteHit>) {
    let (Some(prefix), Some(view)) = (
        args.first().and_then(|a| string_value(*a, src)),
        args.get(1),
    ) else {
        return;
    };
    let name = node_text(*view, src)
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_string();
    if !(name.ends_with("View") || name.ends_with("ViewSet")) {
        return;
    }
    let prefix = prefix.trim_start_matches('^').trim_end_matches('$');
    let prefix = prefix.strip_suffix('/').unwrap_or(prefix);
    out.push(hit_at(
        call,
        src,
        "VIEWSET",
        join_path("", prefix),
        "drf",
        Some(HandlerRef::plain(name)),
    ));
}

fn flask_restful(call: Node<'_>, src: &[u8], args: &[Node<'_>], out: &mut Vec<RouteHit>) {
    let Some(class) = args.first().filter(|a| a.kind() == "identifier") else {
        return;
    };
    for path in args[1..].iter().filter_map(|a| string_value(*a, src)) {
        out.push(hit_at(
            call,
            src,
            ANY_METHOD,
            join_path("", &path),
            "flask",
            Some(HandlerRef::plain(node_text(*class, src))),
        ));
    }
}

fn flask_url_rule(
    call: Node<'_>,
    src: &[u8],
    args: &[Node<'_>],
    is_rule: bool,
    out: &mut Vec<RouteHit>,
) {
    let paths: Vec<String> = if is_rule {
        args.first()
            .and_then(|a| string_value(*a, src))
            .or_else(|| keyword(call, src, "rule").and_then(|a| string_value(a, src)))
            .into_iter()
            .collect()
    } else {
        ["routes", "rules", "urls", "paths"]
            .iter()
            .find_map(|k| keyword(call, src, k))
            .or_else(|| args.iter().copied().find(|a| a.kind() == "list"))
            .map(|l| string_items(l, src))
            .unwrap_or_default()
    };
    let paths: Vec<String> = paths.into_iter().filter(|p| p.starts_with('/')).collect();
    let view = keyword(call, src, "view_func")
        .or_else(|| if is_rule { args.get(2).copied() } else { None });
    let (Some(view), false) = (view, paths.is_empty()) else {
        return;
    };
    let class_view = view.kind() == "call"
        && view
            .child_by_field_name("function")
            .and_then(|f| f.child_by_field_name("attribute"))
            .is_some_and(|a| node_text(a, src) == "as_view");
    let target = if class_view {
        view.child_by_field_name("function")
            .and_then(|f| f.child_by_field_name("object"))
    } else {
        Some(view)
    };
    let Some(target) = target.filter(|t| matches!(t.kind(), "identifier" | "attribute")) else {
        return;
    };
    let handler = HandlerRef::plain(node_text(target, src).rsplit('.').next().unwrap_or(""));
    let methods: Vec<String> = match keyword(call, src, "methods") {
        Some(m) => string_items(m, src)
            .into_iter()
            .map(|v| v.to_uppercase())
            .collect(),
        None if class_view => vec![ANY_METHOD.to_string()],
        None => vec!["GET".to_string()],
    };
    for path in &paths {
        for m in &methods {
            out.push(hit_at(
                call,
                src,
                m,
                join_path("", path),
                "flask",
                Some(handler.clone()),
            ));
        }
    }
}

const DECORATOR_VERBS: [&str; 9] = [
    "get",
    "post",
    "put",
    "delete",
    "patch",
    "head",
    "options",
    "route",
    "api_route",
];

fn router_prefixes(nodes: &[Node<'_>], src: &[u8]) -> HashMap<String, String> {
    let mut prefixes = HashMap::new();
    each(nodes, &mut |n| {
        if n.kind() != "assignment" {
            return;
        }
        let (Some(left), Some(right)) = (
            n.child_by_field_name("left"),
            n.child_by_field_name("right"),
        ) else {
            return;
        };
        if left.kind() != "identifier" || right.kind() != "call" {
            return;
        }
        let ctor = right
            .child_by_field_name("function")
            .map(|f| node_text(f, src))
            .unwrap_or("");
        let ctor = ctor.rsplit('.').next().unwrap_or(ctor);
        let key = match ctor {
            "APIRouter" => "prefix",
            "Blueprint" => "url_prefix",
            _ => return,
        };
        if let Some(prefix) = keyword(right, src, key).and_then(|v| string_value(v, src)) {
            prefixes.insert(node_text(left, src).to_string(), prefix);
        }
    });
    prefixes
}

fn decorator_routes(nodes: &[Node<'_>], src: &[u8], source: &str, out: &mut Vec<RouteHit>) {
    let prefixes = router_prefixes(nodes, src);
    let fastapi = source.to_ascii_lowercase().contains("fastapi");
    each(nodes, &mut |n| {
        if n.kind() != "decorated_definition" {
            return;
        }
        let Some(def) = n.child_by_field_name("definition") else {
            return;
        };
        if def.kind() != "function_definition" {
            return;
        }
        let Some(fn_name) = def.child_by_field_name("name").map(|x| node_text(x, src)) else {
            return;
        };
        let mut cursor = n.walk();
        for dec in n.children(&mut cursor).filter(|c| c.kind() == "decorator") {
            let Some(call) = dec.named_child(0).filter(|c| c.kind() == "call") else {
                continue;
            };
            let Some(func) = call
                .child_by_field_name("function")
                .filter(|f| f.kind() == "attribute")
            else {
                continue;
            };
            let (Some(object), Some(verb)) = (
                func.child_by_field_name("object"),
                func.child_by_field_name("attribute"),
            ) else {
                continue;
            };
            let verb = node_text(verb, src);
            if !DECORATOR_VERBS.contains(&verb) {
                continue;
            }
            let Some(raw) = positional_args(call)
                .first()
                .and_then(|a| string_value(*a, src))
                .or_else(|| keyword(call, src, "path").and_then(|a| string_value(a, src)))
            else {
                continue;
            };
            if !(raw.is_empty() || raw.starts_with('/')) {
                continue;
            }
            let prefix = prefixes
                .get(node_text(object, src))
                .map_or("", String::as_str);
            let path = join_path(prefix, &raw);
            let methods: Vec<String> = if matches!(verb, "route" | "api_route") {
                let listed = keyword(call, src, "methods").map(|m| {
                    let mut found = Vec::new();
                    walk(m, &mut |s| {
                        if s.kind() == "string"
                            && let Some(v) = string_value(s, src)
                            && is_http_method(&v)
                        {
                            found.push(v.to_uppercase());
                        }
                    });
                    found
                });
                match listed {
                    Some(m) if !m.is_empty() => m,
                    _ => vec!["GET".to_string()],
                }
            } else {
                vec![verb.to_uppercase()]
            };
            let framework = if fastapi { "fastapi" } else { "flask" };
            for m in methods {
                out.push(hit_at(
                    dec,
                    src,
                    &m,
                    path.clone(),
                    framework,
                    Some(HandlerRef::plain(fn_name)),
                ));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::tests::{run, t, tuples};

    fn routes(file: &str, src: &str) -> Vec<(String, String, Option<String>)> {
        tuples(&run("python", file, src))
    }

    #[test]
    fn django_path_and_re_path_with_function_and_class_views() {
        let got = routes(
            "app/urls.py",
            "from django.urls import path, re_path, include\nfrom . import views\nurlpatterns = [\n    path('users/', views.user_list),\n    path('users/<int:pk>/', views.UserDetail.as_view(), name='d'),\n    re_path(r'^legacy/$', legacy_view),\n    path('api/', include('api.urls')),\n    path('x/', lambda r: None),\n]\n",
        );
        assert_eq!(
            got,
            vec![
                t("ANY", "/users/", Some("views#user_list")),
                t("ANY", "/users/<int:pk>/", Some("views#UserDetail")),
                t("ANY", "/legacy/", Some("legacy_view")),
                t("ANY", "/x/", None),
            ]
        );
    }

    #[test]
    fn django_as_view_on_bare_class() {
        let got = routes(
            "urls.py",
            "urlpatterns = [path('a/', HomeView.as_view())]\n",
        );
        assert_eq!(got, vec![t("ANY", "/a/", Some("HomeView"))]);
    }

    #[test]
    fn flask_route_methods_default_get_and_expand() {
        let got = routes(
            "app.py",
            "from flask import Flask\napp = Flask(__name__)\n\n@app.route('/')\ndef index():\n    pass\n\n@app.route('/items', methods=['GET', 'POST'])\ndef items():\n    pass\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/", Some("index")),
                t("GET", "/items", Some("items")),
                t("POST", "/items", Some("items")),
            ]
        );
    }

    #[test]
    fn fastapi_verb_decorators_with_router_prefix() {
        let got = routes(
            "api.py",
            "from fastapi import APIRouter\nrouter = APIRouter(prefix='/v1')\n\n@router.get('/users/{uid}')\nasync def get_user(uid):\n    pass\n\n@router.post('/users')\nasync def make_user():\n    pass\n",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/v1/users/{uid}", Some("get_user")),
                t("POST", "/v1/users", Some("make_user")),
            ]
        );
    }

    #[test]
    fn flask_blueprint_url_prefix_is_applied() {
        let got = routes(
            "bp.py",
            "bp = Blueprint('b', __name__, url_prefix='/admin')\n\n@bp.get('/panel')\ndef panel():\n    pass\n",
        );
        assert_eq!(got, vec![t("GET", "/admin/panel", Some("panel"))]);
    }

    #[test]
    fn non_route_decorators_and_non_path_args_are_ignored() {
        let got = routes(
            "x.py",
            "@cache.get('key')\ndef a():\n    pass\n\n@app.get(PATH)\ndef b():\n    pass\n",
        );
        assert!(got.is_empty());
    }

    #[test]
    fn drf_router_register_emits_viewset_routes_for_view_classes_only() {
        let got = routes(
            "urls.py",
            "router = DefaultRouter()
router.register(r'articles', ArticleViewSet)
router.register('^tags/$', views.TagView)
admin.site.register(Model, ModelAdmin)
router.register('x', Plain)
",
        );
        assert_eq!(
            got,
            vec![
                t("VIEWSET", "/articles", Some("ArticleViewSet")),
                t("VIEWSET", "/tags", Some("TagView")),
            ]
        );
    }

    #[test]
    fn flask_restful_add_resource_is_any_for_each_path() {
        let got = routes(
            "api.py",
            "api.add_resource(UserResource, '/users', '/people')
",
        );
        assert_eq!(
            got,
            vec![
                t("ANY", "/users", Some("UserResource")),
                t("ANY", "/people", Some("UserResource")),
            ]
        );
    }

    #[test]
    fn add_url_rule_function_class_view_and_wrapper() {
        let got = routes(
            "views.py",
            "bp.add_url_rule('/ping', 'ping', ping_view)
bp.add_url_rule('/users', view_func=UserView.as_view('users'))
bp.add_url_rule('/both', 'b', both, methods=['GET', 'POST'])
register_view(auth, routes=['/login'], view_func=Login.as_view('login'))
",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/ping", Some("ping_view")),
                t("ANY", "/users", Some("UserView")),
                t("GET", "/both", Some("both")),
                t("POST", "/both", Some("both")),
                t("ANY", "/login", Some("Login")),
            ]
        );
    }
}
