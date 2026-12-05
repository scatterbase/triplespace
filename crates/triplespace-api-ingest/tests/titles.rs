//! The titles of remote pages, read from their site and cached (0110 A11; 05 §5.6),
//! against a stub wiki that answers `action=query` by page and by revision number. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`, for the cache's lifetime setting; vacuous without it.
//!
//! 0110 A11

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use scatter_wikibase_model::id::EntityId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_postgres::NoTls;
use triplespace_api_ingest::labels::{Endpoint, forget, forget_titles, titles_from};

/// A wiki that has page 12, *Anarchism*, with revision 345, and nothing else; the count of
/// the requests it answered; and the queries it was sent.
async fn stub() -> (String, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (count, log) = (asked.clone(), seen.clone());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let line = request.lines().next().unwrap_or_default().to_string();
            log.lock().unwrap().push(line.clone());
            let body = if line.contains("revids=") {
                r#"{"batchcomplete":true,"query":{"badrevids":{"999":{"revid":999,"missing":true}},"pages":[{"pageid":12,"ns":0,"title":"Anarchism","revisions":[{"revid":345,"parentid":344}]}]}}"#
            } else {
                r#"{"batchcomplete":true,"query":{"pages":[{"pageid":12,"ns":0,"title":"Anarchism"},{"pageid":999,"missing":true}]}}"#
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    (format!("http://127.0.0.1:{port}/w/api.php"), asked, seen)
}

fn ids(list: &[&str]) -> Vec<EntityId> {
    list.iter().map(|s| EntityId::parse(s).unwrap()).collect()
}

/// A page's title is read by its page ID and a revision's by its revision ID, each kind in
/// one request; a number the site does not have has no title; and neither is asked for
/// again while the cache holds it.
#[tokio::test]
async fn titles_are_read_from_the_site_and_kept() {
    let Ok(url) = std::env::var("TRIPLESPACE_TEST_DATABASE_URL") else {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    };
    let (client, connection) = tokio_postgres::connect(&url, NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    forget();
    let (api, asked, seen) = stub().await;
    let at = move |_: &scatter_keyed::RemoteKey<'_>| {
        Some(Endpoint {
            api: api.clone(),
            language: Some("en".into()),
        })
    };
    let wanted = ids(&[
        "remote:wikimedia:enwiki-p12",
        "remote:wikimedia:enwiki-p999",
        "remote:wikimedia:enwiki-r345",
        "remote:wikimedia:enwiki-r999",
        "Q5",
        "domain:example.org",
    ]);
    let found = titles_from(&client, "wiki", &wanted, "test", &at).await;
    let page = &found["remote:wikimedia:enwiki-p12"];
    assert_eq!(page.title, "Anarchism");
    assert_eq!(page.language.as_deref(), Some("en"));
    assert_eq!(found["remote:wikimedia:enwiki-r345"].title, "Anarchism");
    assert_eq!(
        found.len(),
        2,
        "a missing page or revision has no title: {found:?}"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 2, "one request for each kind");
    let lines = seen.lock().unwrap().clone();
    assert!(
        lines.iter().any(|l| l.contains("action=query")
            && l.contains("pageids=12%7C999")
            && !l.contains("maxlag")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("revids=345%7C999") && l.contains("prop=revisions")),
        "{lines:?}"
    );

    // The second read is the cache's, the missing ones included.
    let again = titles_from(&client, "wiki", &wanted, "test", &at).await;
    assert_eq!(again, found);
    assert_eq!(asked.load(Ordering::SeqCst), 2, "nothing was asked again");

    // A purge of an entity forgets the titles of the remote pages it names, so the next
    // read asks their site again (0057 §14; 0110 A12); what was not named is kept.
    let named = ids(&["remote:wikimedia:enwiki-p12"]);
    forget_titles(&named);
    let reread = titles_from(&client, "wiki", &named, "test", &at).await;
    assert_eq!(reread["remote:wikimedia:enwiki-p12"].title, "Anarchism");
    assert_eq!(
        asked.load(Ordering::SeqCst),
        3,
        "the page's site was asked again"
    );
    let kept = ids(&["remote:wikimedia:enwiki-r345"]);
    titles_from(&client, "wiki", &kept, "test", &at).await;
    assert_eq!(
        asked.load(Ordering::SeqCst),
        3,
        "the revision's title was kept"
    );

    // A site with no endpoint is not asked, and its keys have no title.
    let none = |_: &scatter_keyed::RemoteKey<'_>| None;
    let other = ids(&["remote:wikimedia:dewiki-p12"]);
    assert!(
        titles_from(&client, "wiki", &other, "test", &none)
            .await
            .is_empty()
    );
    assert_eq!(asked.load(Ordering::SeqCst), 3);
}
