//! Rails `config/routes.rb` DSL: verbs, `match`, `root`, `resources`/`resource` (with `only`,
//! `except`, `controller`, `path`, nesting, `member`/`collection`), `namespace`, `scope`.
//!
//! Ported from codegraph's Rails reader (`src/resolution/frameworks/ruby.ts` in
//! colbymchenry/codegraph, MIT): the frame stack at L279-316, the RESTful action table at
//! L352, `only`/`except` at L20, `controller#action` refs resolved in `sch-graph`.

use super::{RouteHit, hit_at, join_path, node_text, string_value};
use sch_core::routes::{ANY_METHOD, HandlerRef};
use tree_sitter::Node;

const FRAMEWORK: &str = "rails";

pub(super) fn is_routes_file(rel_path: &str) -> bool {
    rel_path.ends_with("routes.rb") || rel_path.contains("config/routes/")
}

pub(super) fn extract(root: Node<'_>, src: &[u8]) -> Vec<RouteHit> {
    let mut out = Vec::new();
    walk_statements(root, src, &Ctx::default(), &mut out);
    out
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FrameKind {
    #[default]
    Block,
    Member,
    Collection,
}

#[derive(Clone, Default)]
struct Ctx {
    /// URL path accumulated from `namespace`/`scope`/nested resources.
    path: String,
    /// Controller path prefix from `namespace`/`scope module:`, e.g. `admin/`.
    module: String,
    kind: FrameKind,
    resource: Option<Resource>,
}

#[derive(Clone)]
struct Resource {
    controller: String,
    collection: String,
    member: String,
}

struct Args<'t> {
    positional: Vec<Node<'t>>,
    pairs: Vec<(String, Node<'t>)>,
    /// `get '/x' => 'c#a'`: the string key is the path, the value the target.
    arrow: Option<(String, Node<'t>)>,
}

fn parse_args<'t>(args: Option<Node<'t>>, src: &[u8]) -> Args<'t> {
    let mut out = Args {
        positional: Vec::new(),
        pairs: Vec::new(),
        arrow: None,
    };
    let Some(args) = args else {
        return out;
    };
    let mut cursor = args.walk();
    for child in args.named_children(&mut cursor) {
        if child.kind() != "pair" {
            out.positional.push(child);
            continue;
        }
        let (Some(key), Some(value)) = (
            child.child_by_field_name("key"),
            child.child_by_field_name("value"),
        ) else {
            continue;
        };
        if key.kind() == "string" {
            if let Some(path) = string_value(key, src) {
                out.arrow = Some((path, value));
            }
        } else {
            out.pairs.push((
                node_text(key, src).trim_start_matches(':').to_string(),
                value,
            ));
        }
    }
    out
}

impl<'t> Args<'t> {
    fn pair(&self, key: &str) -> Option<Node<'t>> {
        self.pairs.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }
}

fn symbol_or_string(n: Node<'_>, src: &[u8]) -> Option<String> {
    match n.kind() {
        "simple_symbol" => Some(node_text(n, src).trim_start_matches(':').to_string()),
        "string" => string_value(n, src),
        _ => None,
    }
}

/// Bare words in a value such as `%i[a b]`, `[:a, :b]` or `:a`.
fn words(n: Node<'_>, src: &[u8]) -> Vec<String> {
    let text = node_text(n, src);
    let text = text
        .strip_prefix("%i")
        .or_else(|| text.strip_prefix("%w"))
        .unwrap_or(text);
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Naive singularization for the nested `:user_id` segment (codegraph `ruby.ts` L346).
fn singularize(s: &str) -> String {
    if let Some(stem) = s.strip_suffix("ies") {
        format!("{stem}y")
    } else if s.ends_with("ss") || s.ends_with("us") {
        s.to_string()
    } else if let Some(stem) = s.strip_suffix("ses") {
        format!("{stem}s")
    } else {
        s.strip_suffix('s').unwrap_or(s).to_string()
    }
}

/// Naive pluralization: a singular `resource :profile` maps to the `profiles` controller
/// (codegraph `ruby.ts` L364).
fn pluralize(s: &str) -> String {
    let mut chars = s.chars().rev();
    let last = chars.next();
    let before = chars.next();
    if last == Some('y') && before.is_some_and(|c| !"aeiou".contains(c)) {
        format!("{}ies", &s[..s.len() - 1])
    } else if ["s", "x", "z", "ch", "sh"].iter().any(|e| s.ends_with(e)) {
        format!("{s}es")
    } else {
        format!("{s}s")
    }
}

fn statements<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "body_statement" | "block_body" => out.extend(statements(child)),
            "block_parameters" => {}
            _ => out.push(child),
        }
    }
    out
}

fn walk_statements(parent: Node<'_>, src: &[u8], ctx: &Ctx, out: &mut Vec<RouteHit>) {
    for stmt in statements(parent) {
        match stmt.kind() {
            "call" => handle_call(stmt, src, ctx, out),
            // `if`/`unless`/`case`/`begin` open a frame that inherits the current one.
            "if" | "unless" | "case" | "begin" | "then" | "else" | "elsif" | "when" => {
                walk_statements(stmt, src, ctx, out)
            }
            _ => {}
        }
    }
}

fn handle_call(call: Node<'_>, src: &[u8], ctx: &Ctx, out: &mut Vec<RouteHit>) {
    let Some(method) = call.child_by_field_name("method") else {
        return;
    };
    let name = node_text(method, src);
    let has_receiver = call.child_by_field_name("receiver").is_some();
    let args = parse_args(call.child_by_field_name("arguments"), src);
    let block = call.child_by_field_name("block");
    match name {
        _ if has_receiver && name != "draw" => {
            if let Some(b) = block {
                walk_statements(b, src, ctx, out);
            }
        }
        "namespace" => {
            let (Some(b), Some(seg)) = (
                block,
                args.positional
                    .first()
                    .and_then(|n| symbol_or_string(*n, src)),
            ) else {
                return;
            };
            let path_seg = args
                .pair("path")
                .and_then(|n| symbol_or_string(n, src))
                .unwrap_or_else(|| seg.clone());
            let inner = Ctx {
                path: join_path(&ctx.path, &path_seg),
                module: format!("{}{seg}/", ctx.module),
                kind: FrameKind::Block,
                resource: ctx.resource.clone(),
            };
            walk_statements(b, src, &inner, out);
        }
        "scope" => {
            let Some(b) = block else { return };
            let mut inner = Ctx {
                kind: FrameKind::Block,
                ..ctx.clone()
            };
            let path = args
                .positional
                .first()
                .and_then(|n| symbol_or_string(*n, src))
                .or_else(|| args.pair("path").and_then(|n| symbol_or_string(n, src)));
            if let Some(p) = path {
                inner.path = join_path(&ctx.path, &p);
            }
            if let Some(m) = args.pair("module").and_then(|n| symbol_or_string(n, src)) {
                inner.module = format!("{}{m}/", ctx.module);
            }
            walk_statements(b, src, &inner, out);
        }
        "resources" | "resource" => resources(call, src, ctx, &args, name == "resource", out),
        "member" | "collection" => {
            let Some(b) = block else { return };
            let inner = Ctx {
                kind: if name == "member" {
                    FrameKind::Member
                } else {
                    FrameKind::Collection
                },
                ..ctx.clone()
            };
            walk_statements(b, src, &inner, out);
        }
        "root" => root(call, src, ctx, &args, out),
        "get" | "post" | "put" | "patch" | "delete" | "match" => {
            verb(call, src, ctx, &args, name, out);
        }
        // `draw`, `constraints`, `defaults`, `authenticate`, ... : every other `do` block
        // inherits the enclosing frame.
        _ => {
            if let Some(b) = block {
                walk_statements(b, src, ctx, out);
            }
        }
    }
}

fn root(call: Node<'_>, src: &[u8], ctx: &Ctx, args: &Args<'_>, out: &mut Vec<RouteHit>) {
    let target = args.positional.first().copied().or_else(|| args.pair("to"));
    let handler = target.and_then(|n| handler_from_target(n, src, &ctx.module));
    out.push(hit_at(
        call,
        src,
        "GET",
        join_path(&ctx.path, ""),
        FRAMEWORK,
        handler,
    ));
}

/// `'users#show'` -> handler `users#show` under the current controller module.
fn handler_from_target(n: Node<'_>, src: &[u8], module: &str) -> Option<HandlerRef> {
    let text = string_value(n, src)?;
    let (controller, action) = text.split_once('#')?;
    if controller.is_empty() || action.is_empty() {
        return None;
    }
    Some(HandlerRef::qualified(
        format!("{module}{controller}"),
        action,
    ))
}

fn resources(
    call: Node<'_>,
    src: &[u8],
    ctx: &Ctx,
    args: &Args<'_>,
    singular: bool,
    out: &mut Vec<RouteHit>,
) {
    // `only` wins over `except`, as in the reference.
    let only = args.pair("only").map(|n| words(n, src));
    let except = args.pair("except").map(|n| words(n, src));
    let controller_opt = args
        .pair("controller")
        .and_then(|n| symbol_or_string(n, src));
    let path_opt = args.pair("path").and_then(|n| symbol_or_string(n, src));
    for name_node in &args.positional {
        let Some(name) = symbol_or_string(*name_node, src) else {
            continue;
        };
        let controller_name = match (&controller_opt, singular) {
            (Some(c), _) => c.clone(),
            (None, true) => pluralize(&name),
            (None, false) => name.clone(),
        };
        let controller = format!("{}{controller_name}", ctx.module);
        let collection = join_path(&ctx.path, path_opt.as_deref().unwrap_or(&name));
        let member = if singular {
            collection.clone()
        } else {
            format!("{collection}/:id")
        };
        let mut actions: Vec<(&str, &str, String)> = Vec::new();
        if !singular {
            actions.push(("index", "GET", collection.clone()));
        }
        actions.push(("create", "POST", collection.clone()));
        actions.push(("new", "GET", format!("{collection}/new")));
        actions.push(("show", "GET", member.clone()));
        actions.push(("edit", "GET", format!("{member}/edit")));
        actions.push(("update", "PATCH", member.clone()));
        actions.push(("destroy", "DELETE", member.clone()));
        for (action, http, path) in actions {
            let allowed = match (&only, &except) {
                (Some(o), _) => o.iter().any(|a| a == action),
                (None, Some(e)) => !e.iter().any(|a| a == action),
                (None, None) => true,
            };
            if allowed {
                out.push(hit_at(
                    call,
                    src,
                    http,
                    path,
                    FRAMEWORK,
                    Some(HandlerRef::qualified(controller.clone(), action)),
                ));
            }
        }
        if let Some(block) = call.child_by_field_name("block") {
            let nested_path = if singular {
                collection.clone()
            } else {
                format!("{collection}/:{}_id", singularize(&name))
            };
            let inner = Ctx {
                path: nested_path,
                module: ctx.module.clone(),
                kind: FrameKind::Block,
                resource: Some(Resource {
                    controller: controller.clone(),
                    collection: collection.clone(),
                    member: member.clone(),
                }),
            };
            walk_statements(block, src, &inner, out);
        }
    }
}

fn verb(
    call: Node<'_>,
    src: &[u8],
    ctx: &Ctx,
    args: &Args<'_>,
    verb: &str,
    out: &mut Vec<RouteHit>,
) {
    let first = args.positional.first().copied();
    let rel_path = args
        .arrow
        .as_ref()
        .map(|(p, _)| p.clone())
        .or_else(|| first.and_then(|n| symbol_or_string(n, src)));
    let Some(rel_path) = rel_path else {
        return;
    };
    let method = if verb == "match" {
        ANY_METHOD.to_string()
    } else {
        verb.to_uppercase()
    };
    let target = args
        .arrow
        .as_ref()
        .map(|(_, v)| *v)
        .or_else(|| args.pair("to"));
    let bare_action = rel_path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let (path, handler) = if let Some(t) = target {
        let base = match (ctx.kind, &ctx.resource) {
            (FrameKind::Member, Some(r)) => r.member.clone(),
            (FrameKind::Collection, Some(r)) => r.collection.clone(),
            _ => ctx.path.clone(),
        };
        (
            join_path(&base, &rel_path),
            handler_from_target(t, src, &ctx.module),
        )
    } else if let (Some(res), true) = (&ctx.resource, bare_action) {
        // `get :preview` inside `resources`: a member action, or a collection one inside
        // `collection do`.
        let base = if ctx.kind == FrameKind::Collection {
            &res.collection
        } else {
            &res.member
        };
        let action = args
            .pair("action")
            .and_then(|n| symbol_or_string(n, src))
            .unwrap_or_else(|| rel_path.clone())
            .replace('-', "_");
        (
            join_path(base, &rel_path),
            Some(HandlerRef::qualified(res.controller.clone(), action)),
        )
    } else {
        (join_path(&ctx.path, &rel_path), None)
    };
    out.push(hit_at(call, src, &method, path, FRAMEWORK, handler));
}

#[cfg(test)]
mod tests {
    use super::super::tests::{run, t, tuples};

    fn routes(src: &str) -> Vec<(String, String, Option<String>)> {
        tuples(&run("ruby", "config/routes.rb", src))
    }

    fn draw(body: &str) -> Vec<(String, String, Option<String>)> {
        routes(&format!("Rails.application.routes.draw do\n{body}\nend\n"))
    }

    #[test]
    fn verbs_with_to_and_root() {
        let got = draw(
            "  get '/users', to: 'users#index'\n  post 'users' => 'users#create'\n  root 'home#index'",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/users", Some("users#index")),
                t("POST", "/users", Some("users#create")),
                t("GET", "/", Some("home#index")),
            ]
        );
    }

    #[test]
    fn root_with_to_keyword() {
        assert_eq!(
            draw("  root to: 'welcome#show'"),
            vec![t("GET", "/", Some("welcome#show"))]
        );
    }

    #[test]
    fn resources_expand_to_seven_actions_and_honor_only_except() {
        let all = draw("  resources :photos");
        assert_eq!(all.len(), 7);
        assert!(all.contains(&t("GET", "/photos/:id/edit", Some("photos#edit"))));
        assert!(all.contains(&t("PATCH", "/photos/:id", Some("photos#update"))));
        assert!(!all.iter().any(|r| r.0 == "PUT"), "update is PATCH only");
        let only = draw("  resources :photos, only: [:index, :show]");
        assert_eq!(
            only,
            vec![
                t("GET", "/photos", Some("photos#index")),
                t("GET", "/photos/:id", Some("photos#show")),
            ]
        );
        assert_eq!(
            draw("  resources :photos, except: %i[destroy update new edit create]").len(),
            2
        );
        assert_eq!(
            draw("  resources :photos, only: :index, except: :index").len(),
            1,
            "only wins over except"
        );
    }

    #[test]
    fn singular_resource_has_no_index_and_pluralizes_the_controller() {
        let got = draw(
            "  resource :profile, only: [:show, :update]\n  resource :category, only: [:show]",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/profile", Some("profiles#show")),
                t("PATCH", "/profile", Some("profiles#update")),
                t("GET", "/category", Some("categories#show")),
            ]
        );
    }

    #[test]
    fn namespace_prefixes_path_and_controller_module_and_honors_path_option() {
        let got = draw(
            "  namespace :admin do\n    resources :users, only: [:index]\n    get 'stats', to: 'dashboard#stats'\n  end\n  namespace :api, path: 'v2' do\n    get 'ping', to: 'health#ping'\n  end",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/admin/users", Some("admin/users#index")),
                t("GET", "/admin/stats", Some("admin/dashboard#stats")),
                t("GET", "/v2/ping", Some("api/health#ping")),
            ]
        );
    }

    #[test]
    fn nested_resources_member_and_collection_blocks() {
        let got = draw(
            "  resources :users, only: [:show] do\n    resources :posts, only: [:index]\n    member do\n      get :preview\n    end\n    collection do\n      get :search\n    end\n    get :stats\n  end",
        );
        assert_eq!(
            got,
            vec![
                t("GET", "/users/:id", Some("users#show")),
                t("GET", "/users/:user_id/posts", Some("posts#index")),
                t("GET", "/users/:id/preview", Some("users#preview")),
                t("GET", "/users/search", Some("users#search")),
                t("GET", "/users/:id/stats", Some("users#stats")),
            ]
        );
    }

    #[test]
    fn scope_path_and_module_apply() {
        let got =
            draw("  scope '/api', module: 'v1' do\n    get '/ping', to: 'health#ping'\n  end");
        assert_eq!(got, vec![t("GET", "/api/ping", Some("v1/health#ping"))]);
    }

    #[test]
    fn other_blocks_are_transparent_and_match_is_any() {
        let got = draw(
            "  constraints(subdomain: 'api') do\n    match '/hook', to: 'hooks#recv', via: [:get, :post]\n  end",
        );
        assert_eq!(got, vec![t("ANY", "/hook", Some("hooks#recv"))]);
    }

    #[test]
    fn non_string_target_has_no_handler() {
        let got = draw("  get '/old', to: redirect('/new')\n  get '/bare'");
        assert_eq!(got, vec![t("GET", "/old", None), t("GET", "/bare", None)]);
    }

    #[test]
    fn only_routes_files_are_scanned() {
        let hits = run("ruby", "app/models/user.rb", "get '/x', to: 'a#b'\n");
        assert!(hits.is_empty());
    }
}
