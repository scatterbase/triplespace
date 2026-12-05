//! `web.upstream_host = fixed` against recorded Wikidata (0057 §4): the site, pointed at
//! an API that is not a Triplespace instance, sends that API its own host and nothing
//! that says who the reader is, and draws an item from what a stock Wikibase serves. The
//! upstream here answers with the captures in `docs/samples`: MediaWiki 1.43's `siteinfo`
//! and Wikidata's Q65.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use triplespace_client::{Client, HttpTransport};

fn sample(path: &str) -> String {
    let path = format!("{}/../../docs/samples/{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

type Seen = Arc<Mutex<Vec<(String, HeaderMap)>>>;

/// A stock Wikibase, from the captures: `siteinfo`, `wbgetentities` for Q65, and no
/// route of Triplespace's own.
async fn upstream(State(seen): State<Seen>, request: Request) -> Response {
    let uri = request.uri().to_string();
    seen.lock()
        .unwrap()
        .push((uri.clone(), request.headers().clone()));
    let json = |body: String| {
        (
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            body,
        )
            .into_response()
    };
    if !uri.starts_with("/w/api.php?") {
        return (StatusCode::NOT_FOUND, "Not found\n").into_response();
    }
    if uri.contains("meta=siteinfo") {
        return json(sample("wikibase-1.43/mw-1.43.9-wb-REL1_43.siteinfo.json"));
    }
    if uri.contains("action=wbgetentities")
        && (uri.contains("ids=Q65&") || uri.ends_with("ids=Q65"))
    {
        return json(sample("wikidata/wikidata-Q65.json"));
    }
    // The labels of what Q65 refers to are not among the captures: each ID is answered
    // in Wikibase's shape with a label that names it.
    if uri.contains("action=wbgetentities") && uri.contains("props=labels") {
        let ids = uri
            .split('&')
            .find_map(|kv| kv.strip_prefix("ids="))
            .unwrap_or_default()
            .replace("%7C", "|");
        let entities: serde_json::Map<String, serde_json::Value> = ids
            .split('|')
            .map(|id| {
                let label =
                    serde_json::json!({"language": "en", "value": format!("label of {id}")});
                (
                    id.to_string(),
                    serde_json::json!({"id": id, "labels": {"en": label}}),
                )
            })
            .collect();
        return json(serde_json::json!({"entities": entities, "success": 1}).to_string());
    }
    json(
        serde_json::json!({"error": {"code": "badvalue", "info": "Unrecognized value."}})
            .to_string(),
    )
}

#[tokio::test]
async fn a_fixed_upstream_host_draws_an_item_from_recorded_wikidata() {
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = axum::Router::new()
        .fallback(upstream)
        .with_state(seen.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let transport = HttpTransport::new(
        &format!("http://127.0.0.1:{port}"),
        Some("k1.secret".into()),
    )
    .await
    .unwrap()
    .with_fixed_host();
    let site = triplespace_ui::router(Client::new(transport));

    let mut request = Request::get("/wiki/Item:Q65")
        .header(header::HOST, "localhost:8081")
        .header(header::COOKIE, "triplespace_session=local")
        .header(header::ACCEPT_LANGUAGE, "en")
        .header(header::USER_AGENT, "Browser/1")
        .header("x-forwarded-for", "198.51.100.7")
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50000))));
    let r = site.oneshot(request).await.unwrap();
    let status = r.status();
    let body =
        String::from_utf8_lossy(&r.into_body().collect().await.unwrap().to_bytes()).into_owned();
    let asked: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|(u, _)| u.clone())
        .collect();
    assert_eq!(status, StatusCode::OK, "{asked:#?}");
    // The item, from what a stock Wikibase serves: its label and a statement's property.
    assert!(body.contains("Los Angeles"), "{body}");
    assert!(body.contains("label of P31"), "the properties are labelled");
    assert!(
        body.contains("label of Q"),
        "and so are the items the values name"
    );

    // The upstream was sent its own host, and nothing of the reader but the language and
    // the user agent: no cookie, no forwarded header, no forwarder key.
    let seen = seen.lock().unwrap();
    assert!(seen.iter().any(|(uri, _)| uri.contains("meta=siteinfo")));
    assert!(seen.iter().any(|(uri, _)| uri.contains("wbgetentities")));
    for (uri, headers) in seen.iter() {
        assert_eq!(headers[header::HOST], format!("127.0.0.1:{port}"), "{uri}");
        assert_eq!(headers[header::ACCEPT_LANGUAGE], "en", "{uri}");
        assert_eq!(headers[header::USER_AGENT], "Browser/1", "{uri}");
        for name in [
            "cookie",
            "authorization",
            "x-forwarded-host",
            "x-forwarded-for",
            "x-forwarded-proto",
            "triplespace-forwarder",
        ] {
            assert!(headers.get(name).is_none(), "{name} was sent with {uri}");
        }
    }
}
