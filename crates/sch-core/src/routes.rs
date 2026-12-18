//! Shared encoding of web-framework route nodes.
//!
//! A route is stored as a symbol of kind [`ROUTE_KIND`] named `"METHOD /path"`. The handler
//! it binds travels through the edge-hint table as a `Route`-kind hint whose destination is
//! the string produced by [`encode_route_hint`].

pub const ROUTE_KIND: &str = "route";
pub const ANY_METHOD: &str = "ANY";
pub const HTTP_METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

pub fn is_http_method(s: &str) -> bool {
    HTTP_METHODS.iter().any(|m| m.eq_ignore_ascii_case(s))
}

/// Reference to the code that handles a route: `name`, or `qualifier#name` when the handler is
/// reached through a class, module, or namespace (`UsersController#show`, `views#index`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandlerRef {
    pub qualifier: Option<String>,
    pub name: String,
}

impl HandlerRef {
    pub fn plain(name: impl Into<String>) -> Self {
        Self {
            qualifier: None,
            name: name.into(),
        }
    }

    pub fn qualified(qualifier: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            qualifier: Some(qualifier.into()),
            name: name.into(),
        }
    }

    pub fn encode(&self) -> String {
        match &self.qualifier {
            Some(q) => format!("{q}#{}", self.name),
            None => self.name.clone(),
        }
    }

    pub fn decode(s: &str) -> Option<Self> {
        if s.is_empty() {
            return None;
        }
        match s.rsplit_once('#') {
            Some((q, n)) if !q.is_empty() && !n.is_empty() => Some(Self::qualified(q, n)),
            Some(_) => None,
            None => Some(Self::plain(s)),
        }
    }
}

pub fn route_symbol_name(method: &str, path: &str) -> String {
    format!("{method} {path}")
}

/// Name for a second route that would otherwise collide with an earlier one in the same file.
pub fn disambiguated_route_name(base: &str, line: u32) -> String {
    format!("{base}@L{line}")
}

/// Splits a route symbol name back into `(method, path)`, dropping a `@L<line>` disambiguator.
pub fn split_route_name(name: &str) -> Option<(String, String)> {
    let base = match name.rfind("@L") {
        Some(i)
            if name[i + 2..].chars().all(|c| c.is_ascii_digit()) && i + 2 < name.len() =>
        {
            &name[..i]
        }
        _ => name,
    };
    let (method, path) = base.split_once(' ')?;
    if method.is_empty() || path.is_empty() {
        return None;
    }
    Some((method.to_string(), path.to_string()))
}

/// Destination string of a route edge hint: `framework:handler_ref` (empty ref = none found).
pub fn encode_route_hint(framework: &str, handler: Option<&HandlerRef>) -> String {
    format!(
        "{framework}:{}",
        handler.map(HandlerRef::encode).unwrap_or_default()
    )
}

pub fn decode_route_hint(s: &str) -> Option<(String, Option<HandlerRef>)> {
    let (framework, rest) = s.split_once(':')?;
    if framework.is_empty() {
        return None;
    }
    Some((framework.to_string(), HandlerRef::decode(rest)))
}

/// `/prefix` + `rel` with exactly one slash between and a leading slash; `rel` empty keeps
/// `prefix`. A trailing slash on `rel` is preserved (Django distinguishes it).
pub fn join_path(prefix: &str, rel: &str) -> String {
    let rel = rel.trim_start_matches('/');
    let base = prefix.trim_end_matches('/');
    let joined = if rel.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{rel}")
    };
    if joined.is_empty() {
        return "/".to_string();
    }
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    }
}

/// `src_name` of an edge hint recording that a router file is mounted under a URL prefix
/// (`app.use('/api', usersRouter)`); the hint's destination is `framework:<module stem>`.
const MOUNT_MARK: &str = "@mount ";

pub fn mount_hint_source(prefix: &str) -> String {
    format!("{MOUNT_MARK}{prefix}")
}

pub fn decode_mount_hint_source(src_name: &str) -> Option<&str> {
    src_name.strip_prefix(MOUNT_MARK)
}

/// A module file path without its JS/TS extension and trailing `/index`, so `routes/users.js`
/// and `routes/users/index.ts` both name the module `routes/users`.
pub fn module_stem_of_file(path: &str) -> String {
    let mut stem = path;
    for ext in [".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx"] {
        if let Some(rest) = stem.strip_suffix(ext) {
            stem = rest;
            break;
        }
    }
    let stem = stem.strip_suffix("/index").unwrap_or(stem);
    if stem == "index" { "" } else { stem }.to_string()
}

/// Lower-cased non-empty path segments of a URL or route template.
pub fn url_segments(path: &str) -> Vec<String> {
    let path = path.split(['?', '#']).next().unwrap_or("");
    path.to_ascii_lowercase()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// A template segment standing for any single concrete segment, in the notations of the
/// supported frameworks: `{id}`, `:id`, `<int:pk>`, `[id]`.
pub fn is_param_segment(seg: &str) -> bool {
    (seg.starts_with('{') && seg.ends_with('}'))
        || (seg.starts_with('<') && seg.ends_with('>'))
        || (seg.starts_with('[') && seg.ends_with(']'))
        || (seg.starts_with(':') && seg.len() > 1)
}

/// Whether a concrete request method may reach a route's method: `ANY` on either side matches.
pub fn verb_compatible(call_method: &str, route_method: &str) -> bool {
    call_method.eq_ignore_ascii_case(ANY_METHOD)
        || route_method.eq_ignore_ascii_case(ANY_METHOD)
        || call_method.eq_ignore_ascii_case(route_method)
}

/// Segment-wise match of a concrete URL path against a route template: a parameter segment
/// matches exactly one concrete segment, everything else must be equal.
pub fn url_matches_template(url: &str, template: &str) -> bool {
    let call = url_segments(url);
    let tpl = url_segments(template);
    call.len() == tpl.len()
        && call
            .iter()
            .zip(&tpl)
            .all(|(c, t)| is_param_segment(t) || c == t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handler_ref_round_trips_plain_and_qualified() {
        for r in [
            HandlerRef::plain("list_users"),
            HandlerRef::qualified("Admin::UsersController", "show"),
            HandlerRef::qualified("views", "UserView"),
        ] {
            assert_eq!(HandlerRef::decode(&r.encode()), Some(r));
        }
        assert_eq!(HandlerRef::decode(""), None);
        assert_eq!(HandlerRef::decode("#x"), None);
        assert_eq!(HandlerRef::decode("x#"), None);
    }

    #[test]
    fn route_hint_round_trips_with_and_without_handler() {
        let h = HandlerRef::qualified("UsersController", "show");
        let enc = encode_route_hint("rails", Some(&h));
        assert_eq!(enc, "rails:UsersController#show");
        assert_eq!(decode_route_hint(&enc), Some(("rails".into(), Some(h))));
        let none = encode_route_hint("express", None);
        assert_eq!(decode_route_hint(&none), Some(("express".into(), None)));
        assert_eq!(decode_route_hint("nocolon"), None);
        assert_eq!(decode_route_hint(":x"), None);
    }

    #[test]
    fn split_route_name_handles_disambiguator_and_junk() {
        assert_eq!(
            split_route_name("GET /users/:id"),
            Some(("GET".into(), "/users/:id".into()))
        );
        let dis = disambiguated_route_name("GET /users", 12);
        assert_eq!(dis, "GET /users@L12");
        assert_eq!(
            split_route_name(&dis),
            Some(("GET".into(), "/users".into()))
        );
        assert_eq!(
            split_route_name("GET /a@Lx"),
            Some(("GET".into(), "/a@Lx".into()))
        );
        assert_eq!(split_route_name("nospace"), None);
        assert_eq!(split_route_name("GET "), None);
    }

    #[test]
    fn http_method_check_is_case_insensitive_and_excludes_any() {
        assert!(is_http_method("get"));
        assert!(is_http_method("DELETE"));
        assert!(!is_http_method("ANY"));
        assert!(!is_http_method("connect"));
    }

    #[test]
    fn url_matching_is_segmentwise_with_framework_param_notations() {
        assert!(url_matches_template("/users/42", "/users/:id"));
        assert!(url_matches_template("/users/42/", "/users/{id}"));
        assert!(url_matches_template("/Users/42?x=1", "/users/<int:pk>"));
        assert!(url_matches_template("/", "/"));
        assert!(!url_matches_template("/users/42/extra", "/users/:id"));
        assert!(!url_matches_template("/users", "/users/:id"));
        assert!(!url_matches_template("/accounts/42", "/users/:id"));
        assert!(!url_matches_template("/users/42", "/users/me"));
    }

    #[test]
    fn verb_compatibility_treats_any_as_wildcard() {
        assert!(verb_compatible("GET", "GET"));
        assert!(verb_compatible("get", "ANY"));
        assert!(verb_compatible("ANY", "POST"));
        assert!(!verb_compatible("GET", "POST"));
    }

    #[test]
    fn module_stem_drops_extension_and_index() {
        assert_eq!(module_stem_of_file("routes/users.js"), "routes/users");
        assert_eq!(module_stem_of_file("routes/users/index.ts"), "routes/users");
        assert_eq!(module_stem_of_file("routes/users"), "routes/users");
        assert_eq!(module_stem_of_file("index.js"), "");
        assert_eq!(module_stem_of_file("a.rs"), "a.rs");
    }

    #[test]
    fn mount_hint_source_round_trips() {
        let s = mount_hint_source("/api");
        assert_eq!(decode_mount_hint_source(&s), Some("/api"));
        assert_eq!(decode_mount_hint_source("GET /api"), None);
    }

    #[test]
    fn join_path_normalizes_slashes() {
        assert_eq!(join_path("", "users"), "/users");
        assert_eq!(join_path("/api/", "/users"), "/api/users");
        assert_eq!(join_path("/api", ""), "/api");
        assert_eq!(join_path("", ""), "/");
        assert_eq!(join_path("/a", "b/"), "/a/b/");
    }

}
