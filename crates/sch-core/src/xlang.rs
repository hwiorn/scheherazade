//! Cross-language HTTP links: how an outbound call site is encoded, normalized and matched
//! against a route template.
//!
//! Port of Auryn's HTTP seam (MIT): route normalisation `packages/core/src/auryn/core/http_seam.py`
//! `normalize_route` L16-31 and the call-vs-template matcher
//! `packages/http/src/auryn/ingestors/http/stitch.py` `_route_matches` L180-190, which allows an
//! opaque leading base-URL prefix on the call side (`{param}/api/x`).

use crate::routes::{is_param_segment, url_segments};

/// Placeholder for a runtime-computed piece of a URL (`${id}`, `+ id`, `{}`), as Auryn renders it
/// (`packages/typescript/.../file_parser.py` `_route_text`, `packages/python/.../file_parser.py`
/// `_route_from_expr`).
pub const PARAM: &str = "{param}";

/// How strongly a call path pins down a route template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchGrade {
    /// Every segment equal literally, same depth, no parameter on either side.
    Exact,
    /// A parameter segment or an opaque base-URL prefix took part in the match.
    Parametrized,
    /// Only a catch-all route (`/{*path}`, `/*`, `/[...slug]`) accepts the path: it takes
    /// anything under its prefix, so it says little about who the caller meant.
    CatchAll,
}

/// A template segment that swallows every remaining segment: `{*path}`, `*`, `**`, `*name`,
/// `:name*`, `[...slug]`.
pub fn is_catch_all_segment(seg: &str) -> bool {
    let inner = seg.trim_matches(['{', '}', '[', ']', '<', '>']);
    inner.starts_with('*')
        || inner.ends_with('*')
        || inner.starts_with("...")
        || inner.starts_with(":") && inner.ends_with('*')
}

/// Dst name of an `http_call` edge hint: `METHOD /path@L<line>`. The line keeps two requests
/// to the same URL from one function distinct.
pub fn encode_http_call_hint(method: &str, path: &str, line: u32) -> String {
    format!("{} {path}@L{line}", method.to_ascii_uppercase())
}

pub fn decode_http_call_hint(dst: &str) -> Option<(String, String, u32)> {
    let (rest, line) = dst.rsplit_once("@L")?;
    let line: u32 = line.parse().ok()?;
    let (method, path) = rest.split_once(' ')?;
    (!method.is_empty() && !path.is_empty()).then(|| (method.to_string(), path.to_string(), line))
}

/// The route a request URL denotes: query and fragment dropped, `scheme://authority` dropped
/// (the host is opaque), a bare path rooted with `/`. `None` for a host-only URL, an empty URL,
/// or a route with no literal segment: a pure `/{param}` would match any `/:id` route
/// (Auryn `python/.../file_parser.py` `_url_to_route` L489-503, `_has_literal_segment` L506-510).
pub fn normalize_call_path(raw: &str) -> Option<String> {
    let url = raw.split(['?', '#']).next().unwrap_or("").trim();
    let path = match url.find("://") {
        Some(i) if i > 0 && url[..i].bytes().all(|b| b.is_ascii_alphabetic()) => {
            let after = &url[i + 3..];
            let slash = after.find('/')?;
            if is_external_host(&after[..slash]) {
                return Some(url.to_string());
            }
            &after[slash..]
        }
        _ => url,
    };
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let rooted = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    has_literal_segment(&rooted).then_some(rooted)
}

/// A dotted public host name (`api.example.com`): the call leaves the project. A single-label
/// service name (`svc`, `users-api`), an IP address, a cluster-local suffix or a host built at
/// runtime (`{addr}`) is taken as the project's own server, since that is how services in a
/// monorepo address each other.
fn is_external_host(authority: &str) -> bool {
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.rsplit_once(':').map_or(host, |(h, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            host
        }
    });
    let public_name = host.contains('.')
        && host.bytes().any(|b| b.is_ascii_alphabetic())
        && !host.contains(['{', '$', '#'])
        && ![".local", ".internal", ".svc", ".localhost", ".lan"]
            .iter()
            .any(|suffix| host.ends_with(suffix) || host.contains(&format!("{suffix}.")));
    public_name && host != "localhost"
}

/// Whether a normalized call path still carries its host, i.e. targets another service.
pub fn is_external_call(path: &str) -> bool {
    path.contains("://")
}

fn has_literal_segment(path: &str) -> bool {
    url_segments(path).iter().any(|s| !is_param_segment(s))
}

/// Matches a call path against a route template segment by segment. A template parameter
/// matches any one call segment; a call-side `{param}` matches only a template parameter. When
/// the call is longer than the template, the extra leading call segments must all be
/// parameters (an opaque base URL) and the template is matched against the call's tail.
pub fn match_call_to_route(call_path: &str, route_path: &str) -> Option<MatchGrade> {
    match_segments(&url_segments(call_path), &url_segments(route_path))
}

/// [`match_call_to_route`] on segments already split by `url_segments`, so a caller matching
/// many calls against many routes splits each path once.
pub fn match_segments(call: &[String], tpl: &[String]) -> Option<MatchGrade> {
    if let Some(k) = tpl.iter().position(|t| is_catch_all_segment(t)) {
        let prefix_ok = call.len() > k
            && call[..k]
                .iter()
                .zip(&tpl[..k])
                .all(|(c, t)| is_param_segment(t) || c == t);
        return prefix_ok.then_some(MatchGrade::CatchAll);
    }
    let extra = call.len().checked_sub(tpl.len())?;
    if !call[..extra].iter().all(|c| is_param_segment(c)) {
        return None;
    }
    let tail = &call[extra..];
    if !tail
        .iter()
        .zip(tpl)
        .all(|(c, t)| is_param_segment(t) || c == t)
    {
        return None;
    }
    let literal_only = extra == 0
        && tail
            .iter()
            .zip(tpl)
            .all(|(c, t)| !is_param_segment(c) && !is_param_segment(t));
    Some(if literal_only {
        MatchGrade::Exact
    } else {
        MatchGrade::Parametrized
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_round_trips_and_rejects_junk() {
        let enc = encode_http_call_hint("get", "/api/users/{param}", 12);
        assert_eq!(enc, "GET /api/users/{param}@L12");
        assert_eq!(
            decode_http_call_hint(&enc),
            Some(("GET".into(), "/api/users/{param}".into(), 12))
        );
        assert_eq!(decode_http_call_hint("GET /a@Lx"), None);
        assert_eq!(decode_http_call_hint("nospace@L3"), None);
        assert_eq!(decode_http_call_hint("GET /a"), None);
    }

    #[test]
    fn normalize_strips_host_query_and_roots_the_path() {
        assert_eq!(normalize_call_path("/api/x?y=1#f"), Some("/api/x".into()));
        assert_eq!(
            normalize_call_path("http://localhost:8080/api/x"),
            Some("/api/x".into())
        );
        assert_eq!(
            normalize_call_path("http://{addr}/api/x"),
            Some("/api/x".into())
        );
        assert_eq!(
            normalize_call_path("http://127.0.0.1:3000/api/x"),
            Some("/api/x".into())
        );
        assert_eq!(
            normalize_call_path("http://users-api:8080/api/x"),
            Some("/api/x".into())
        );
        assert_eq!(
            normalize_call_path("http://users.svc.cluster.local/api/x"),
            Some("/api/x".into())
        );
        let ext = normalize_call_path("https://api.example.com/v1/models?x=1").unwrap();
        assert_eq!(ext, "https://api.example.com/v1/models");
        assert!(is_external_call(&ext));
        assert_eq!(normalize_call_path("api/x"), Some("/api/x".into()));
        assert_eq!(normalize_call_path("https://h.example"), None);
        assert_eq!(normalize_call_path(""), None);
        assert_eq!(normalize_call_path("/{param}"), None);
        assert_eq!(
            normalize_call_path("{param}/api/x"),
            Some("/{param}/api/x".into())
        );
        assert_eq!(
            normalize_call_path("/redirect?next=https://h/x"),
            Some("/redirect".into())
        );
    }

    #[test]
    fn match_grades_exact_vs_parametrized() {
        assert_eq!(
            match_call_to_route("/api/users", "/api/users"),
            Some(MatchGrade::Exact)
        );
        assert_eq!(
            match_call_to_route("/API/Users/", "/api/users"),
            Some(MatchGrade::Exact)
        );
        assert_eq!(
            match_call_to_route("/api/users/{param}", "/api/users/:id"),
            Some(MatchGrade::Parametrized)
        );
        assert_eq!(
            match_call_to_route("/api/users/42", "/api/users/{id}"),
            Some(MatchGrade::Parametrized)
        );
        assert_eq!(
            match_call_to_route("/{param}/api/users", "/api/users"),
            Some(MatchGrade::Parametrized)
        );
    }

    #[test]
    fn catch_all_routes_take_any_depth_but_grade_below_parametrized() {
        assert_eq!(
            match_call_to_route("/stream", "/{*path}"),
            Some(MatchGrade::CatchAll)
        );
        assert_eq!(
            match_call_to_route("/a/b/c", "/a/*"),
            Some(MatchGrade::CatchAll)
        );
        assert_eq!(match_call_to_route("/a/b/c", "/files/[...slug]"), None);
        assert_eq!(match_call_to_route("/a", "/a/*"), None);
        assert!(MatchGrade::Parametrized < MatchGrade::CatchAll);
        assert!(!is_catch_all_segment(":id") && !is_catch_all_segment("{id}"));
    }

    #[test]
    fn match_rejects_depth_literal_and_call_param_against_literal() {
        assert_eq!(match_call_to_route("/api/users", "/api/users/:id"), None);
        assert_eq!(
            match_call_to_route("/api/users/1/extra", "/api/users/:id"),
            None
        );
        assert_eq!(match_call_to_route("/v1/api/users", "/api/users"), None);
        assert_eq!(
            match_call_to_route("/api/users/{param}", "/api/users/me"),
            None
        );
        assert_eq!(match_call_to_route("/api/orders", "/api/users"), None);
    }
}
