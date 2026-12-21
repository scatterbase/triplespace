//! What the client does when the wiki refuses a request for lag (0092 A17; 05 §5.7),
//! against a stub wiki that refuses every request carrying `maxlag`.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use triplespace_upstream::{UpstreamError, Wiki};

/// A wiki that refuses each request that asks for `maxlag` with a lag of `kind`, asking for
/// a wait of one second, and answers the others; with the request lines it was sent.
async fn stub(kind: &'static str) -> (Wiki, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            seen.lock()
                .unwrap()
                .push(request.lines().next().unwrap_or("").to_string());
            let (body, extra) = if request.contains("maxlag=") {
                (
                    format!(
                        r#"{{"error":{{"code":"maxlag","info":"Waiting for host1: 680.8 seconds lagged.","host":"host1","lag":680.8,"type":"{kind}","queryserviceLag":40848}}}}"#
                    ),
                    "retry-after: 1\r\nx-database-lag: 680\r\n",
                )
            } else {
                (r#"{"entities":{}}"#.to_string(), "")
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    let wiki = Wiki::new(&format!("http://127.0.0.1:{port}/w/api.php"), "test").unwrap();
    (wiki, asked)
}

fn entities() -> [(&'static str, String); 1] {
    [("action", "wbgetentities".to_string())]
}

/// A read refused for the query service's lag is sent again without `maxlag` after the
/// wait, the next read goes without it too, after a wait of its own, and the client says
/// what the wiki said.
#[tokio::test]
async fn a_read_goes_on_slowly_past_a_query_services_lag() {
    let (wiki, asked) = stub("wikibase-queryservice").await;
    let started = std::time::Instant::now();
    assert_eq!(wiki.get(&entities()).await.unwrap(), r#"{"entities":{}}"#);
    assert_eq!(wiki.get(&entities()).await.unwrap(), r#"{"entities":{}}"#);
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(asked[0].contains("maxlag=5"), "the first asks: {asked:?}");
    assert!(
        !asked[1].contains("maxlag") && !asked[2].contains("maxlag"),
        "the rest do not: {asked:?}"
    );
    assert!(
        started.elapsed() >= std::time::Duration::from_secs(2),
        "one request each wait the wiki asked for"
    );
    let said = wiki.lagged().expect("what the wiki said");
    assert_eq!(said.kind, "wikibase-queryservice");
    assert_eq!(
        (said.seconds, said.wait, said.reading),
        (Some(40848), 1, true)
    );
}

/// A write is not: it waits the lag out, and fails when the lag outlasts its retries.
#[tokio::test]
async fn a_write_waits_out_a_query_services_lag() {
    let (wiki, asked) = stub("wikibase-queryservice").await;
    let err = wiki.post(&entities()).await.unwrap_err();
    assert!(
        matches!(err, UpstreamError::Api { ref code, .. } if code == "maxlag"),
        "{err:?}"
    );
    assert_eq!(
        asked.lock().unwrap().len(),
        6,
        "the request and five retries"
    );
    assert!(!wiki.lagged().expect("what the wiki said").reading);
}

/// Nor is a read the wiki refuses for its database's lag.
#[tokio::test]
async fn a_read_waits_out_the_databases_lag() {
    let (wiki, asked) = stub("db").await;
    let err = wiki.get(&entities()).await.unwrap_err();
    assert!(
        matches!(err, UpstreamError::Api { ref code, .. } if code == "maxlag"),
        "{err:?}"
    );
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 6, "{asked:?}");
    assert!(
        asked.iter().all(|line| line.contains("maxlag=5")),
        "{asked:?}"
    );
    let said = wiki.lagged().expect("what the wiki said");
    assert_eq!((said.kind.as_str(), said.reading), ("db", false));
}
