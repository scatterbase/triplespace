//! The routes served, reported to whoever observes them (0108 §1.2, A1; 18 §3.2; 22 §4.9).
//!
//! A process has one observer of routes. The REST API reports to it every request one of
//! its routes matched ([`report_route`]), and so do the routes this crate serves outside
//! `rest.php` that the route catalogue lists, the dump routes and `/.well-known/tlog/`
//! (`layer`, a route layer on them), each under the name `routes.toml` gives it.
//!
//! Nothing else outside `rest.php` is reported here: `api.php` is reported by module
//! (0108 §1.1), and `Special:EntityData`, `/entity/{id}` and `/healthz` have no row in the
//! catalogue, so a line for one of them would be a route the catalogue lacks.

use std::sync::OnceLock;

use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;
use percent_encoding::percent_decode_str;

/// The observer of the routes served a process may install (0108 §1): called with
/// `{METHOD} {path}` as `routes.toml` spells the route, for every request a reported route
/// matched.
static OBSERVER: OnceLock<fn(&str)> = OnceLock::new();

/// The wildcard every path under `/.well-known/tlog/` is served by.
pub(crate) const TLOG: &str = "/.well-known/tlog/{*rest}";

/// Installs the observer of the routes served, once per process (implements 0108 §1.2 (A1)):
/// the server sets it when asked to probe, so that the routes a run used can be compared
/// with `routes.toml`. False if one was already installed.
pub fn observe_routes(observer: fn(&str)) -> bool {
    OBSERVER.set(observer).is_ok()
}

/// A route as the catalogue names it, `GET /account`. A `HEAD` request is answered by the
/// route's `GET`, which is the route the catalogue lists, so it is named as one.
#[must_use]
pub fn route_name(method: &str, path: &str) -> String {
    let method = if method == "HEAD" { "GET" } else { method };
    format!("{method} {path}")
}

/// Reports a route served to the observer, if one is installed: `path` is the route's
/// path as the catalogue spells it, relative to the REST base for a REST route.
pub fn report_route(method: &str, path: &str) {
    if let Some(observe) = OBSERVER.get() {
        observe(&route_name(method, path));
    }
}

/// The catalogue's spelling of a route this crate serves outside `rest.php`, from the
/// route the request matched and the path it asked for.
///
/// A dump route is spelled as the router spells it, a wildcard as the one parameter the
/// catalogue writes (`{*path}` as `{path}`). `/.well-known/tlog/` is one wildcard that
/// serves several routes, so the name is read from the path as the handler reads it; a
/// path that asks for nothing the handler serves is no route, and is not reported.
fn catalogue_path(matched: &str, path: &str) -> Option<String> {
    if matched == TLOG {
        let rest = path.strip_prefix("/.well-known/tlog/")?;
        let rest = percent_decode_str(rest).decode_utf8().ok()?;
        return crate::modules::tlog::route(&rest).map(str::to_owned);
    }
    Some(matched.replace("{*", "{"))
}

/// Reports the route a request matched, for the routes outside `rest.php` that the route
/// catalogue lists (0108 A1). A route layer: a request no route matched reports nothing.
pub(crate) async fn layer(req: Request, next: Next) -> Response {
    if OBSERVER.get().is_some()
        && let Some(matched) = req.extensions().get::<MatchedPath>()
        && let Some(path) = catalogue_path(matched.as_str(), req.uri().path())
    {
        report_route(req.method().as_str(), &path);
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the routes outside `rest.php` are asked and the name each is reported under.
    const CASES: &[(&str, &str, &str)] = &[
        ("/dumps/", "/dumps/", "GET /dumps/"),
        ("/dumps/local/", "/dumps/local/", "GET /dumps/local/"),
        (
            "/dumps/local/bundle/",
            "/dumps/local/bundle/",
            "GET /dumps/local/bundle/",
        ),
        (
            "/dumps/local/bundle/{name}/",
            "/dumps/local/bundle/latest/",
            "GET /dumps/local/bundle/{name}/",
        ),
        (
            "/dumps/local/bundle/{name}/{*path}",
            "/dumps/local/bundle/latest/segments/0.cbor",
            "GET /dumps/local/bundle/{name}/{path}",
        ),
        (
            "/dumps/local/{name}/{file}",
            "/dumps/local/latest/local.nq.gz",
            "GET /dumps/local/{name}/{file}",
        ),
        (
            "/dumps/{name}/{file}",
            "/dumps/latest/manifest.json",
            "GET /dumps/{name}/{file}",
        ),
        (TLOG, "/.well-known/tlog/keys", "GET /.well-known/tlog/keys"),
        (
            TLOG,
            "/.well-known/tlog/local/checkpoint",
            "GET /.well-known/tlog/{partition}/checkpoint",
        ),
        (
            TLOG,
            "/.well-known/tlog/local/checkpoint/12",
            "GET /.well-known/tlog/{partition}/checkpoint/{size}",
        ),
        // A partition's name may hold `/`, written as it is or encoded.
        (
            TLOG,
            "/.well-known/tlog/mirror/wd/segment/3",
            "GET /.well-known/tlog/{partition}/segment/{n}",
        ),
        (
            TLOG,
            "/.well-known/tlog/mirror%2Fwd/consistency",
            "GET /.well-known/tlog/{partition}/consistency",
        ),
    ];

    fn named(method: &str, matched: &str, path: &str) -> Option<String> {
        catalogue_path(matched, path).map(|p| route_name(method, &p))
    }

    // 0108 §1.2 (A1): a route outside `rest.php` is named as routes.toml spells it, the
    // tlog wildcard by what the path asks for.
    #[test]
    fn routes_outside_rest_are_named_as_the_catalogue_names_them() {
        for (matched, path, name) in CASES {
            assert_eq!(
                named("GET", matched, path).as_deref(),
                Some(*name),
                "{path}"
            );
        }
        // A path the tlog handler serves nothing for is no route.
        assert_eq!(named("GET", TLOG, "/.well-known/tlog/local"), None);
        assert_eq!(
            named("GET", TLOG, "/.well-known/tlog/local/checkpoint/x"),
            None
        );
        // `HEAD` is answered by the `GET` route the catalogue lists.
        assert_eq!(
            named(
                "HEAD",
                "/dumps/{name}/{file}",
                "/dumps/latest/manifest.json"
            )
            .as_deref(),
            Some("GET /dumps/{name}/{file}")
        );
    }

    /// A route with its parameters unnamed and no query or closing slash, as
    /// `tools/probe_report.py` compares routes.
    fn normal(route: &str) -> String {
        let route = route.split('?').next().unwrap_or(route);
        let mut out = String::new();
        let mut depth = 0;
        for c in route.chars() {
            match c {
                '{' => {
                    depth += 1;
                    out.push_str("{}");
                }
                '}' => depth -= 1,
                c if depth == 0 => out.push(c),
                _ => {}
            }
        }
        match out.trim_end_matches('/') {
            "" => "/".to_owned(),
            trimmed => trimmed.to_owned(),
        }
    }

    // 0108 §1.2 (A1): every name reported is a route the catalogue lists, itself or as a
    // bare path, which covers every method; the probe's strict check fails a run otherwise.
    #[test]
    fn every_name_reported_is_in_the_catalogue() {
        let toml = include_str!("../../../docs/registry/routes.toml");
        let listed: Vec<String> = toml
            .lines()
            .filter(|l| l.starts_with("routes = ["))
            .flat_map(|l| l.split('"').skip(1).step_by(2))
            .map(normal)
            .collect();
        for (_, _, name) in CASES {
            let name = normal(name);
            let bare = name.split_once(' ').map_or(name.as_str(), |(_, p)| p);
            assert!(
                listed.iter().any(|l| *l == name || l == bare),
                "{name} is not in routes.toml"
            );
        }
    }
}
