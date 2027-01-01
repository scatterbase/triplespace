//! L1 against a real Valkey named by `TRIPLESPACE_TEST_VALKEY_URL` (03 §9.2, §9.8; 0119),
//! and the cache epoch against a real database named by `TRIPLESPACE_TEST_DATABASE_URL`.
//! Without them these tests print "skipping" and pass vacuously; the suite's other tests
//! cover the paths with no Valkey.
//!
//! Each Valkey test works under a key prefix of its own, so tests sharing one Valkey do
//! not meet.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use scatter_wikibase_model::id::EntityId;
use triplespace_cache::key::{Generation, Segment, Ver, Vis};
use triplespace_cache::settings::{Checked, DEFAULT_TIMEOUT};
use triplespace_cache::{Key, L1, Status, epoch, key};

/// An `e:` key of `id` at version 1: `tenant`'s, or the shared view's.
fn entity(e: i64, tenant: Option<&str>, id: &str) -> Key {
    let id = EntityId::parse(id).unwrap();
    match tenant {
        Some(t) => Key::entity(
            e,
            t,
            &id,
            &Generation::row(0),
            &Vis::public(0),
            &Ver::row(1),
        ),
        None => Key::entity_shared(e, &id, &Generation::row(0), &Ver::row(1)),
    }
}

/// A `th:` key of `page` on `lb`.
fn thread(e: i64, page: u64) -> Key {
    Key::thread(e, "lb", page, &Generation::row(0), &Vis::public(0), 5)
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn valkey() -> Option<L1> {
    let Ok(url) = std::env::var("TRIPLESPACE_TEST_VALKEY_URL") else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return None;
    };
    Some(
        L1::new(&Checked {
            url,
            password: None,
            ca: None,
            timeout: DEFAULT_TIMEOUT,
            failures: vec![],
        })
        .expect("the test Valkey's URL"),
    )
}

/// An epoch no other test uses, so each test's keys are its own.
fn own_epoch(l1: &L1) -> i64 {
    let n =
        i64::from(std::process::id()) * 1000 + i64::from(COUNTER.fetch_add(1, Ordering::Relaxed));
    l1.set_epoch(n);
    n
}

// 0119 §1, §6; 03 §9.4: a body stored under its key reads back, under its TTL, and the
// handle reports a Valkey that answers.
#[tokio::test]
async fn a_stored_body_reads_back_and_expires() {
    let Some(l1) = valkey() else { return };
    let e = own_epoch(&l1);
    assert!(l1.probe().await);
    assert_eq!(l1.status(), Status::Answering);
    let k = entity(e, Some("lb"), "Q42");
    let body = "{\"labels\":{}}".repeat(500).into_bytes();
    assert!(l1.set(&k, &body, Duration::from_mins(1)).await);
    assert_eq!(l1.get(&k).await.as_deref(), Some(body.as_slice()));
    let ttl: i64 = l1
        .command(redis::cmd("PTTL").arg(k.as_str()).clone())
        .await
        .unwrap();
    assert!(ttl > 0 && ttl <= 60_000, "{ttl}");

    let s = |t: &str| Segment::new(t);
    let short = Key::suggestions(e, "lb", &s("en"), &s("item"), &Vis::public(0), &s("q"));
    assert!(l1.set(&short, b"[]", Duration::from_millis(50)).await);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(l1.get(&short).await.is_none());
}

// 0119 §6: a value in a format this process does not know is a miss.
#[tokio::test]
async fn an_unknown_format_is_a_miss() {
    let Some(l1) = valkey() else { return };
    let e = own_epoch(&l1);
    let k = entity(e, None, "Q1");
    let _: () = l1
        .command(
            redis::cmd("SET")
                .arg(k.as_str())
                .arg(b"\x09future")
                .arg("PX")
                .arg(60_000)
                .clone(),
        )
        .await
        .unwrap();
    assert!(l1.get(&k).await.is_none());
}

// 03 §9.6 step 2: one scan deletes every tenant's keys for the IDs a batch names, and
// leaves every other key.
#[tokio::test]
async fn one_scan_deletes_a_batchs_keys_across_tenants() {
    let Some(l1) = valkey() else { return };
    let e = own_epoch(&l1);
    let ttl = Duration::from_mins(1);
    let gone = [
        entity(e, Some("lb"), "Q42"),
        entity(e, None, "Q42"),
        Key::terms(
            e,
            &Segment::new("en"),
            &EntityId::parse("Q42").unwrap(),
            &Generation::row(0),
            &Ver::row(1),
        ),
        thread(e, 17),
    ];
    let kept = [
        entity(e, Some("lb"), "Q420"),
        thread(e, 170),
        entity(e + 1, Some("lb"), "Q42"),
    ];
    for k in gone.iter().chain(&kept) {
        assert!(l1.set(k, b"x", ttl).await);
    }
    let patterns = vec![
        key::every_tenant(e, "e:Q42:"),
        key::every_tenant(e, "t:en:Q42:"),
        key::every_tenant(e, "th:17:"),
    ];
    assert_eq!(l1.unlink_matching(&patterns).await, Ok(4));
    for k in &gone {
        assert!(l1.get(k).await.is_none(), "{k} should be gone");
    }
    for k in &kept {
        assert!(l1.get(k).await.is_some(), "{k} should be kept");
    }
    assert_eq!(l1.unlink(&kept).await, Ok(3));
}

// 03 §9.4: a rebuild bumps the cache epoch, and says so on the L0 channel.
#[tokio::test]
async fn a_bump_moves_the_epoch_and_is_announced() {
    let Ok(url) = std::env::var("TRIPLESPACE_TEST_DATABASE_URL") else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let admin: tokio_postgres::Config = url.parse().unwrap();
    let name = format!("tscache_test_{}", std::process::id());
    let (c, conn) = admin.connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    c.batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    triplespace_db::scratch::drop_at_thread_end(&name);
    let mut config = admin.clone();
    config.dbname(&name);
    let (mut client, mut conn) = config.connect(tokio_postgres::NoTls).await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(m)) = std::future::poll_fn(|cx| conn.poll_message(cx)).await {
            if let tokio_postgres::AsyncMessage::Notification(n) = m {
                let _ = tx.send(n.payload().to_string());
            }
        }
    });
    triplespace_db::migrator().apply(&mut client).await.unwrap();
    // 0119 A5: it starts from the clock, in microseconds since 1970.
    let start = epoch::read(&client).await.unwrap();
    assert!(start > 1_700_000_000_000_000, "{start}");
    client.batch_execute("LISTEN ts_test_l0").await.unwrap();
    // 0119 A18: and it goes on from the clock, so that two databases that share an epoch do
    // not both move to the next number; or by one, under a clock that has gone back.
    let hour = 3_600_000_000;
    let of = |epoch: i64| format!("UPDATE ops.cache_epoch SET epoch = {epoch}");
    client.batch_execute(&of(start - hour)).await.unwrap();
    let first = epoch::bump(&client, "ts_test_l0").await.unwrap();
    assert!(first > start, "{first} after {start}");
    client.batch_execute(&of(start + hour)).await.unwrap();
    let second = epoch::bump(&client, "ts_test_l0").await.unwrap();
    assert_eq!(second, start + hour + 1);
    assert_eq!(epoch::read(&client).await.unwrap(), second);
    let heard = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(epoch::from_notice(&heard), Some(first));
}

/// A TCP proxy to `target` on `listener`, until the task is aborted, which drops every
/// connection through it.
fn proxy(listener: tokio::net::TcpListener, target: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut set = tokio::task::JoinSet::new();
        while let Ok((mut inbound, _)) = listener.accept().await {
            let target = target.clone();
            set.spawn(async move {
                if let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
            });
        }
    })
}

// 0119 §2; 03 §9.8: a Valkey that stops answering is marked down, and calls fail at once
// rather than wait; once it answers again a probe finds it, within the first retry's
// second, and writes and reads resume.
#[tokio::test]
async fn a_valkey_that_comes_back_is_found_again() {
    let Ok(url) = std::env::var("TRIPLESPACE_TEST_VALKEY_URL") else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let info = redis::IntoConnectionInfo::into_connection_info(url.as_str()).unwrap();
    let redis::ConnectionAddr::Tcp(host, port) = info.addr().clone() else {
        eprintln!("the test Valkey is not plain TCP; skipping");
        return;
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    let target = format!("{host}:{port}");
    let running = proxy(listener, target.clone());
    let l1 = L1::new(&Checked {
        url: format!("redis://{local}/{}", info.redis_settings().db()),
        password: None,
        ca: None,
        timeout: DEFAULT_TIMEOUT,
        failures: vec![],
    })
    .unwrap();
    let e = own_epoch(&l1);
    let k = entity(e, None, "Q7");
    assert!(l1.set(&k, b"before", Duration::from_mins(1)).await);
    assert_eq!(l1.status(), Status::Answering);

    running.abort();
    let _ = running.await;
    // The first call after the outage finds it; the rest fail at once.
    let mut down = false;
    for _ in 0..20 {
        if l1.get(&k).await.is_none() {
            down = true;
            break;
        }
    }
    assert!(down);
    assert_eq!(l1.status(), Status::NotAnswering);
    let t = std::time::Instant::now();
    for _ in 0..100 {
        assert!(l1.get(&k).await.is_none());
    }
    assert!(t.elapsed() < Duration::from_millis(50), "{:?}", t.elapsed());

    let listener = tokio::net::TcpListener::bind(local).await.unwrap();
    let running = proxy(listener, target);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let mut back = false;
    for _ in 0..40 {
        if l1.get(&k).await.as_deref() == Some(b"before".as_slice()) {
            back = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(back, "the probe should find the Valkey again");
    assert_eq!(l1.status(), Status::Answering);
    assert_eq!(l1.unlink(&[k]).await, Ok(1));
    running.abort();
}

// 03 §9.2: a `rediss://` Valkey is reached over TLS, its certificate verified against the
// authority in `cache.valkey_ca_file` alone. Needs `TRIPLESPACE_TEST_VALKEY_TLS_URL` and
// `TRIPLESPACE_TEST_VALKEY_CA_FILE` (CI's `tools/valkey_test_certs.sh`).
#[tokio::test]
async fn a_valkey_over_tls_is_verified_against_its_authority() {
    let (Ok(url), Ok(ca)) = (
        std::env::var("TRIPLESPACE_TEST_VALKEY_TLS_URL"),
        std::env::var("TRIPLESPACE_TEST_VALKEY_CA_FILE"),
    ) else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_TLS_URL is not set; skipping");
        return;
    };
    let checked = triplespace_cache::Settings {
        url: Some(url.clone()),
        password_file: None,
        ca_file: Some(ca.into()),
        timeout: Duration::from_secs(2),
    }
    .check()
    .unwrap()
    .unwrap();
    let l1 = L1::new(&checked).unwrap();
    assert!(l1.probe().await, "the Valkey over TLS answers");
    let e = own_epoch(&l1);
    let k = entity(e, None, "Q5");
    assert!(l1.set(&k, b"tls", Duration::from_mins(1)).await);
    assert_eq!(l1.get(&k).await.as_deref(), Some(b"tls".as_slice()));
    assert_eq!(l1.unlink(&[k]).await, Ok(1));

    // Without the authority, the system's roots do not know the certificate.
    let untrusted = L1::new(
        &triplespace_cache::Settings {
            url: Some(url),
            password_file: None,
            ca_file: None,
            timeout: Duration::from_secs(2),
        }
        .check()
        .unwrap()
        .unwrap(),
    )
    .unwrap();
    assert!(!untrusted.probe().await);
}

/// A key prefix no other test uses, for the keys of 03 §12.3, which carry no epoch.
fn own_prefix() -> String {
    format!(
        "t{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

// 03 §12.3; 07 §6.3: a counter counts within a window that starts at its first act and is
// its TTL, and starts again once the window ends.
#[tokio::test]
async fn a_counter_counts_within_its_window() {
    use triplespace_cache::state;
    let Some(l1) = valkey() else { return };
    let k = state::rate("read", &own_prefix());
    assert_eq!(l1.count(&k).await.unwrap(), 0);
    let first = l1.hit(&k, Duration::from_millis(300)).await.unwrap();
    assert_eq!(first.count, 1);
    assert!(first.left <= Duration::from_millis(300) && first.left > Duration::ZERO);
    let second = l1.hit(&k, Duration::from_millis(300)).await.unwrap();
    assert_eq!(second.count, 2);
    assert!(second.left <= first.left);
    assert_eq!(l1.count(&k).await.unwrap(), 2);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(l1.count(&k).await.unwrap(), 0);
    assert_eq!(l1.hit(&k, Duration::from_mins(1)).await.unwrap().count, 1);
}

// 0087 §3; 03 §12.3: a challenge is marked spent once; the second mark is refused, and
// the mark lasts until the challenge's expiry.
#[tokio::test]
async fn a_mark_is_set_once() {
    use triplespace_cache::state;
    let Some(l1) = valkey() else { return };
    let k = state::spent(&own_prefix(), "mac");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let until = u64::try_from(now).unwrap() + 60_000;
    assert!(l1.mark(&k, until).await.unwrap());
    assert!(!l1.mark(&k, until).await.unwrap());
    let ttl: i64 = l1
        .command(redis::cmd("PTTL").arg(&k).clone())
        .await
        .unwrap();
    assert!(ttl > 0 && ttl <= 60_000, "{ttl}");
}

// 03 §9.4, §12.3: the lock key between servers is held by one holder at a time, is
// released by its holder, and once expired and taken by another is not released by the
// first.
#[tokio::test]
async fn a_lock_is_held_by_one_holder() {
    use triplespace_cache::state;
    let Some(l1) = valkey() else { return };
    let e = own_epoch(&l1);
    let k = state::lock(&entity(e, Some("lb"), "Q42"));
    assert!(k.starts_with("lock:c"), "{k}");

    let held = l1
        .lock(&k, Duration::from_mins(1))
        .await
        .unwrap()
        .expect("free");
    assert!(l1.lock(&k, Duration::from_mins(1)).await.unwrap().is_none());
    l1.unlock(held).await;
    let again = l1
        .lock(&k, Duration::from_millis(50))
        .await
        .unwrap()
        .expect("released");

    tokio::time::sleep(Duration::from_millis(120)).await;
    let other = l1
        .lock(&k, Duration::from_mins(1))
        .await
        .unwrap()
        .expect("expired");
    l1.unlock(again).await;
    assert!(
        l1.lock(&k, Duration::from_mins(1)).await.unwrap().is_none(),
        "a lapsed holder does not release another's lock"
    );
    l1.unlock(other).await;
}

// 03 §9.8: with no Valkey, every counter, mark and lock answers `Unavailable`, for the
// caller to fall back.
#[tokio::test]
async fn without_valkey_counters_are_unavailable() {
    let l1 = L1::absent();
    assert!(l1.hit("rl:read:x", Duration::from_mins(1)).await.is_err());
    assert!(l1.count("rl:read:x").await.is_err());
    assert!(l1.mark("ch:x:y", u64::MAX).await.is_err());
    assert!(l1.lock("lock:x", Duration::from_mins(1)).await.is_err());
}
