//! What the client does when the wiki refuses a request for lag (0092 A17, A18; 05 §5.7),
//! against a stub wiki that refuses every request carrying `maxlag`.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use triplespace_upstream::{UpstreamError, Wiki};

/// A wiki that refuses each request that asks for `maxlag` with a lag of `kind`, asking for
/// a wait of one second, and answers the others; with the request lines it was sent. Asked
/// for its database's lag, it gives each of `database` in turn, and the last from then on;
/// an empty one is a server error.
async fn stub(
    kind: &'static str,
    database: &'static [&'static str],
) -> (Wiki, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    tokio::spawn(async move {
        let mut database = database.iter().copied();
        let mut lag = database.next().unwrap_or("{}");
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
            } else if request.contains("siprop=dbrepllag") {
                let answer = lag.to_string();
                lag = database.next().unwrap_or(lag);
                (answer, "")
            } else {
                (r#"{"entities":{}}"#.to_string(), "")
            };
            let status = if body.is_empty() {
                "500 Internal Server Error"
            } else {
                "200 OK"
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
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

const CURRENT: &str = r#"{"query":{"dbrepllag":[{"host":"","lag":0.3}]}}"#;
const BEHIND: &str = r#"{"query":{"dbrepllag":[{"host":"db7","lag":30}]}}"#;

/// A read refused for the query service's lag is sent again without `maxlag` once the wiki
/// has said its database is current, the next read goes without it too and does not ask
/// again, each request after a wait of its own, and the client says what the wiki said.
#[tokio::test]
async fn a_read_goes_on_slowly_past_a_query_services_lag() {
    let (wiki, asked) = stub("wikibase-queryservice", &[CURRENT]).await;
    let started = std::time::Instant::now();
    assert_eq!(wiki.get(&entities()).await.unwrap(), r#"{"entities":{}}"#);
    assert_eq!(wiki.get(&entities()).await.unwrap(), r#"{"entities":{}}"#);
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 4, "{asked:?}");
    assert!(asked[0].contains("maxlag=5"), "the first asks: {asked:?}");
    assert!(
        asked[1].contains("siprop=dbrepllag"),
        "then the database's lag: {asked:?}"
    );
    assert!(
        asked[2].contains("wbgetentities") && asked[3].contains("wbgetentities"),
        "then the reads: {asked:?}"
    );
    assert!(
        asked[1..].iter().all(|line| !line.contains("maxlag")),
        "none of which asks: {asked:?}"
    );
    assert!(
        started.elapsed() >= std::time::Duration::from_secs(3),
        "one request each wait the wiki asked for"
    );
    let said = wiki.lagged().expect("what the wiki said");
    assert_eq!(said.kind, "wikibase-queryservice");
    assert_eq!(
        (said.seconds, said.wait, said.reading),
        (Some(40848), 1, true)
    );
}

/// 0092 A18: a refusal names only the larger lag. While the database is behind too, a read
/// waits as for the database's alone, and goes on once the database has caught up though
/// the query service has not.
#[tokio::test]
async fn a_read_waits_for_the_database_a_query_services_lag_hides() {
    let (wiki, asked) = stub("wikibase-queryservice", &[BEHIND, CURRENT]).await;
    let reader = wiki.clone();
    let read = tokio::spawn(async move { reader.get(&entities()).await });
    let said = loop {
        match wiki.lagged() {
            Some(said) => break said,
            None => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
        }
    };
    assert_eq!(
        (said.kind.as_str(), said.host.as_deref(), said.reading),
        ("db", Some("db7"), false)
    );
    assert_eq!(read.await.unwrap().unwrap(), r#"{"entities":{}}"#);
    let asked = asked.lock().unwrap().clone();
    let kinds: Vec<_> = asked
        .iter()
        .map(|line| (line.contains("siprop=dbrepllag"), line.contains("maxlag=5")))
        .collect();
    assert_eq!(
        kinds,
        [
            (false, true),
            (true, false),
            (false, true),
            (true, false),
            (false, false)
        ],
        "{asked:?}"
    );
    assert!(wiki.lagged().expect("what the wiki said").reading);
}

/// 0092 A18: nor does a read go on when the wiki does not say how its database is. The stop
/// is the database's, with no figure, not the query service's the refusal named.
#[tokio::test]
async fn a_read_stops_when_the_databases_lag_is_not_given() {
    let (wiki, asked) = stub("wikibase-queryservice", &["{}"]).await;
    let err = wiki.get(&entities()).await.unwrap_err();
    assert!(
        matches!(err, UpstreamError::Api { ref code, .. } if code == "maxlag"),
        "{err:?}"
    );
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 12, "six refusals, six questions: {asked:?}");
    assert!(
        asked
            .iter()
            .all(|line| line.contains("maxlag=5") || line.contains("siprop=dbrepllag")),
        "{asked:?}"
    );
    let said = wiki.lagged().expect("what the wiki said");
    assert_eq!(
        (said.kind.as_str(), said.host, said.lag, said.seconds),
        ("db", None, None, None)
    );
    assert!(!said.reading);
}

/// Nor when the question itself fails, which is the read's error; what stopped it is kept
/// the same way.
#[tokio::test]
async fn a_read_stops_when_the_question_about_the_database_fails() {
    let (wiki, asked) = stub("wikibase-queryservice", &[""]).await;
    let err = wiki.get(&entities()).await.unwrap_err();
    assert_eq!(err, UpstreamError::Status(500));
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "the refusal and the question: {asked:?}");
    let said = wiki.lagged().expect("what the wiki said");
    assert_eq!(
        (said.kind.as_str(), said.lag, said.reading),
        ("db", None, false)
    );
}

/// A write is not: it waits the lag out, and fails when the lag outlasts its retries.
#[tokio::test]
async fn a_write_waits_out_a_query_services_lag() {
    let (wiki, asked) = stub("wikibase-queryservice", &[CURRENT]).await;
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
    let (wiki, asked) = stub("db", &[BEHIND]).await;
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
