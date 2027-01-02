//! The moderation modules end to end (0023 §8; 09 §6): `action=protect`, `action=delete`,
//! `action=undelete` and `action=revisiondelete` on document pages and threads, what they
//! do to the views (deleted pages leave the title index, hidden parts set the visibility
//! bits) and the log events they project as; protection enforced on `action=edit` and on
//! thread writes; reserved titles (09 §4.8). Needs `TRIPLESPACE_TEST_DATABASE_URL`;
//! vacuous without it.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::{adopt, instance, settings};

const DB: &str = "tsmoderation_test";
const HOST: &str = "librarybase.org";
mod common;
// The crate's root is this file, so the module's place is said.
#[path = "moderation/activity_rows.rs"]
mod activity_rows;
#[path = "moderation/adopted_again.rs"]
mod adopted_again;
#[path = "moderation/backlog.rs"]
mod backlog;
#[path = "moderation/battery.rs"]
mod battery;
#[path = "moderation/clocks.rs"]
mod clocks;
#[path = "moderation/entity_talk.rs"]
mod entity_talk;
#[path = "moderation/erasure.rs"]
mod erasure;
#[path = "moderation/erasure_basis.rs"]
mod erasure_basis;
#[path = "moderation/erasure_copies.rs"]
mod erasure_copies;
#[path = "moderation/first_thread.rs"]
mod first_thread;
#[path = "moderation/gone.rs"]
mod gone;
#[path = "moderation/gone_talk.rs"]
mod gone_talk;
#[path = "moderation/hidden_authors.rs"]
mod hidden_authors;
#[path = "moderation/hidden_posts.rs"]
mod hidden_posts;
#[path = "moderation/hiding.rs"]
mod hiding;
#[path = "moderation/imported_again.rs"]
mod imported_again;
#[path = "moderation/index_limits.rs"]
mod index_limits;
#[path = "moderation/integrity.rs"]
mod integrity;
#[path = "moderation/l1.rs"]
mod l1;
#[path = "moderation/marker.rs"]
mod marker;
#[path = "moderation/moves.rs"]
mod moves;
#[path = "moderation/names.rs"]
mod names;
#[path = "moderation/new_partitions.rs"]
mod new_partitions;
#[path = "moderation/no_entity.rs"]
mod no_entity;
#[path = "moderation/not_composed.rs"]
mod not_composed;
#[path = "moderation/null_characters.rs"]
mod null_characters;
#[path = "moderation/put_back.rs"]
mod put_back;
#[path = "moderation/queues.rs"]
mod queues;
#[path = "moderation/rebuild.rs"]
mod rebuild;
#[path = "moderation/reserved_titles.rs"]
mod reserved_titles;
#[path = "moderation/short_view.rs"]
mod short_view;
#[path = "moderation/shown_text.rs"]
mod shown_text;
#[path = "moderation/source_types.rs"]
mod source_types;
#[path = "moderation/undeletion.rs"]
mod undeletion;
#[path = "moderation/viewer.rs"]
mod viewer;
#[path = "moderation/waits.rs"]
mod waits;
#[path = "moderation/who_reads.rs"]
mod who_reads;

const TENANT: &str = "lbwiki";
const REST: &str = "/w/rest.php/triplespace/v0";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database(name: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = triplespace_db::scratch::name(&format!("{DB}_{name}"));
    let (client, connection) = admin_config()
        .unwrap()
        .connect(NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))
        .await;
    client
        .batch_execute(&format!("CREATE DATABASE {db}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(&db);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{db}"))
        .unwrap()
}

/// Lowers the tenant's registration challenge, as `tools/acl_check.sh` does: 8 bits rising to
/// 10, thousands of hashes rather than millions. The default of 20 bits, one more for each
/// account from the same address (0087 §4), costs a debug build about five seconds per
/// account and double for the next; what is under test here is not proof-of-work.
async fn cheap_challenge(database: &str) {
    for (key, value) in [("challenge.bits", "8"), ("challenge.max_bits", "10")] {
        settings::run(settings::Settings::Set(settings::Set {
            at: settings::Where {
                key_file: key_file(database),
                database: database.to_string(),
                tenant: Some(TENANT.into()),
                instance: false,
            },
            key: key.into(),
            value: value.into(),
            default: false,
            lock: false,
            tenancy: false,
            summary: None,
        }))
        .await
        .expect("settings set");
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A client with one session cookie.
struct Client {
    router: Router,
    cookie: Option<String>,
}

struct Reply {
    status: StatusCode,
    headers: header::HeaderMap,
    body: Value,
}

impl Client {
    async fn send(
        &mut self,
        method: &str,
        uri: &str,
        content_type: Option<&str>,
        body: Option<String>,
        extra: &[(header::HeaderName, &str)],
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        if let Some(ct) = content_type {
            req = req.header(header::CONTENT_TYPE, ct);
        }
        // `x-test-peer` is not sent: it is the address the request connects from.
        let mut peer: std::net::IpAddr = [203, 0, 113, 9].into();
        for (name, value) in extra {
            if name.as_str() == "x-test-peer" {
                peer = value.parse().unwrap();
            } else {
                req = req.header(name, *value);
            }
        }
        let mut req = req.body(body.map_or_else(Body::empty, Body::from)).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((peer, 50000))));
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        if let Some(sc) = headers.get(header::SET_COOKIE) {
            let value = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
                .unwrap()
                .to_string();
            self.cookie = if value.is_empty() { None } else { Some(value) };
        }
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Reply {
            status,
            headers,
            body,
        }
    }

    async fn api(&mut self, query: &str) -> Value {
        let r = self
            .send(
                "GET",
                &format!("/w/api.php?{query}&format=json&formatversion=2"),
                None,
                None,
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn api_post(&mut self, form: &str) -> Value {
        let r = self
            .send(
                "POST",
                "/w/api.php",
                Some("application/x-www-form-urlencoded"),
                Some(format!("{form}&format=json&formatversion=2")),
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn rest(&mut self, method: &str, path: &str, body: Option<Value>) -> Reply {
        let body = body.map(|b| b.to_string());
        let ct = body.as_ref().map(|_| "application/json");
        self.send(method, &format!("{REST}{path}"), ct, body, &[])
            .await
    }

    async fn csrf(&mut self) -> String {
        self.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

/// Each instance's key file, by database: the command line's acts on its tenant are
/// signed with it (08 §8.3).
static KEY_FILES: std::sync::Mutex<Vec<(String, std::path::PathBuf)>> =
    std::sync::Mutex::new(Vec::new());

/// The key file of the instance at `database`.
fn key_file(database: &str) -> std::path::PathBuf {
    KEY_FILES
        .lock()
        .unwrap()
        .iter()
        .find(|(d, _)| d == database)
        .map(|(_, k)| k.clone())
        .expect("an instance made here")
}

/// A fresh instance (database `{DB}_{name}`) with Alice, its owner, logged in.
async fn instance(name: &str) -> (String, App, Client) {
    instance_with(name, None).await
}

/// [`instance`], the tenant adopting `adopt` (its base URL) when given.
async fn instance_with(name: &str, adopt: Option<String>) -> (String, App, Client) {
    instance_mirroring(name, adopt, vec![]).await
}

/// [`instance_with`], the instance mirroring `providers`.
async fn instance_mirroring(
    name: &str,
    adopt: Option<String>,
    providers: Vec<String>,
) -> (String, App, Client) {
    let database = fresh_database(name).await;
    let dir = std::env::temp_dir().join(format!("tsmoderation-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    KEY_FILES
        .lock()
        .unwrap()
        .push((database.clone(), dir.join("triplespace.key")));
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: Some("Library Base".into()),
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers,
        adopt,
        owner: Some(7),
        owner_name: "Alice".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    cheap_challenge(&database).await;
    let app = App::new(
        triplespace_db::scratch::pools(&database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let mut c = Client {
        router: router_with(app.clone(), triplespace_api_rest::routes()),
        cookie: None,
    };

    let t = c.api("action=query&meta=tokens&type=login").await;
    let login = t["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = c
        .api_post(&format!(
            "action=clientlogin&username=Alice&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(&login)
        ))
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    (database, app, c)
}

/// Registers an account, solving the challenge when one is offered, and gives its client and
/// what it was answered.
async fn registration(router: &Router, name: &str, password: &str) -> (Client, Value) {
    let mut a = Client {
        router: router.clone(),
        cookie: None,
    };
    let v = a
        .api("action=query&meta=authmanagerinfo&amirequestsfor=create&amimergerequestfields=1")
        .await;
    let challenge = v["query"]["authmanagerinfo"]["fields"]["tschallengeid"]["value"]
        .as_str()
        .map(|id| {
            let bits = scatter_challenge::Challenge::parse(id).unwrap().bits;
            format!(
                "&tschallengeid={}&tschallengesolution={}",
                enc(id),
                scatter_challenge::solve(id, bits)
            )
        })
        .unwrap_or_default();
    let token = a.api("action=query&meta=tokens&type=createaccount").await["query"]["tokens"]
        ["createaccounttoken"]
        .as_str()
        .unwrap()
        .to_string();
    let r = a
        .api_post(&format!(
            "action=createaccount&username={}&password={}&retype={}&createtoken={}&createreturnurl=https://{HOST}/{challenge}",
            enc(name),
            enc(password),
            enc(password),
            enc(&token)
        ))
        .await;
    (a, r)
}

/// Registers an account and logs it in.
async fn account(router: &Router, name: &str, password: &str) -> Client {
    let (mut a, r) = registration(router, name, password).await;
    assert_eq!(r["createaccount"]["status"], "PASS", "{r}");
    let token = a.api("action=query&meta=tokens&type=login").await["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = a
        .api_post(&format!(
            "action=clientlogin&username={}&password={}&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(name),
            enc(password),
            enc(&token)
        ))
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    a
}

/// Adds an account to a group with a membership record, as `userrights` will.
async fn grant(app: &App, name: &str, group: &str) {
    use scatter_ingest::store::{IngestStore as _, Sequence};
    use scatter_projection::Backend as _;
    let store = app.store();
    let mut cx = store.begin().await.unwrap();
    let key: String = cx
        .conn()
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2 AND local",
            &[&TENANT, &name],
        )
        .await
        .unwrap()
        .get(0);
    let actors = store
        .partition(&mut cx, TENANT, "actors")
        .await
        .unwrap()
        .unwrap();
    let mut d = triplespace_cli::common::draft(
        "scatter:v0/membership",
        &key,
        &serde_json::to_value(scatter_actors::membership::Membership::add(group, None)).unwrap(),
        &key,
        Some("test"),
        triplespace_api_action::edit::now_micros(),
    )
    .unwrap();
    d.logid = Some(
        store
            .next_id(&mut cx, TENANT, &Sequence::Log)
            .await
            .unwrap(),
    );
    scatter_ingest::write::append_projected(
        store,
        app.pipeline(),
        &mut cx,
        actors,
        d,
        scatter_projection::Budget::NONE,
    )
    .await
    .unwrap();
    store.commit(cx).await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn protect_delete_undelete_and_hide() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut c) = instance("main").await;
    let token = c.csrf().await;
    let t = enc(&token);
    let mut anon = Client {
        router: c.router.clone(),
        cookie: None,
    };

    // A page with two revisions.
    let e = c
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=First.&token={t}"
        ))
        .await;
    let page = e["edit"]["pageid"].as_u64().unwrap();
    c.api_post(&format!(
        "action=edit&title=Project:Scope&text=Second.&token={t}"
    ))
    .await;

    // The modules need a token and the right; an anonymous caller has neither.
    let r = anon
        .send(
            "POST",
            "/w/api.php",
            Some("application/x-www-form-urlencoded"),
            Some(
                "action=delete&title=Project:Scope&format=json&formatversion=2&token=%2B%5C".into(),
            ),
            &[],
        )
        .await;
    assert!(r.body["error"]["code"].is_string(), "{}", r.body);

    // A group the tenant does not have is refused by name, as `/acl` refuses it, and
    // nothing is protected: no `grant` here has made `board` exist.
    for protections in [
        "edit%3Dboard",
        "read%3Dboard",
        "edit%3Dsysop%7Cmove%3Dboard",
    ] {
        let p = c
            .api_post(&format!(
                "action=protect&title=Project:Scope&protections={protections}&token={t}"
            ))
            .await;
        assert_eq!(p["error"]["code"], "ts-unknown-group", "{p}");
    }
    let i = c
        .api("action=query&prop=info&inprop=protection&titles=Project:Scope")
        .await;
    assert_eq!(i["query"]["pages"][0]["protection"], json!([]), "{i}");

    // Protect, then change the protection.
    let p = c
        .api_post(&format!("action=protect&title=Project:Scope&protections=edit%3Dsysop%7Cmove%3Dsysop&expiry=infinite&reason=Vandalism&token={t}"))
        .await;
    assert_eq!(p["protect"]["protections"][0]["edit"], "sysop", "{p}");
    let p = c
        .api_post(&format!(
            "action=protect&title=Project:Scope&protections=edit%3Dautoconfirmed&token={t}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let r = c
        .api_post(&format!(
            "action=protect&title=Project:Scope&protections=edit%3Dsysop&cascade=1&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-no-cascade");

    // Delete: the page is missing for everyone, its title is free, and the protection
    // stays beside the deletion.
    let d = c
        .api_post(&format!(
            "action=delete&title=Project:Scope&reason=Spam&token={t}"
        ))
        .await;
    assert_eq!(d["delete"]["title"], "Library Base:Scope", "{d}");
    assert!(d["delete"]["logid"].is_u64());
    let q = anon
        .api("action=query&prop=info&titles=Project:Scope")
        .await;
    assert_eq!(q["query"]["pages"][0]["missing"], true, "{q}");
    let r = c
        .api_post(&format!("action=delete&title=Project:Scope&token={t}"))
        .await;
    assert_eq!(r["error"]["code"], "missingtitle", "{r}");

    // A new page takes the title; undeleting into it is refused.
    let e = c
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=Fresh.&createonly=1&token={t}"
        ))
        .await;
    let fresh = e["edit"]["pageid"].as_u64().unwrap();
    assert_ne!(fresh, page);
    let r = c
        .api_post(&format!("action=undelete&title=Project:Scope&token={t}"))
        .await;
    assert_eq!(r["error"]["code"], "ts-title-taken", "{r}");

    // Delete the new one: two deleted pages had the title, so undelete needs `pageid`.
    c.api_post(&format!("action=delete&title=Project:Scope&token={t}"))
        .await;
    let r = c
        .api_post(&format!("action=undelete&title=Project:Scope&token={t}"))
        .await;
    assert_eq!(r["error"]["code"], "ts-ambiguous-undelete", "{r}");
    assert_eq!(r["error"]["pageids"], json!([fresh, page]), "{r}");
    let u = c
        .api_post(&format!(
            "action=undelete&title=Project:Scope&pageid={fresh}&reason=Mistake&token={t}"
        ))
        .await;
    assert_eq!(u["undelete"]["title"], "Library Base:Scope", "{u}");
    assert_eq!(u["undelete"]["pageid"], fresh, "{u}");
    let q = anon
        .api("action=query&prop=info&titles=Project:Scope")
        .await;
    assert_eq!(q["query"]["pages"][0]["pageid"], fresh, "{q}");

    // Protection is enforced: a group Alice is not in may edit, she may not.
    let p = c
        .api_post(&format!(
            "action=protect&title=Project:Scope&protections=edit%3Dbot&token={t}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let r = c
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=Blocked.&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "protectedpage", "{r}");
    c.api_post(&format!(
        "action=protect&title=Project:Scope&protections=edit%3Dall&token={t}"
    ))
    .await;
    let r = c
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=Open.&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    assert!(
        r.get("warnings").is_none(),
        "an edit that changes the page: {r}"
    );
    // 18 §1.5 (0012 A90): lifting protection from a page that has none writes nothing,
    // and says so.
    let r = c
        .api_post(&format!(
            "action=protect&title=Project:Scope&protections=edit%3Dall&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    assert!(
        r["warnings"]["protect"]
            .to_string()
            .contains("Nothing was written."),
        "{r}"
    );

    // Create-protection reserves the title under a page ID; a create takes it once the
    // creator is admitted (Alice is in `owner`, not `bot`).
    let p = c
        .api_post(&format!(
            "action=protect&title=Project:Reserved&protections=create%3Dbot&token={t}"
        ))
        .await;
    let reserved = p["protect"]["pageid"].as_u64().expect("a reserved ID");
    let q = anon
        .api("action=query&prop=info&titles=Project:Reserved")
        .await;
    assert_eq!(q["query"]["pages"][0]["missing"], true, "{q}");
    let r = c
        .api_post(&format!(
            "action=edit&title=Project:Reserved&text=Mine.&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");
    let r = c
        .api_post(&format!(
            "action=protect&title=Project:Reserved&protections=edit%3Dsysop&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "missingtitle-createonly", "{r}");
    let p = c
        .api_post(&format!(
            "action=protect&title=Project:Reserved&protections=create%3Downer&token={t}"
        ))
        .await;
    assert_eq!(p["protect"]["pageid"], reserved, "{p}");
    let e = c
        .api_post(&format!(
            "action=edit&title=Project:Reserved&text=Mine.&token={t}"
        ))
        .await;
    assert_eq!(e["edit"]["pageid"], reserved, "{e}");
    let r = c
        .api_post(&format!(
            "action=protect&title=Project:Reserved&protections=create%3Downer&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "create-titleexists", "{r}");

    // Read protection before a page exists: a confidential reservation, which may name
    // only a group the protector is in.
    let r = c
        .api_post(&format!(
            "action=protect&title=Project:Secret&protections=read%3Dbot&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-locked-out", "{r}");
    let p = c
        .api_post(&format!(
            "action=protect&title=Project:Secret&protections=read%3Downer&token={t}"
        ))
        .await;
    let secret = p["protect"]["pageid"].as_u64().expect("a reserved ID");
    let e = c
        .api_post(&format!(
            "action=edit&title=Project:Secret&text=Hush.&token={t}"
        ))
        .await;
    assert_eq!(e["edit"]["pageid"], secret, "{e}");

    // The confidential page is absent for a principal outside the group, on every read
    // that looks it up, lists it, links to it or transcludes it (0056 §5; 09 §5.3), and
    // readable for the group.
    let i = anon
        .api("action=query&prop=info&titles=Project:Secret")
        .await;
    assert_eq!(i["query"]["pages"][0]["missing"], true, "{i}");
    let i = anon
        .api(&format!(
            "action=query&prop=revisions&pageids={secret}&rvprop=content"
        ))
        .await;
    assert_eq!(i["query"]["pages"][0]["missing"], true, "{i}");
    let i = c
        .api(&format!(
            "action=query&prop=revisions&pageids={secret}&rvprop=content"
        ))
        .await;
    assert_eq!(i["query"]["pages"][0]["pageid"], secret, "{i}");
    let p = anon.api("action=parse&page=Project:Secret").await;
    assert_eq!(p["error"]["code"], "missingtitle", "{p}");
    let p = c.api("action=parse&page=Project:Secret&prop=text").await;
    assert!(
        p["parse"]["text"].as_str().unwrap().contains("Hush."),
        "{p}"
    );
    let titles = |r: &Value, list: &str| -> Vec<String> {
        r["query"][list]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["title"].as_str().map(str::to_owned))
            .collect()
    };
    let a = anon.api("action=query&list=allpages&apnamespace=4").await;
    assert!(
        !titles(&a, "allpages").iter().any(|t| t.ends_with("Secret")),
        "{a}"
    );
    let a = c.api("action=query&list=allpages&apnamespace=4").await;
    assert!(
        titles(&a, "allpages").iter().any(|t| t.ends_with("Secret")),
        "{a}"
    );
    let rc = anon
        .api("action=query&list=recentchanges&rcprop=title%7Cids&rclimit=500")
        .await;
    assert!(
        !titles(&rc, "recentchanges")
            .iter()
            .any(|t| t.ends_with("Secret")),
        "{rc}"
    );
    let rc = c
        .api("action=query&list=recentchanges&rcprop=title%7Cids&rclimit=500")
        .await;
    assert!(
        titles(&rc, "recentchanges")
            .iter()
            .any(|t| t.ends_with("Secret")),
        "{rc}"
    );
    let l = anon.api("action=query&list=logevents&lelimit=500").await;
    assert!(
        !titles(&l, "logevents")
            .iter()
            .any(|t| t.ends_with("Secret")),
        "{l}"
    );
    let l = c.api("action=query&list=logevents&lelimit=500").await;
    assert!(
        titles(&l, "logevents")
            .iter()
            .any(|t| t.ends_with("Secret")),
        "{l}"
    );
    let r = anon.rest("GET", "/activity?limit=500", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(!r.body.to_string().contains("Secret"), "{}", r.body);
    // A public page that links to it and transcludes it: a red link and nothing of its
    // text for the outsider.
    c.api_post(&format!(
        "action=edit&title=Project:Index&text={}&token={t}",
        enc("See [[Project:Secret]]. {{Project:Secret}}")
    ))
    .await;
    let p = anon.api("action=parse&page=Project:Index&prop=text").await;
    let html = p["parse"]["text"].as_str().unwrap();
    assert!(!html.contains("Hush."), "{html}");
    assert!(html.contains("redlink=1"), "{html}");
    // And for a member of the group too: an include may not widen (0056 §6, Rule 2). The
    // public page is rendered once for everyone who reads it, so the restricted page it
    // transcludes behaves as if it did not exist, for every viewer.
    let p = c.api("action=parse&page=Project:Index&prop=text").await;
    let html = p["parse"]["text"].as_str().unwrap();
    assert!(
        !html.contains("Hush."),
        "a member sees the include widen: {html}"
    );
    assert!(html.contains("redlink=1"), "{html}");

    // A confidential `namespace` or `tenant` restriction hides every page under it, even
    // from the owner when the group is the suppression group, which `owner` does not
    // read as (0016 A37). The rows go into view.acl directly.
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    for target in [
        "acl:namespace:4".to_string(),
        format!("acl:tenant:{TENANT}"),
    ] {
        common::write_acl(&db, TENANT, &target, "suppress", "confidential", None).await;
        for who in [&mut anon, &mut c] {
            let i = who.api("action=query&prop=info&titles=Project:Index").await;
            assert_eq!(i["query"]["pages"][0]["missing"], true, "{target}: {i}");
            let a = who.api("action=query&list=allpages&apnamespace=4").await;
            assert!(titles(&a, "allpages").is_empty(), "{target}: {a}");
            let rc = who
                .api("action=query&list=recentchanges&rcprop=title&rclimit=500")
                .await;
            assert!(
                !titles(&rc, "recentchanges")
                    .iter()
                    .any(|t| t.ends_with("Index")),
                "{target}: {rc}"
            );
        }
        common::remove_acl(&db, TENANT, &target).await;
    }
    let i = anon
        .api("action=query&prop=info&titles=Project:Index")
        .await;
    assert!(i["query"]["pages"][0].get("missing").is_none(), "{i}");

    // Lifting a reservation before anyone creates the page frees the title.
    let p = c
        .api_post(&format!(
            "action=protect&title=Project:Free&protections=create%3Dbot&token={t}"
        ))
        .await;
    let held = p["protect"]["pageid"].as_u64().unwrap();
    c.api_post(&format!(
        "action=protect&title=Project:Free&protections=create%3Dall&token={t}"
    ))
    .await;
    let e = c
        .api_post(&format!(
            "action=edit&title=Project:Free&text=Open.&token={t}"
        ))
        .await;
    assert_ne!(e["edit"]["pageid"], held, "{e}");

    // A deleted page takes no read protection; its title can be reserved, and the
    // reservation then keeps the page from being undeleted into it.
    c.api_post(&format!(
        "action=edit&title=Project:Gone&text=Bye.&token={t}"
    ))
    .await;
    c.api_post(&format!("action=delete&title=Project:Gone&token={t}"))
        .await;
    let p = c
        .api_post(&format!(
            "action=protect&title=Project:Gone&protections=read%3Downer&token={t}"
        ))
        .await;
    assert!(p["protect"]["pageid"].is_u64(), "{p}");
    let r = c
        .api_post(&format!("action=undelete&title=Project:Gone&token={t}"))
        .await;
    assert_eq!(r["error"]["code"], "ts-title-taken", "{r}");

    // The log events.
    let l = anon.api("action=query&list=logevents&lelimit=50").await;
    let events: Vec<String> = l["query"]["logevents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            format!(
                "{}/{}",
                e["type"].as_str().unwrap_or("?"),
                e["action"].as_str().unwrap_or("?")
            )
        })
        .collect();
    for want in [
        "protect/protect",
        "protect/modify",
        "delete/delete",
        "delete/restore",
    ] {
        assert!(events.iter().any(|e| e == want), "{want} in {events:?}");
    }

    // Hide a revision's text and summary: `texthidden` and `commenthidden` in the page's
    // history, for everyone.
    let e = c
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=Libel.&token={t}"
        ))
        .await;
    let libel = e["edit"]["newrevid"].as_u64().unwrap();
    let h = c
        .api_post(&format!("action=revisiondelete&type=revision&ids={libel}&hide=content%7Ccomment&reason=Libel&token={t}"))
        .await;
    assert_eq!(h["revisiondelete"]["items"][0]["texthidden"], true, "{h}");
    assert_eq!(h["revisiondelete"]["items"][0]["commenthidden"], true);
    let r = anon
        .api(&format!(
            "action=query&prop=revisions&revids={libel}&rvprop=content%7Ccomment%7Cids"
        ))
        .await;
    let rev = &r["query"]["pages"][0]["revisions"][0];
    assert_eq!(rev["texthidden"], true, "{r}");
    assert_eq!(rev["commenthidden"], true);
    assert!(
        rev.get("content").is_none() && rev.get("slots").is_none(),
        "{rev}"
    );
    // Nor is it parsed, by its ID or as the page's latest (0023 §5).
    for ask in [format!("oldid={libel}"), "page=Project:Scope".to_string()] {
        let url = format!("action=parse&{ask}&prop=text%7Cwikitext");
        for p in [anon.api(&url).await, c.api(&url).await] {
            assert_eq!(p["error"]["code"], "permissiondenied", "{ask}: {p}");
            assert!(!p.to_string().contains("Libel"), "{ask}: {p}");
        }
    }
    // The record itself is published without its text part, which a page record keeps
    // beside the core three (01 §8; 0023 A23).
    let rec = c
        .api(&format!(
            "action=query&prop=revisions&revids={libel}&rvprop=ids%7Crecord"
        ))
        .await;
    let rec = &rec["query"]["pages"][0]["revisions"][0]["record"];
    let published = anon
        .rest(
            "GET",
            &format!("/record/{}/{}", rec["partition"], rec["offset"]),
            None,
        )
        .await;
    assert_eq!(published.status, StatusCode::OK, "{}", published.body);
    assert!(
        !published.body.to_string().contains("Libel"),
        "{}",
        published.body
    );
    let states: Vec<&str> = published.body["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["state"].as_str().unwrap())
        .collect();
    assert_eq!(states[0], "withheld", "{states:?}");
    assert_eq!(states[3], "withheld", "{states:?}");

    // It is not transcluded, not found by its words, and not the base of an addition.
    let p = anon
        .api("action=parse&text=%7B%7BProject:Scope%7D%7D&title=X&contentmodel=wikitext&prop=text")
        .await;
    assert!(!p.to_string().contains("Libel"), "{p}");
    let found = anon
        .api("action=query&list=search&srsearch=Libel&srnamespace=*")
        .await;
    assert_eq!(found["query"]["searchinfo"]["totalhits"], 0, "{found}");
    let by_title = anon
        .api("action=query&list=search&srsearch=Scope&srnamespace=*")
        .await;
    assert!(by_title.to_string().contains("Scope"), "{by_title}");
    assert!(!by_title.to_string().contains("Libel"), "{by_title}");
    let add = c
        .api_post(&format!(
            "action=edit&title=Project:Scope&appendtext=more&token={t}"
        ))
        .await;
    assert_eq!(add["error"]["code"], "missingcontent-pageid", "{add}");

    // An entity's revision with its content hidden: neither diff route shows a diff with
    // it on either side (09 §6.3), and a hidden summary is not carried by the other.
    let made = c
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Slander"}}}"#)
        ))
        .await;
    let q = made["entity"]["id"].as_str().unwrap().to_string();
    let r1 = made["entity"]["lastrevid"].as_u64().unwrap();
    let relabel = c
        .api_post(&format!(
            "action=wbsetlabel&id={q}&language=en&value=Fair&summary=tidy&token={t}"
        ))
        .await;
    let r2 = relabel["entity"]["lastrevid"].as_u64().unwrap();
    let recs = c
        .api(&format!(
            "action=query&prop=revisions&revids={r1}%7C{r2}&rvprop=ids%7Crecord"
        ))
        .await;
    let record = |revid: u64| {
        let r = recs["query"]["pages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|p| p["revisions"].as_array().unwrap())
            .find(|r| r["revid"] == revid)
            .unwrap_or_else(|| panic!("r{revid} in {recs}"));
        format!(
            "/entity/{q}/changes/{}/{}",
            r["record"]["partition"], r["record"]["offset"]
        )
    };
    let compare = format!("/entity/{q}/compare?source=local&from={r1}&to={r2}");
    let shown = anon.rest("GET", &compare, None).await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.body);
    assert!(shown.body.to_string().contains("Slander"));
    let h = c
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={r1}&hide=content&token={t}"
        ))
        .await;
    assert_eq!(h["revisiondelete"]["status"], "Success", "{h}");
    let h = c
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={r2}&hide=comment&token={t}"
        ))
        .await;
    assert_eq!(h["revisiondelete"]["status"], "Success", "{h}");
    for path in [compare.clone(), record(r1), record(r2)] {
        let r = anon.rest("GET", &path, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}: {}", r.body);
        assert_eq!(r.body["code"], "content-hidden", "{path}: {}", r.body);
        assert!(!r.body.to_string().contains("Slander"), "{path}");
    }
    let h = c
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={r1}&show=content&token={t}"
        ))
        .await;
    assert_eq!(h["revisiondelete"]["status"], "Success", "{h}");
    let r = anon.rest("GET", &compare, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["to"]["commenthidden"], true, "{}", r.body);
    assert!(r.body["to"]["comment"].is_null(), "{}", r.body);
    assert!(!r.body.to_string().contains("tidy"), "{}", r.body);

    // Showing the comment again leaves the text hidden.
    let h = c
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={libel}&show=comment&token={t}"
        ))
        .await;
    assert!(
        h["revisiondelete"]["items"][0]
            .get("commenthidden")
            .is_none(),
        "{h}"
    );
    assert_eq!(h["revisiondelete"]["items"][0]["texthidden"], true);
    let l = anon
        .api("action=query&list=logevents&letype=delete&lelimit=50")
        .await;
    assert!(
        l["query"]["logevents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "revision"),
        "{l}"
    );

    // Suppressing: the writer marks the record, so the bit and the `suppress/revision`
    // event follow the tenant's suppression group without the projections reading it.
    let h = c
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={libel}&hide=user&suppress=yes&token={t}"
        ))
        .await;
    assert!(h.get("error").is_none(), "{h}");
    let r = c
        .api(&format!(
            "action=query&prop=revisions&revids={libel}&rvprop=user%7Cids"
        ))
        .await;
    assert_eq!(
        r["query"]["pages"][0]["revisions"][0]["suppressed"], true,
        "{r}"
    );
    // The suppression log is the suppression group's (09 §6.5); the owner is not in it.
    let l = c
        .api("action=query&list=logevents&letype=suppress&lelimit=50")
        .await;
    assert_eq!(l["query"]["logevents"], json!([]), "{l}");
    grant(&app, "Alice", "suppress").await;
    let l = c
        .api("action=query&list=logevents&letype=suppress&lelimit=50")
        .await;
    assert!(
        l["query"]["logevents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "revision"),
        "{l}"
    );

    // A thread deleted through action=delete answers 410 on the thread route.
    let r = c
        .rest("POST", "/thread", Some(json!({"subject": "Q", "target": {"kind": "page", "id": fresh}, "text": "Hi", "token": token})))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let title = r.body["title"].as_str().unwrap().to_string();
    let base = r.body["base"].as_u64().unwrap();
    let read = c.rest("GET", &format!("/thread/{thread}"), None).await;
    let first = read.body["posts"][0]["id"].as_u64().unwrap();

    // Protecting the home talk page stops posting there.
    let home = read.body["home"]["talk_page_id"]
        .as_u64()
        .unwrap_or_else(|| panic!("a home talk page in {}", read.body));
    let p = c
        .api_post(&format!(
            "action=protect&pageid={home}&protections=edit%3Dbot&token={t}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let r = c
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": first, "text": "Me too", "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["code"], "protectedpage", "{}", r.body);
    c.api_post(&format!(
        "action=protect&pageid={home}&protections=edit%3Dall&token={t}"
    ))
    .await;
    let r = c
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": first, "text": "Me too", "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let d = c
        .api_post(&format!(
            "action=delete&title={}&token={t}",
            enc(&format!("Thread:{title}"))
        ))
        .await;
    assert!(d.get("error").is_none(), "{d}");
    assert_eq!(
        anon.rest("GET", &format!("/thread/{thread}"), None)
            .await
            .status,
        StatusCode::GONE
    );

    // The export scope (0103 §1; 0006 A30, A31): what an anonymous reader may not read is
    // left out of the bundle and listed, so it verifies clean; the confidential page's
    // records are leaves alone, and the libel revision's hidden content is withheld.
    let bundle = std::env::temp_dir().join(format!("tsmoderation-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&bundle);
    triplespace_cli::log_bundle::export(&triplespace_cli::log_bundle::Export {
        database: database.clone(),
        scope: triplespace_cli::log_bundle::Scope::Export,
        tenant: Some(TENANT.into()),
        out: bundle.clone(),
        without_private: false,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let opened = scatter_integrity::bundle::Bundle::open(&bundle).unwrap();
    assert_eq!(opened.manifest().scope, "export");
    let reports = opened
        .verify(scatter_integrity::verify::Level::Bodies, None, None)
        .await;
    for r in &reports {
        assert!(r.is_clean(), "{:?}", r.problems);
    }
    assert!(reports.iter().map(|r| r.withheld).sum::<u64>() > 0);
    assert!(
        opened
            .manifest()
            .partitions
            .iter()
            .all(|p| p.name != "accounts" && p.name != "log"),
        "only public partitions are exported"
    );
    // 01 §8.1 (0103 A15): the tenant's `config` goes with them, and in it the `graph:` record naming
    // each exported partition, present in full, so the bundle needs nothing else.
    {
        use scatter_log::store::LogStore as _;
        let partitions = &opened.manifest().partitions;
        let config = partitions
            .iter()
            .find(|p| p.name == "config")
            .expect("the tenant's config is exported");
        let config_head = opened.store().head(config.partition).await.unwrap();
        let mut graphs = std::collections::BTreeSet::new();
        for offset in 0..config_head.size {
            let slot = opened.store().read(config.partition, offset).await.unwrap();
            if let Some(r) = slot.record()
                && let Some(key) = r.header().key.as_deref()
                && let Some(name) = key.strip_prefix("graph:")
                && !r.body().content().is_erased()
            {
                graphs.insert(name.to_string());
            }
        }
        for p in partitions {
            assert!(graphs.contains(&p.name), "graph:{} in {graphs:?}", p.name);
        }
    }
    let db = triplespace_cli::common::connect(&database).await.unwrap();
    let locate = |sql: &'static str, arg: i64| {
        let db = &db;
        async move {
            db.query(sql, &[&TENANT, &arg])
                .await
                .unwrap()
                .iter()
                .map(|r| {
                    (
                        scatter_log_postgres::ids::partition_from_db(r.get(0)),
                        u64::try_from(r.get::<_, i64>(1)).unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        }
    };
    let libel_at = locate(
        "SELECT partition, \"offset\" FROM view.activity WHERE tenant = $1 AND revid = $2",
        i64::try_from(libel).unwrap(),
    )
    .await;
    let (lp, lo) = libel_at[0];
    let listed = opened.withheld()[&lp][&lo]
        .clone()
        .expect("parts, not the whole record");
    assert!(listed.contains(&scatter_log::body::CONTENT), "{listed:?}");
    // The record route shows it the same way (0012 §5; 17 §1.1): the content is its
    // commitment, named in `withheld`, and the leaf is unchanged.
    let shown = anon
        .send(
            "GET",
            &format!("/w/rest.php/triplespace/v0/record/{lp}/{lo}"),
            None,
            None,
            &[],
        )
        .await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.body);
    assert_eq!(
        shown.body["parts"][0]["state"], "withheld",
        "{}",
        shown.body
    );
    assert!(shown.body["parts"][0]["value"].is_null());
    assert!(
        shown.body["withheld"]
            .as_array()
            .unwrap()
            .contains(&json!(scatter_log::body::CONTENT))
    );
    let secret_at = locate(
        "SELECT partition, \"offset\" FROM view.activity WHERE tenant = $1 AND target_kind = 2 AND target_id = $2::bigint::text",
        i64::try_from(secret).unwrap(),
    )
    .await;
    assert!(!secret_at.is_empty());
    // Its edit, in `pages`; its protection event is in the internal `log`, not exported.
    let exported: Vec<(u64, u64)> = secret_at
        .into_iter()
        .filter(|(sp, _)| {
            opened
                .manifest()
                .partitions
                .iter()
                .any(|p| p.partition == *sp)
        })
        .collect();
    assert!(!exported.is_empty());
    for (sp, so) in exported {
        assert_eq!(
            opened.withheld()[&sp][&so],
            None,
            "the confidential page's record is a leaf alone"
        );
        let shown = anon
            .send(
                "GET",
                &format!("/w/rest.php/triplespace/v0/record/{sp}/{so}"),
                None,
                None,
                &[],
            )
            .await;
        assert_eq!(shown.status, StatusCode::OK);
        assert!(
            shown.body["header"].is_null() && shown.body["leaf"].is_string(),
            "a leaf alone, as compacted: {}",
            shown.body
        );
    }
    let _ = std::fs::remove_dir_all(&bundle);

    // A `records` export shows them the same way (21 §4.4; 0047 §8.2): the libel
    // revision's content is withheld and still proved, and the confidential page is
    // missing, as an absent one is.
    triplespace_cli::log_bundle::checkpoint(&triplespace_cli::log_bundle::Checkpoint {
        database: database.clone(),
        key_file: std::env::temp_dir()
            .join(format!("tsmoderation-{}-main", std::process::id()))
            .join("triplespace.key"),
        tenant: None,
        take_over: false,
    })
    .await
    .unwrap();
    let body = json!({
        "format": "records",
        "pages": ["Project:Scope", "Project:Secret"],
        "history": true,
    })
    .to_string();
    let mut req = Request::builder()
        .method("POST")
        .uri("/w/rest.php/triplespace/v0/export")
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let resp = anon.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let file =
        std::env::temp_dir().join(format!("tsmoderation-records-{}.cbor", std::process::id()));
    std::fs::write(&file, &bytes).unwrap();
    let (export, reports) = triplespace_cli::log_bundle::verify_records(&file, None).unwrap();
    let _ = std::fs::remove_file(&file);
    assert_eq!(export.missing, ["Project:Secret"]);
    for r in &reports {
        assert!(r.is_clean(), "{:?}", r.problems);
    }
    assert!(
        reports.iter().map(|r| r.withheld).sum::<u64>() >= 1,
        "{reports:?}"
    );
    let libel_entry = export
        .partitions
        .iter()
        .filter(|p| p.partition == lp)
        .flat_map(|p| &p.entries)
        .find(|e| e.offset == lo)
        .expect("the libel revision is exported");
    assert!(matches!(
        &libel_entry.shown,
        scatter_integrity::records::Shown::Record { withheld, .. } if withheld.contains(&scatter_log::body::CONTENT)
    ));

    // An erased part still verifies as erased (0006 §7, §9.4; 01 §8.3): the libel
    // revision's comment is erased in the log, as an erasure leaves it, with its leaf;
    // the export proves the record as before, counts the part erased rather than
    // withheld, and the record route shows it `erased`. The part is erased in the store
    // directly, which is what an erasure does to the record; `moderation/erasure.rs` tests
    // the erasures themselves.
    {
        let (mut db, conn) = database
            .parse::<Config>()
            .unwrap()
            .connect(NoTls)
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let tx = db.transaction().await.unwrap();
        scatter_log_postgres::log::erase_parts(&tx, lp, lo, &[scatter_log::body::COMMENT], None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let mut req = Request::builder()
        .method("POST")
        .uri("/w/rest.php/triplespace/v0/export")
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"format": "records", "pages": ["Project:Scope"], "history": true}).to_string(),
        ))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let resp = anon.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let file =
        std::env::temp_dir().join(format!("tsmoderation-erased-{}.cbor", std::process::id()));
    std::fs::write(&file, &bytes).unwrap();
    let (export, reports) = triplespace_cli::log_bundle::verify_records(&file, None).unwrap();
    let _ = std::fs::remove_file(&file);
    for r in &reports {
        assert!(r.is_clean(), "{:?}", r.problems);
    }
    assert!(
        reports.iter().map(|r| r.erased).sum::<u64>() >= 1,
        "{reports:?}"
    );
    let libel_entry = export
        .partitions
        .iter()
        .filter(|p| p.partition == lp)
        .flat_map(|p| &p.entries)
        .find(|e| e.offset == lo)
        .expect("the libel revision is still exported");
    match &libel_entry.shown {
        scatter_integrity::records::Shown::Record { record, withheld } => {
            assert!(
                withheld.contains(&scatter_log::body::CONTENT),
                "{withheld:?}"
            );
            assert!(
                !withheld.contains(&scatter_log::body::COMMENT),
                "{withheld:?}"
            );
            assert!(record.body().parts()[scatter_log::body::COMMENT].is_erased());
        }
        other @ scatter_integrity::records::Shown::Leaf(_) => panic!("{other:?}"),
    }
    let shown = anon
        .send(
            "GET",
            &format!("/w/rest.php/triplespace/v0/record/{lp}/{lo}"),
            None,
            None,
            &[],
        )
        .await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.body);
    assert_eq!(
        shown.body["parts"][scatter_log::body::COMMENT]["state"],
        "erased",
        "{}",
        shown.body
    );
}

/// Confidentiality holds against administrators outside the group (0056 A18; 09 §4.5,
/// §5.2, §5.3): a sysop outside `board` can neither find, delete, unprotect nor
/// revision-delete a board page; deleting it keeps `board` beside the deletion group, so
/// the deletion is invisible outside `board` and undeleting restores the restriction; and
/// `security.restrictions = none` refuses a new confidential restriction.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn confidentiality_holds_against_administrators_outside_the_group() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("outsiders").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Carol", "board").await;
    let t = enc(&alice.csrf().await);
    let bt = enc(&bob.csrf().await);

    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Minutes&text=Secret+minutes.&token={t}"
        ))
        .await;
    let page = e["edit"]["pageid"].as_u64().unwrap();
    let revid = e["edit"]["newrevid"].as_u64().unwrap();
    let p = alice
        .api_post(&format!(
            "action=protect&title=Project:Minutes&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let missing = |r: &Value| r["query"]["pages"][0]["missing"] == true;
    assert!(missing(
        &bob.api("action=query&prop=info&titles=Project:Minutes")
            .await
    ));
    assert!(!missing(
        &carol
            .api("action=query&prop=info&titles=Project:Minutes")
            .await
    ));

    // Bob holds delete, protect and deleterevision, and none of them reaches the page.
    let r = bob
        .api_post(&format!("action=delete&title=Project:Minutes&token={bt}"))
        .await;
    assert_eq!(r["error"]["code"], "missingtitle", "{r}");
    let r = bob
        .api_post(&format!("action=delete&pageid={page}&token={bt}"))
        .await;
    assert_eq!(r["error"]["code"], "nosuchpageid", "{r}");
    let r = bob
        .api_post(&format!(
            "action=protect&title=Project:Minutes&protections=read%3Dall&token={bt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");
    let r = bob
        .api_post(&format!(
            "action=protect&pageid={page}&protections=read%3Dall&token={bt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "nosuchpageid", "{r}");
    let r = bob
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={revid}&hide=content&token={bt}"
        ))
        .await;
    assert!(r.to_string().contains("nosuchrevid"), "{r}");
    assert!(!missing(
        &carol
            .api("action=query&prop=info&titles=Project:Minutes")
            .await
    ));

    // Alice deletes it. The deletion is not shown outside board, Bob cannot undelete
    // what he cannot see, and undeleting brings the restriction back.
    let d = alice
        .api_post(&format!("action=delete&title=Project:Minutes&token={t}"))
        .await;
    assert!(d.get("error").is_none(), "{d}");
    let logs = |r: &Value| r["query"]["logevents"].to_string();
    for who in [&mut anon, &mut bob] {
        let l = who.api("action=query&list=logevents&lelimit=500").await;
        assert!(!logs(&l).contains("Minutes"), "{l}");
    }
    let l = carol.api("action=query&list=logevents&lelimit=500").await;
    assert!(logs(&l).contains("Minutes"), "{l}");
    let r = bob
        .api_post(&format!("action=undelete&title=Project:Minutes&token={bt}"))
        .await;
    assert_eq!(r["error"]["code"], "cantundelete", "{r}");
    let u = alice
        .api_post(&format!("action=undelete&title=Project:Minutes&token={t}"))
        .await;
    assert!(u.get("error").is_none(), "{u}");
    for who in [&mut anon, &mut bob] {
        assert!(missing(
            &who.api("action=query&prop=info&titles=Project:Minutes")
                .await
        ));
    }
    assert!(!missing(
        &carol
            .api("action=query&prop=info&titles=Project:Minutes")
            .await
    ));

    // security.restrictions = none: no new confidential restriction, but protecting
    // `edit` on a page that already has one keeps it and is allowed.
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let set = |v: &'static str| {
        let db = &db;
        async move {
            db.execute(
                "INSERT INTO view.registry (tenant, kind, code, config, \"offset\")
                 VALUES ('', 'tenancy', 'security.restrictions', $1, 0)
                 ON CONFLICT (tenant, kind, code) DO UPDATE SET config = EXCLUDED.config",
                &[&json!({"kind": "tenancy", "value": v})],
            )
            .await
            .unwrap();
        }
    };
    set("none").await;
    alice
        .api_post(&format!(
            "action=edit&title=Project:Agenda&text=Next+time.&token={t}"
        ))
        .await;
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Agenda&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-policy", "{r}");
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Minutes&protections=edit%3Dsysop&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    assert!(missing(
        &anon
            .api("action=query&prop=info&titles=Project:Minutes")
            .await
    ));
    set("any").await;
}

/// Moderation records stay with what they are about (09 §6.3, §6.5): a suppression's log
/// event is for the suppression group alone; a revision-deletion event on a confidential
/// page is absent with the page; and a hidden username is attributed to nobody outside the
/// group, in every feed and in lookups by name.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn moderation_records_stay_with_their_targets() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("records").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Carol", "board").await;
    let t = enc(&alice.csrf().await);
    let events = |r: &Value| -> Vec<(String, u64)> {
        r["query"]["logevents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    format!(
                        "{}/{}",
                        e["type"].as_str().unwrap_or("?"),
                        e["action"].as_str().unwrap_or("?")
                    ),
                    e["logid"].as_u64().unwrap_or(0),
                )
            })
            .collect()
    };

    // Suppressing a revision's comment: `suppress/revision`, for the suppression group.
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Open&text=Hello.&summary=Abuse&token={t}"
        ))
        .await;
    let open = e["edit"]["newrevid"].as_u64().unwrap();
    let h = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={open}&hide=comment&suppress=yes&token={t}"
        ))
        .await;
    assert!(h.get("error").is_none(), "{h}");
    for who in [&mut anon, &mut bob, &mut alice] {
        let l = who.api("action=query&list=logevents&lelimit=500").await;
        assert!(
            !events(&l).iter().any(|(k, _)| k.starts_with("suppress/")),
            "{l}"
        );
    }
    grant(&app, "Alice", "suppress").await;
    let l = alice.api("action=query&list=logevents&lelimit=500").await;
    assert!(
        events(&l).iter().any(|(k, _)| k == "suppress/revision"),
        "{l}"
    );

    // Hiding a revision of a confidential page: the event goes with the page.
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Minutes&text=Secret.&token={t}"
        ))
        .await;
    let minutes = e["edit"]["newrevid"].as_u64().unwrap();
    alice
        .api_post(&format!(
            "action=protect&title=Project:Minutes&protections=read%3Dboard&token={t}"
        ))
        .await;
    let h = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={minutes}&hide=comment&token={t}"
        ))
        .await;
    assert!(h.get("error").is_none(), "{h}");
    let l = carol.api("action=query&list=logevents&lelimit=500").await;
    let revdel: Vec<u64> = events(&l)
        .into_iter()
        .filter(|(k, _)| k == "delete/revision")
        .map(|(_, id)| id)
        .collect();
    assert_eq!(revdel.len(), 1, "{l}");
    for who in [&mut anon, &mut bob] {
        let l = who.api("action=query&list=logevents&lelimit=500").await;
        assert!(!events(&l).iter().any(|(_, id)| *id == revdel[0]), "{l}");
    }

    // Hiding Carol's name, as `suppress/hide-user` will: nothing writes actor ACLs yet, so
    // the row goes into view.acl directly.
    let ct = enc(&carol.csrf().await);
    carol
        .api_post(&format!(
            "action=edit&title=Project:Carol&text=Mine.&token={ct}"
        ))
        .await;
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let key: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Carol'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    common::write_acl(
        &db,
        TENANT,
        &format!("acl:actor:{key}"),
        "suppress",
        "moderation",
        None,
    )
    .await;
    let rc = "action=query&list=recentchanges&rcprop=title%7Cuser&rclimit=500";
    for who in [&mut anon, &mut bob] {
        let r = who.api(rc).await;
        assert!(!r.to_string().contains("\"user\":\"Carol\""), "{r}");
        assert!(r.to_string().contains("\"userhidden\":true"), "{r}");
        let u = who
            .api("action=query&list=usercontribs&ucuser=Carol&uclimit=50")
            .await;
        assert_eq!(u["query"]["usercontribs"], json!([]), "{u}");
    }
    // Alice is in `suppress` now: the name is hers to see.
    let r = alice.api(rc).await;
    assert!(r.to_string().contains("\"user\":\"Carol\""), "{r}");
    let u = alice
        .api("action=query&list=usercontribs&ucuser=Carol&uclimit=50")
        .await;
    assert!(
        !u["query"]["usercontribs"].as_array().unwrap().is_empty(),
        "{u}"
    );
}

/// `/acl/{kind}/{id}` (0016 §7; 0056 §13; 18 §3.2): a namespace and a page ACL set, read
/// and retired over REST; a namespace confidential to `board` hides its pages from
/// everyone outside it, the owner among them unless it has joined; an outsider cannot see,
/// change or retire the ACL; the refusals.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn acl_routes_set_read_and_retire() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("aclroutes").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Carol", "board").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    let bt = bob.csrf().await;
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Index&text=Hello.&token={t}"
        ))
        .await;
    let page = e["edit"]["pageid"].as_u64().unwrap();
    let missing = |r: &Value| r["query"]["pages"][0]["missing"] == true;
    let info = "action=query&prop=info&titles=Project:Index";

    // A namespace confidential to board.
    let r = alice
        .rest(
            "PUT",
            "/acl/namespace/4",
            Some(json!({"restrictions": {"read": {"group": "board"}}, "reason": "Board only", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["visibility"]["groups"],
        json!(["board"]),
        "{}",
        r.body
    );
    assert!(r.body["logid"].is_u64(), "{}", r.body);
    for who in [&mut anon, &mut bob] {
        assert!(missing(&who.api(info).await));
        let g = who.rest("GET", "/acl/namespace/4", None).await;
        assert_eq!(g.status, StatusCode::NOT_FOUND, "{}", g.body);
        assert_eq!(g.body["code"], "ts-no-target");
    }
    assert!(!missing(&carol.api(info).await));
    let g = carol.rest("GET", "/acl/namespace/4", None).await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    assert_eq!(g.body["acl"]["read_kind"], "confidential", "{}", g.body);

    // Bob holds protect and still cannot touch it: it does not exist for him.
    let r = bob
        .rest("DELETE", "/acl/namespace/4", Some(json!({"token": bt})))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let r = bob
        .rest(
            "PUT",
            "/acl/namespace/4",
            Some(json!({"restrictions": {"edit": {"group": "sysop"}}, "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    // Alice retires it.
    let r = alice
        .rest(
            "DELETE",
            "/acl/namespace/4",
            Some(json!({"reason": "Open again", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["acl"], Value::Null, "{}", r.body);
    assert!(!missing(&anon.api(info).await));
    let r = alice
        .rest("DELETE", "/acl/namespace/4", Some(json!({"token": at})))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["code"], "ts-no-acl");

    // A page protected over REST, as action=protect would.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{page}"),
            Some(json!({"restrictions": {"edit": {"group": "sysop", "expiry": "infinite"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ct = enc(&carol.csrf().await);
    let e = carol
        .api_post(&format!(
            "action=edit&title=Project:Index&text=Mine.&token={ct}"
        ))
        .await;
    assert_eq!(e["error"]["code"], "protectedpage", "{e}");
    let g = anon.rest("GET", &format!("/acl/page/{page}"), None).await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    assert_eq!(g.body["acl"]["restrictions"]["edit"]["group"], "sysop");
    assert_eq!(g.body["visibility"]["public"], true);

    // Refusals.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{page}"),
            Some(json!({"restrictions": {"edit": {"group": "nosuchgroup"}}, "token": at})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-unknown-group", "{}", r.body);
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{page}"),
            Some(json!({"restrictions": {"read": {"group": "suppress"}}, "token": at})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-locked-out", "{}", r.body);
    let r = alice.rest("GET", "/acl/entity/Q1", None).await;
    assert_eq!(r.body["code"], "ts-no-target", "no Q1 here: {}", r.body);
    let r = alice.rest("GET", "/acl/entity/WDQ42", None).await;
    assert_eq!(r.body["code"], "ts-not-supported", "mirrored: {}", r.body);
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{page}"),
            Some(json!({"restrictions": {"edit": {"group": "sysop"}}})),
        )
        .await;
    assert_eq!(r.body["code"], "badtoken", "{}", r.body);
    alice
        .api_post(&format!("action=delete&title=Project:Index&token={t}"))
        .await;
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{page}"),
            Some(json!({"restrictions": {"edit": {"group": "sysop"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["code"], "ts-deleted");
}

/// A page's `Cache-Tag` is one name (03 §9.6, §10.1; 11 §4.6): the tag an anonymous
/// response about a page carries is the tag that `action=purge` of the page, by title or by
/// ID, and a read ACL on it queue in `ops.purge`, as `GET /purges` lists it, so a proxy
/// purging from the queue evicts the response. Every public answer also carries its
/// tenant's tag, which a namespace's read ACL queues (0014 A36).
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_page_response_and_its_purge_share_a_tag() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("pagetag").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Alice", "board").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Tagged&text=Hello.&token={t}"
        ))
        .await;
    let page = e["edit"]["pageid"].as_u64().unwrap();
    let expected = format!("page:{page}");

    // The response: an anonymous parse of the page.
    let r = anon
        .send(
            "GET",
            "/w/api.php?action=parse&page=Project:Tagged&prop=text&format=json&formatversion=2",
            None,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let tenant_tag = format!("tenant:{TENANT}");
    let tags = r.headers["cache-tag"].to_str().unwrap().to_string();
    assert_eq!(tags, format!("{expected}, {tenant_tag}"));
    let carried = expected.clone();

    // 0014 §6 (A36): the pages `action=query` lists are its tags, in either format.
    for fv in ["1", "2"] {
        let r = anon
            .send(
                "GET",
                &format!(
                    "/w/api.php?action=query&prop=revisions&rvprop=content&titles=Project:Tagged&format=json&formatversion={fv}"
                ),
                None,
                None,
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(
            r.headers["cache-tag"].to_str().unwrap(),
            format!("{expected}, {tenant_tag}"),
            "formatversion={fv}"
        );
    }
    // A signed-in answer is private, and carries no tags.
    let r = alice
        .send(
            "GET",
            "/w/api.php?action=query&prop=info&titles=Project:Tagged&format=json",
            None,
            None,
            &[],
        )
        .await;
    assert!(r.headers.get("cache-tag").is_none(), "{:?}", r.headers);

    // The queue: `action=purge` of the page, by its title and by its ID.
    for target in [
        "titles=Project:Tagged".to_string(),
        format!("pageids={page}"),
    ] {
        let r = alice.api_post(&format!("action=purge&{target}")).await;
        assert_eq!(r["purge"][0]["purged"], true, "{r}");
    }
    let q = alice.rest("GET", "/purges", None).await;
    assert_eq!(q.status, StatusCode::OK, "{}", q.body);
    let purged: Vec<&str> = q.body["purges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["reason"] == "purge")
        .filter_map(|p| p["tag"].as_str())
        .collect();
    assert_eq!(purged, [carried.as_str(); 2], "{}", q.body);

    // The queue: a read ACL on the page. One confidential to a group queues the tenant's
    // tag and that of its suggestion lists with the page's own (0126 A52, A53).
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{page}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "reason": "Board only", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let q = alice.rest("GET", "/purges", None).await;
    assert_eq!(q.status, StatusCode::OK, "{}", q.body);
    let mut queued: Vec<&str> = q.body["purges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["reason"] == "acl")
        .filter_map(|p| p["tag"].as_str())
        .collect();
    queued.sort_unstable();
    let suggest = format!("suggest:{TENANT}");
    assert_eq!(
        queued,
        [carried.as_str(), suggest.as_str(), tenant_tag.as_str()],
        "{}",
        q.body
    );

    // 0057 §14: a target the caller may not read answers as missing, exactly as a title
    // that names nothing does, and queues nothing; who may read it still purges it.
    let before = q.body["purges"].as_array().unwrap().len();
    for target in [
        "titles=Project:Tagged".to_string(),
        format!("pageids={page}"),
    ] {
        let r = anon.api_post(&format!("action=purge&{target}")).await;
        assert_eq!(r["purge"][0]["missing"], true, "{r}");
        assert!(r["purge"][0].get("purged").is_none(), "{r}");
    }
    let nothing = anon
        .api_post("action=purge&titles=Project:No_such_page_at_all")
        .await;
    let hidden = anon.api_post("action=purge&titles=Project:Tagged").await;
    assert_eq!(
        hidden["purge"][0]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        nothing["purge"][0]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        "a hidden page and a missing one answer alike"
    );
    let q = alice.rest("GET", "/purges", None).await;
    assert_eq!(
        q.body["purges"].as_array().unwrap().len(),
        before,
        "{}",
        q.body
    );
    let r = alice.api_post("action=purge&titles=Project:Tagged").await;
    assert_eq!(r["purge"][0]["purged"], true, "{r}");

    // At most 50 targets in one request, titles and page IDs together.
    let fifty: Vec<String> = (0..50).map(|i| format!("Project:T{i}")).collect();
    let r = alice
        .api_post(&format!("action=purge&titles={}", enc(&fifty.join("|"))))
        .await;
    assert_eq!(r["purge"].as_array().unwrap().len(), 50, "{r}");
    let r = alice
        .api_post(&format!(
            "action=purge&titles={}&pageids={page}",
            enc(&fifty.join("|"))
        ))
        .await;
    assert_eq!(r["error"]["code"], "toomanyvalues", "{r}");

    // A read ACL on a namespace queues the tenant's tag, which every public answer of the
    // tenant carries: the proxy's counterpart of the visibility epoch's bump (0014 A36).
    let r = alice
        .rest(
            "PUT",
            "/acl/namespace/4",
            Some(json!({"restrictions": {"read": {"group": "board"}}, "reason": "Board only", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let q = alice.rest("GET", "/purges", None).await;
    let queued: Vec<&str> = q.body["purges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["reason"] == "acl")
        .filter_map(|p| p["tag"].as_str())
        .collect();
    assert!(queued.contains(&"ns:4"), "{}", q.body);
    assert!(queued.contains(&tenant_tag.as_str()), "{}", q.body);
}

/// What a stub purge address was sent, a request each: its method and path, its
/// `Authorization`, its `xkey-purge` and its body.
type Recorded = std::sync::Arc<std::sync::Mutex<Vec<(String, String, String, String)>>>;

/// A cache's purge address on this machine ([`stub_cache`]).
struct StubCache {
    address: SocketAddr,
    recorded: Recorded,
    /// While set, the address answers 502.
    failing: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Serves a cache's purge address: it records each request, and fails while told to.
async fn stub_cache() -> StubCache {
    let recorded: Recorded = std::sync::Arc::default();
    let failing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cache = {
        let (seen, failing) = (recorded.clone(), failing.clone());
        Router::new().fallback(move |req: Request<Body>| {
            let (seen, failing) = (seen.clone(), failing.clone());
            async move {
                let (parts, body) = req.into_parts();
                let header = |n: &str| {
                    parts
                        .headers
                        .get(n)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string()
                };
                let line = format!("{} {}", parts.method, parts.uri.path());
                let (auth, keys) = (header("authorization"), header("xkey-purge"));
                let body = body.collect().await.unwrap().to_bytes();
                let body = String::from_utf8_lossy(&body).into_owned();
                seen.lock().unwrap().push((line, auth, keys, body));
                if failing.load(std::sync::atomic::Ordering::SeqCst) {
                    StatusCode::BAD_GATEWAY
                } else {
                    StatusCode::OK
                }
            }
        })
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, cache).await;
    });
    StubCache {
        address,
        recorded,
        failing,
    }
}

/// A purge hook of `app`'s instance at a stub address, which stands for the cache in
/// front of it (03 §9.6 step 3), and what the address is sent. The hook's first pass is
/// run here, so that it is sent everything queued from now on and nothing from before.
async fn stub_hook(app: &App) -> (triplespace_api_action::purge_hook::Hook, Recorded) {
    use triplespace_api_action::purge_hook::{Hook, client, pass};
    let stub = stub_cache().await;
    let hook = Hook::new(
        &format!("http://{}/purge/{{tenant}}", stub.address),
        "POST",
        None,
        None,
    )
    .unwrap();
    assert_eq!(pass(app.pool(), &client(), &hook).await, Ok(0));
    (hook, stub.recorded)
}

/// The tags a stub purge address was sent as JSON bodies ([`stub_hook`]).
fn purged(recorded: &Recorded) -> std::collections::BTreeSet<String> {
    recorded
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, _, _, body)| serde_json::from_str::<Value>(body).ok())
        .flat_map(|body| {
            body["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// An instance for the erasure battery (0126 §3; 03 §9.11).
struct Battery {
    database: String,
    app: App,
    /// The owner, logged in.
    alice: Client,
    /// L1, where a test Valkey is given (`TRIPLESPACE_TEST_VALKEY_URL`).
    l1: Option<triplespace_cache::L1>,
    /// The purge hook that stands for the cache in front of the instance, past its first
    /// pass, and what it was sent.
    hook: triplespace_api_action::purge_hook::Hook,
    recorded: Recorded,
}

/// A server on `database` with no rate limits, which are set before a server's first
/// request: a probe refused for being one of many proves nothing.
fn unlimited(database: &str, farm: triplespace_projections::Farm) -> App {
    let app = App::new(
        // Fewer connections than probes in flight, so that a handler that takes a second
        // connection from a pool while holding one, rather than its request's
        // ([`triplespace_db::lease`]), deadlocks a test rather than a server.
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm,
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    assert!(app.set_rate_limits(scatter_actors::ratelimit::RateLimitPolicy::default()));
    app
}

/// [`instance`] as the erasure battery needs it: the source `lb` loaded
/// ([`marker::loaded_source`]), and then a second server on the database, which Alice's
/// session holds on, with no rate limits, a blob store in a temporary directory, L1 where
/// a test Valkey is given, answers written for a cache that is purged (03 §9.6 step 3),
/// and a stub purge hook past its first pass.
async fn instance_for_battery(name: &str) -> Battery {
    let (database, _, mut alice) = instance(name).await;
    // Before the update stream is on: a load refills the stream when it ends and begins a
    // new epoch of it (0032 A18).
    marker::loaded_source(&database).await;
    let app = unlimited(
        &database,
        triplespace_cli::common::farm_at(&database).await.unwrap(),
    );
    assert!(app.set_purges(true));
    let blobs =
        std::env::temp_dir().join(format!("tsmoderation-{}-{name}-blobs", std::process::id()));
    let _ = std::fs::remove_dir_all(&blobs);
    app.set_blobs(scatter_blob::BlobStore::filesystem(&blobs).unwrap());
    let l1 = l1::with_l1(&app, &database).await;
    alice.router = router_with(app.clone(), triplespace_api_rest::routes());
    let (hook, recorded) = stub_hook(&app).await;
    Battery {
        database,
        app,
        alice,
        l1,
        hook,
        recorded,
    }
}

/// The purge queue's consumer (03 §9.6; 0056 §7, A30, A32): a hook seen for the first
/// time starts at the queue's end; a restriction's tag is then sent to it, as a JSON
/// body or in a header; a hook that fails keeps its position and is sent the tag again.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_purge_hook_sends_what_is_queued() {
    use triplespace_api_action::purge_hook::{Hook, client, pass};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("purgehook").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let mut pages = Vec::new();
    for title in ["Project:One", "Project:Two", "Project:Three"] {
        let e = alice
            .api_post(&format!("action=edit&title={title}&text=Hello.&token={t}"))
            .await;
        pages.push(e["edit"]["pageid"].as_u64().unwrap());
    }

    // A cache's purge address: it records each request, and fails while told to.
    let StubCache {
        address,
        recorded: seen,
        failing,
    } = stub_cache().await;
    let http = client();
    let restrict = |page: u64| {
        (
            format!("/acl/page/{page}"),
            json!({"restrictions": {"read": {"group": "board"}}, "token": at}),
        )
    };

    // The first pass of a new hook sends nothing: what was queued before it existed was
    // never in the cache it purges.
    let (path, body) = restrict(pages[0]);
    let r = alice.rest("PUT", &path, Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let json_hook = Hook::new(
        &format!("http://{address}/purge/{{tenant}}"),
        "POST",
        None,
        Some("Bearer s3cret"),
    )
    .unwrap();
    assert_eq!(pass(app.pool(), &http, &json_hook).await, Ok(0));
    assert!(seen.lock().unwrap().is_empty());

    // A restriction after that is sent: the page's tag, in a JSON body, with the
    // tenant in the URL and the Authorization header.
    let (path, body) = restrict(pages[1]);
    let r = alice.rest("PUT", &path, Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let sent = pass(app.pool(), &http, &json_hook).await.unwrap();
    assert!(sent >= 1, "{sent}");
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        let (path, auth, _, body) = &seen[0];
        assert_eq!(path, &format!("POST /purge/{TENANT}"));
        assert_eq!(auth, "Bearer s3cret");
        let body: Value = serde_json::from_str(body).unwrap();
        let tags: Vec<&str> = body["tags"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            tags.contains(&format!("page:{}", pages[1]).as_str()),
            "{tags:?}"
        );
        assert!(
            !tags.contains(&format!("page:{}", pages[0]).as_str()),
            "{tags:?}"
        );
    }
    // Nothing new: nothing sent.
    assert_eq!(pass(app.pool(), &http, &json_hook).await, Ok(0));
    assert_eq!(seen.lock().unwrap().len(), 1);

    // A hook that fails keeps its position, and is sent the same tag when it answers.
    let (path, body) = restrict(pages[2]);
    let r = alice.rest("PUT", &path, Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    failing.store(true, std::sync::atomic::Ordering::SeqCst);
    let e = pass(app.pool(), &http, &json_hook).await.unwrap_err();
    assert!(e.contains("502"), "{e}");
    assert!(
        !e.contains("s3cret") && !e.contains(&address.to_string()),
        "{e}"
    );
    failing.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(pass(app.pool(), &http, &json_hook).await.unwrap() >= 1);
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3, "{seen:?}");
        let third = format!("page:{}", pages[2]);
        assert!(
            seen[1].3.contains(&third) && seen[2].3.contains(&third),
            "{seen:?}"
        );
    }

    // The same tags in a header, for a cache that takes them so: another address is
    // another hook, with a position of its own.
    let header_hook = Hook::new(
        &format!("http://{address}/keys"),
        "PURGE",
        Some("xkey-purge"),
        None,
    )
    .unwrap();
    assert_eq!(pass(app.pool(), &http, &header_hook).await, Ok(0));
    let r = alice
        .api_post(&format!("action=purge&pageids={}", pages[0]))
        .await;
    assert_eq!(r["purge"][0]["purged"], true, "{r}");
    assert_eq!(pass(app.pool(), &http, &header_hook).await, Ok(1));
    {
        let seen = seen.lock().unwrap();
        let (path, auth, keys, body) = seen.last().unwrap();
        assert_eq!(path, "PURGE /keys");
        assert_eq!(auth, "");
        assert_eq!(keys, &format!("page:{}", pages[0]));
        assert_eq!(body, "");
    }

    // What a hook is refused for.
    assert!(Hook::new("ftp://cache/purge", "POST", None, None).is_err());
    assert!(Hook::new("http://cache/purge", "PO ST", None, None).is_err());
    assert!(Hook::new("http://cache/purge", "POST", Some("bad header"), None).is_err());
}

/// Subpages and sets (09 §4.4, §4.7): a confidential page hides its subpages, and a create
/// under it is a restricted title; a confidential set hides its members and their
/// subpages, its own log events, and itself; members come and go with the record.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn subpages_and_sets_enclose() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("sets").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Carol", "board").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    let bt = enc(&bob.csrf().await);
    let mut ids = std::collections::HashMap::new();
    for title in ["Board", "Board/Minutes", "Other", "Other/Sub", "Public"] {
        let e = alice
            .api_post(&format!(
                "action=edit&title={}&text=Text.&token={t}",
                enc(&format!("Project:{title}"))
            ))
            .await;
        ids.insert(title, e["edit"]["pageid"].as_u64().unwrap());
    }
    let missing = |r: &Value| r["query"]["pages"][0]["missing"] == true;
    let info = |title: &str| {
        format!(
            "action=query&prop=info&titles={}",
            enc(&format!("Project:{title}"))
        )
    };

    // A confidential page encloses its subpages.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{}", ids["Board"]),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for who in [&mut anon, &mut bob] {
        assert!(missing(&who.api(&info("Board/Minutes")).await));
    }
    assert!(!missing(&carol.api(&info("Board/Minutes")).await));
    let e = bob
        .api_post(&format!(
            "action=edit&title={}&text=Peek.&token={bt}",
            enc("Project:Board/New")
        ))
        .await;
    assert_eq!(e["error"]["code"], "ts-restricted-title", "{e}");
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/page/{}", ids["Board"]),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(!missing(&anon.api(&info("Board/Minutes")).await));

    // A confidential set.
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(json!({
                "name": "Board papers",
                "restrictions": {"read": {"group": "board"}},
                "members": [{"kind": "page", "id": ids["Other"]}],
                "reason": "Papers",
                "token": at,
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let set = r.body["id"].as_u64().expect("a set ID");
    let created = r.body["logid"].as_u64().unwrap();
    for who in [&mut anon, &mut bob] {
        assert!(missing(&who.api(&info("Other")).await));
        assert!(missing(&who.api(&info("Other/Sub")).await));
        assert!(!missing(&who.api(&info("Public")).await));
        let g = who.rest("GET", &format!("/acl/set/{set}"), None).await;
        assert_eq!(g.status, StatusCode::NOT_FOUND, "{}", g.body);
        let l = who.api("action=query&list=logevents&lelimit=500").await;
        assert!(
            !l.to_string().contains(&format!("\"logid\":{created}")),
            "{l}"
        );
    }
    assert!(!missing(&carol.api(&info("Other/Sub")).await));
    let g = carol.rest("GET", &format!("/acl/set/{set}"), None).await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    assert_eq!(g.body["acl"]["name"], "Board papers");
    let l = carol.api("action=query&list=logevents&lelimit=500").await;
    assert!(
        l.to_string().contains(&format!("\"logid\":{created}")),
        "{l}"
    );

    // Members come and go; Bob cannot touch a set he cannot see.
    let r = alice
        .rest(
            "POST",
            &format!("/acl/set/{set}/members"),
            Some(json!({"kind": "page", "id": ids["Public"], "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(missing(&anon.api(&info("Public")).await));
    let r = alice
        .rest(
            "POST",
            &format!("/acl/set/{set}/members"),
            Some(json!({"kind": "page", "id": ids["Public"], "token": at})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-already-member", "{}", r.body);
    let r = alice
        .rest(
            "POST",
            &format!("/acl/set/{set}/members"),
            Some(json!({"kind": "entity", "id": "Q1", "token": at})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-no-target", "no Q1 here: {}", r.body);
    let bob_token = bob.csrf().await;
    let r = bob
        .rest(
            "POST",
            &format!("/acl/set/{set}/members"),
            Some(json!({"kind": "page", "id": ids["Board"], "token": bob_token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/set/{set}/members/page/{}", ids["Public"]),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(!missing(&anon.api(&info("Public")).await));
    assert!(missing(&anon.api(&info("Other")).await));

    // Retiring the set frees its members.
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/set/{set}"),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(!missing(&anon.api(&info("Other/Sub")).await));
    let g = alice.rest("GET", &format!("/acl/set/{set}"), None).await;
    assert_eq!(g.status, StatusCode::NOT_FOUND, "{}", g.body);
}

/// A private tenant (09 §4.7; 18 §2.2): with its `tenant` ACL restricted to a group,
/// everything of it, pages, feeds, entities and search, is absent for those outside the
/// group, who may not write to it either; `siteinfo` tells them its name and that it is
/// private, and nothing else; its ACL is public; `security.restrictions = tenant` allows
/// it but not a confidential page.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn a_private_tenant_is_absent_for_outsiders() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("private").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Carol", "board").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    alice
        .api_post(&format!(
            "action=edit&title=Project:Index&text=Hello.&token={t}"
        ))
        .await;
    let item = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Thingamajig"}}}"#)
        ))
        .await;
    let q = item["entity"]["id"].as_str().expect("an item").to_string();

    // security.restrictions = tenant: the tenant may be private, a page may not be.
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    db.execute(
        "INSERT INTO view.registry (tenant, kind, code, config, \"offset\")
         VALUES ('', 'tenancy', 'security.restrictions', $1, 0)
         ON CONFLICT (tenant, kind, code) DO UPDATE SET config = EXCLUDED.config",
        &[&json!({"kind": "tenancy", "value": "tenant"})],
    )
    .await
    .unwrap();
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Index&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-policy", "{r}");
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/tenant/{TENANT}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "reason": "Private", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let bob_token = bob.csrf().await;
    let r = bob
        .rest(
            "DELETE",
            &format!("/acl/tenant/{TENANT}"),
            Some(json!({"token": bob_token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);

    let get_q = format!("action=wbgetentities&ids={q}");
    let search = "action=wbsearchentities&search=Thingamajig&language=en";
    let si = "action=query&meta=siteinfo&siprop=general%7Ctriplespace%7Cnamespaces";
    for who in [&mut anon, &mut bob] {
        let i = who.api("action=query&prop=info&titles=Project:Index").await;
        assert_eq!(i["query"]["pages"][0]["missing"], true, "{i}");
        let i = who.api("action=query&titles=Project:Index").await;
        assert_eq!(i["query"]["pages"][0]["missing"], true, "{i}");
        let rc = who.api("action=query&list=recentchanges&rclimit=50").await;
        assert_eq!(rc["query"]["recentchanges"], json!([]), "{rc}");
        let e = who.api(&get_q).await;
        assert!(e["entities"][&q].get("missing").is_some(), "{e}");
        let s = who.api(search).await;
        assert_eq!(s["search"], json!([]), "{s}");
        let h = who.rest("GET", &format!("/entity/{q}/history"), None).await;
        assert_eq!(h.status, StatusCode::NOT_FOUND, "{}", h.body);
        let s = who.api(si).await;
        assert_eq!(s["query"]["general"]["private"], true, "{s}");
        assert!(s["query"]["general"]["sitename"].is_string(), "{s}");
        assert!(s["query"]["general"].get("generator").is_none(), "{s}");
        assert!(s["query"].get("namespaces").is_none(), "{s}");
        assert_eq!(s["query"]["triplespace"]["visibility"], "private", "{s}");
        assert!(s["query"]["triplespace"].get("sitelinks").is_none(), "{s}");
        assert!(
            s["query"]["triplespace"].get("capabilities").is_none(),
            "{s}"
        );
        let g = who
            .rest("GET", &format!("/acl/tenant/{TENANT}"), None)
            .await;
        assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    }
    // What a private tenant answers an outsider is made by the tenant's `read` ACL, so it
    // is not among what no purge can change, and the web tier may not keep it without
    // asking (03 §10.2; 0057 A25): kept for a minute, it hid a wiki made public from the
    // readers of its site for that long.
    let mut fresh = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    for alone in [
        "action=query&meta=siteinfo",
        "action=query&meta=allmessages&ammessages=mainpage",
    ] {
        let r = fresh
            .send(
                "GET",
                &format!("/w/api.php?{alone}&format=json"),
                None,
                None,
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let cc = r.headers["cache-control"].to_str().unwrap();
        assert!(!cc.contains("max-age=60"), "{alone}: {cc}");
    }
    let bt = enc(&bob.csrf().await);
    let w = bob
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={bt}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Intruder"}}}"#)
        ))
        .await;
    assert_eq!(w["error"]["code"], "permissiondenied", "{w}");
    let w = bob
        .api_post(&format!(
            "action=edit&title=Project:Index&text=Mine.&token={bt}"
        ))
        .await;
    assert_eq!(w["error"]["code"], "ts-restricted-title", "{w}");

    // Carol, a reader, sees all of it, and is told the wiki is private.
    let e = carol.api(&get_q).await;
    assert!(e["entities"][&q].get("missing").is_none(), "{e}");
    let s = carol.api(search).await;
    assert_eq!(s["search"][0]["id"], q.as_str(), "{s}");
    let s = carol.api(si).await;
    assert!(s["query"].get("namespaces").is_some(), "{s}");
    assert_eq!(s["query"]["triplespace"]["visibility"], "private", "{s}");

    // Retiring the restriction makes it public again.
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/tenant/{TENANT}"),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let e = anon.api(&get_q).await;
    assert!(e["entities"][&q].get("missing").is_none(), "{e}");
    let s = anon.api(si).await;
    assert_eq!(s["query"]["triplespace"]["visibility"], "public", "{s}");
    db.execute(
        "UPDATE view.registry SET config = $1 WHERE tenant = '' AND kind = 'tenancy' AND code = 'security.restrictions'",
        &[&json!({"kind": "tenancy", "value": "any"})],
    )
    .await
    .unwrap();
}

/// Rebuilding one partition replays only the ACLs it holds: a tenant ACL (config) survives
/// a rebuild of the tenant log, and a page ACL (log) survives one of the config partition.
#[tokio::test(flavor = "multi_thread")]
async fn a_partition_rebuild_keeps_the_other_partitions_acls() {
    use scatter_ingest::store::IngestStore as _;
    use scatter_projection::Backend as _;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("rebuild").await;
    grant(&app, "Alice", "board").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    alice
        .api_post(&format!(
            "action=edit&title=Project:Index&text=Hello.&token={t}"
        ))
        .await;
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Index&protections=edit%3Dsysop&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/tenant/{TENANT}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "reason": "Private", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    let connect = || async {
        let (c, conn) = database
            .parse::<Config>()
            .unwrap()
            .connect(NoTls)
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        c
    };
    let db = connect().await;
    let targets = || async {
        let mut v: Vec<String> = db
            .query("SELECT target FROM view.acl WHERE tenant = $1", &[&TENANT])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        v.sort();
        v
    };
    let before = targets().await;
    assert_eq!(before.len(), 2, "{before:?}");
    let (log, config) = {
        let store = app.store();
        let mut cx = store.begin().await.unwrap();
        let log = store
            .partition(&mut cx, TENANT, "log")
            .await
            .unwrap()
            .unwrap();
        let config = store
            .partition(&mut cx, TENANT, "config")
            .await
            .unwrap()
            .unwrap();
        store.rollback(cx).await.unwrap();
        (log, config)
    };
    let store = app
        .accounts_store()
        .clone()
        .waits_for_reads(std::time::Duration::ZERO);
    for partition in [log, config] {
        let log_store = scatter_log_postgres::PgLog::new(connect().await);
        app.pipeline()
            .rebuild(&store, &log_store, &[partition], 500)
            .await
            .unwrap();
        // The views are whole again, for what this looks at: the other partitions' are
        // still empty, and are not asked about (0013 A133, A134).
        assert_eq!(store.backend().rebuilt(&[]).await.unwrap(), []);
        assert_eq!(targets().await, before, "after rebuilding {partition:#x}");
    }
}

impl Client {
    async fn userrights(&mut self, form: &str) -> Value {
        let t = self
            .api("action=query&meta=tokens&type=userrights")
            .await["query"]["tokens"]["userrightstoken"]
            .as_str()
            .unwrap()
            .to_string();
        self.api_post(&format!("action=userrights&{form}&token={}", enc(&t)))
            .await
    }
}

/// Delegated administration (09 §3.2–3.6; 0016 A35–A38): `action=userrights` under
/// `userrights` and under a group's delegation lists, group definitions over `/group`,
/// a scoped group's rights holding only within its scope, `read-all` and `owner` reading
/// everything but the suppression group's, the last owner kept, and the CLI appointing one.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn delegated_administration() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("delegation").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut dave = account(&alice.router, "Dave", "dave-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };

    // The owner holds userrights: Bob becomes a bureaucrat, publicly.
    let r = alice
        .userrights("user=Bob&add=bureaucrat&reason=Trusted")
        .await;
    assert_eq!(r["userrights"]["added"], json!(["bureaucrat"]), "{r}");
    assert_eq!(r["userrights"]["user"], "Bob");
    let r = alice
        .api_post("action=userrights&user=Bob&add=sysop&token=x")
        .await;
    assert_eq!(
        r["error"]["code"], "badtoken",
        "the userrights token, not csrf: {r}"
    );
    let r = carol.userrights("user=Dave&add=sysop").await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    let r = bob.userrights("user=Dave&add=owner").await;
    assert_eq!(
        r["error"]["code"], "permissiondenied",
        "only owners make owners: {r}"
    );
    let r = bob.userrights("user=Dave&add=user").await;
    assert_eq!(r["error"]["code"], "permissiondenied", "implicit: {r}");
    let r = bob.userrights("user=Dave&add=nonesuch").await;
    assert_eq!(r["error"]["code"], "badvalue", "{r}");
    // A span from now is an expiry too (MediaWiki's forms take them), and `list=users`
    // reports the memberships with their expiries: what `Special:UserRights` shows.
    let r = bob
        .userrights("user=Dave&add=sysop&expiry=1%20week&reason=Trial")
        .await;
    assert_eq!(r["userrights"]["added"], json!(["sysop"]), "{r}");
    let u = anon
        .api("action=query&list=users&ususers=Dave|Nobody&usprop=groups|groupmemberships|blockinfo")
        .await;
    let users = u["query"]["users"].as_array().unwrap();
    assert_eq!(users[0]["name"], "Dave", "{u}");
    assert!(
        users[0]["groups"]
            .as_array()
            .unwrap()
            .contains(&json!("sysop")),
        "{u}"
    );
    let m = &users[0]["groupmemberships"][0];
    assert_eq!(m["group"], "sysop", "{u}");
    assert!(
        m["expiry"].as_str().unwrap().starts_with("20") && m["expiry"] != "infinity",
        "a week from now: {u}"
    );
    assert!(users[0].get("blockexpiry").is_none(), "{u}");
    assert_eq!(users[1]["missing"], true, "{u}");
    let r = bob.userrights("user=Dave&add=board&expiry=soon").await;
    assert_eq!(r["error"]["code"], "invalidexpiry", "{r}");
    let r = bob.userrights("user=Dave&remove=sysop").await;
    assert_eq!(r["userrights"]["removed"], json!(["sysop"]), "{r}");
    let g = anon
        .api("action=query&meta=siteinfo&siprop=usergroups")
        .await;
    let groups = g["query"]["usergroups"].as_array().unwrap();
    assert!(
        groups
            .iter()
            .any(|g| g["name"] == "user" && g.get("implicit").is_some()),
        "implicit groups are marked: {g}"
    );
    assert!(
        groups
            .iter()
            .any(|g| g["name"] == "sysop" && g.get("implicit").is_none()),
        "{g}"
    );
    let l = anon.api("action=query&list=logevents&letype=rights").await;
    let bobs = l["query"]["logevents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["params"]["group"] == "bureaucrat")
        .cloned()
        .unwrap_or_default();
    assert_eq!(bobs["title"], "User:Bob", "titled by name, not key: {l}");

    // Bob, a bureaucrat, defines a department: hr-admins run hr's membership, and may
    // delete and protect in the Project namespace only.
    let bt = bob.csrf().await;
    let r = bob
        .rest(
            "PUT",
            "/group/hr",
            Some(json!({"permissions": [], "reason": "HR", "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["source"], "tenant");
    let def = json!({"permissions": ["delete", "protect"], "within": ["namespace:4"], "adds": ["hr"], "removes": ["hr"], "token": bt});
    let r = bob.rest("PUT", "/group/hr-admins", Some(def.clone())).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["group"]["within"], json!(["namespace:4"]));
    for bad in [
        json!({"permissions": ["block"], "within": ["namespace:4"], "token": bt}),
        json!({"permissions": [], "adds": ["bureaucrat"], "token": bt}),
    ] {
        let r = bob.rest("PUT", "/group/badly", Some(bad)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
        assert_eq!(r.body["code"], "ts-invalid-group");
    }
    // 0016 §3 (A47); 09 §3.2: a change of `includes` is a `rights/includes` event anyone
    // can read, naming the group and what was added and removed; a write that leaves
    // `includes` alone writes none, and retiring the record removes what it included.
    let r = bob
        .rest(
            "PUT",
            "/group/hr-readers",
            Some(json!({"permissions": [], "includes": ["hr"], "reason": "auditors", "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = bob
        .rest(
            "PUT",
            "/group/hr-readers",
            Some(json!({"permissions": ["read"], "includes": ["hr"], "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = bob
        .rest(
            "PUT",
            "/group/hr-readers",
            Some(json!({"permissions": [], "includes": ["hr-admins"], "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = bob
        .rest("DELETE", "/group/hr-readers", Some(json!({"token": bt})))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let l = anon
        .api("action=query&list=logevents&letype=rights&leprop=type|user|comment|details&lelimit=500")
        .await;
    let mut events: Vec<Value> = l["query"]["logevents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "includes")
        .cloned()
        .collect();
    events.reverse();
    let told: Vec<&Value> = events.iter().map(|e| &e["params"]).collect();
    assert_eq!(
        told,
        [
            &json!({"group": "hr-readers", "added": ["hr"], "removed": []}),
            &json!({"group": "hr-readers", "added": ["hr-admins"], "removed": ["hr"]}),
            &json!({"group": "hr-readers", "added": [], "removed": ["hr-admins"]}),
        ],
        "{events:?}"
    );
    assert_eq!(events[0]["user"], "Bob", "{events:?}");
    assert_eq!(
        events[0]["comment"], "/* rights/includes */ auditors",
        "{events:?}"
    );

    let ct = carol.csrf().await;
    let r = carol
        .rest(
            "PUT",
            "/group/hr",
            Some(json!({"permissions": ["delete"], "token": ct})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let s = anon
        .api("action=query&meta=siteinfo&siprop=usergroups")
        .await;
    let hra = s["query"]["usergroups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "hr-admins")
        .cloned()
        .unwrap();
    assert_eq!(hra["add"], json!(["hr"]), "{hra}");

    // Carol, an hr-admin, adds others to hr, and to nothing else, and not herself.
    let r = bob.userrights("user=Carol&add=hr-admins").await;
    assert_eq!(r["userrights"]["added"], json!(["hr-admins"]), "{r}");
    let r = carol.userrights("user=Dave&add=hr").await;
    assert_eq!(r["userrights"]["added"], json!(["hr"]), "{r}");
    for form in ["user=Dave&add=sysop", "user=Carol&add=hr"] {
        let r = carol.userrights(form).await;
        assert_eq!(r["error"]["code"], "permissiondenied", "{form}: {r}");
    }
    let r = carol.userrights("user=Dave&remove=hr").await;
    assert_eq!(r["userrights"]["removed"], json!(["hr"]), "{r}");
    let u = carol
        .api("action=query&meta=userinfo&uiprop=rights|changeablegroups")
        .await;
    let rights = &u["query"]["userinfo"]["rights"];
    assert!(
        !rights.as_array().unwrap().contains(&json!("delete")),
        "{u}"
    );
    assert_eq!(
        u["query"]["userinfo"]["ts-scopedrights"]["delete"],
        json!(["namespace:4"]),
        "{u}"
    );
    assert_eq!(
        u["query"]["userinfo"]["changeablegroups"]["add"],
        json!(["hr"]),
        "{u}"
    );

    // Her rights hold in the Project namespace and nowhere else.
    let at = enc(&alice.csrf().await);
    for title in ["Project:Handbook", "User:Alice", "Project:Other"] {
        let e = alice
            .api_post(&format!("action=edit&title={title}&text=Text.&token={at}"))
            .await;
        assert_eq!(e["edit"]["result"], "Success", "{title}: {e}");
    }
    let ct = enc(&ct);
    let r = carol
        .api_post(&format!("action=delete&title=Project:Handbook&token={ct}"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = carol
        .api_post(&format!("action=delete&title=User:Alice&token={ct}"))
        .await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    let r = carol
        .api_post(&format!(
            "action=protect&title=Project:Other&protections=edit%3Dsysop&token={ct}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = carol
        .api_post(&format!(
            "action=protect&title=User:Alice&protections=edit%3Dsysop&token={ct}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");

    // read-all and owner read every confidential target but the suppression group's.
    let r = bob.userrights("user=Dave&add=read-all").await;
    assert_eq!(r["userrights"]["added"], json!(["read-all"]), "{r}");
    grant(&app, "Alice", "board").await;
    alice
        .api_post(&format!(
            "action=protect&title=Project:Other&protections=read%3Dboard&token={at}"
        ))
        .await;
    let info = "action=query&prop=info&titles=Project:Other";
    assert_eq!(anon.api(info).await["query"]["pages"][0]["missing"], true);
    assert_eq!(carol.api(info).await["query"]["pages"][0]["missing"], true);
    assert!(
        dave.api(info).await["query"]["pages"][0]
            .get("missing")
            .is_none()
    );
    let dt = enc(&dave.csrf().await);
    let r = dave
        .api_post(&format!(
            "action=edit&title=Project:Other&text=Mine.&token={dt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "protectedpage", "reading only: {r}");

    // The last owner may not leave while a right is held by no other group with a member.
    let r = alice.userrights("user=Alice&remove=owner").await;
    assert_eq!(r["error"]["code"], "ts-last-owner", "{r}");
    // The command line appoints an owner, and the second may let the first go... while
    // something still needs owner, neither may be the last to leave.
    triplespace_cli::rights::run_member(triplespace_cli::rights::Member::Add(
        triplespace_cli::rights::MemberArgs {
            at: triplespace_cli::rights::Tenant {
                key_file: key_file(&database),
                database: database.clone(),
                tenant: TENANT.into(),
                reason: "Second owner".into(),
            },
            user: "Bob".into(),
            group: "owner".into(),
            expiry: None,
        },
    ))
    .await
    .unwrap();
    let r = bob.userrights("user=Alice&remove=owner").await;
    assert_eq!(r["userrights"]["removed"], json!(["owner"]), "{r}");
    let r = bob.userrights("user=Bob&remove=owner").await;
    assert_eq!(r["error"]["code"], "ts-last-owner", "{r}");
    let _ = &mut dave;
}

impl Client {
    async fn notifications(&mut self, extra: &str) -> Value {
        self.api(&format!("action=query&meta=notifications{extra}"))
            .await
    }
}

/// Accountability (09 §3.3, §4.5, §6.3; 16 §5.2; 0021 A17, A19): `rights` and
/// `group-join` notifications through Echo's modules, `action=block` and `unblock` with
/// their log events and `hidename`, and the empty-group report.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn accountability() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, _app, mut alice) = instance("accountability").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut dave = account(&alice.router, "Dave", "dave-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let at = alice.csrf().await;

    // A group that announces its joins; Carol is in it before Bob joins.
    let r = alice
        .rest(
            "PUT",
            "/group/board",
            Some(json!({"permissions": [], "notify_joins": true, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for form in [
        "user=Carol&add=board",
        "user=Carol&add=sysop",
        "user=Bob&add=board&reason=Welcome",
        "user=Dave&add=sysop",
    ] {
        let r = alice.userrights(form).await;
        assert!(r.get("error").is_none(), "{form}: {r}");
    }

    let n = bob.notifications("&notprop=list|count").await;
    let list = n["query"]["notifications"]["list"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(list.len(), 1, "{n}");
    assert_eq!(list[0]["type"], "user-rights");
    assert_eq!(list[0]["agent"]["name"], "Alice");
    assert_eq!(list[0]["title"]["text"], "Bob");
    assert_eq!(list[0]["ts-params"]["group"], "board");
    assert_eq!(n["query"]["notifications"]["rawcount"], 1, "{n}");
    let n = carol.notifications("").await;
    let types: Vec<Value> = n["query"]["notifications"]["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["type"].clone())
        .collect();
    // Her own two rights changes, and Bob's join of a group that announces joins; nothing
    // for Dave's join of sysop, which does not, though she is in it.
    assert_eq!(
        types,
        vec![
            json!("ts-group-join"),
            json!("user-rights"),
            json!("user-rights")
        ],
        "{n}"
    );
    // Nothing of her own acts: only the instance making her owner, which names the
    // operator.
    let n = alice.notifications("").await;
    let list = n["query"]["notifications"]["list"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(list.len(), 1, "{n}");
    assert_eq!(list[0]["ts-params"]["group"], "owner");
    assert_eq!(list[0]["agent"]["ts-instance"], true);
    let r = anon.api("action=query&meta=notifications").await;
    assert_eq!(r["error"]["code"], "login-required", "{r}");
    let ct = enc(&carol.csrf().await);
    let r = carol
        .api_post(&format!("action=echomarkread&all=1&token={ct}"))
        .await;
    assert_eq!(r["echomarkread"]["rawcount"], 0, "{r}");
    let n = carol.notifications("&notfilter=!read").await;
    assert_eq!(n["query"]["notifications"]["list"], json!([]), "{n}");
    let r = carol
        .api_post(&format!("action=echomarkseen&type=all&token={ct}"))
        .await;
    assert_eq!(r["query"]["echomarkseen"]["result"], "success", "{r}");

    // Blocks: logged, enforced, and notified.
    let dt = enc(&dave.csrf().await);
    dave.api_post(&format!(
        "action=edit&title=Project:Dave&text=Mine.&token={dt}"
    ))
    .await;
    let t = enc(&at);
    let bt = enc(&bob.csrf().await);
    let r = bob
        .api_post(&format!("action=block&user=Dave&token={bt}"))
        .await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    let r = alice
        .api_post(&format!("action=block&user=Dave&reason=Spam&token={t}"))
        .await;
    assert_eq!(r["block"]["user"], "Dave", "{r}");
    let r = dave
        .api_post(&format!(
            "action=edit&title=Project:Dave&text=More.&token={dt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "blocked", "blocked: {r}");
    let r = alice
        .api_post(&format!("action=block&user=Dave&token={t}"))
        .await;
    assert_eq!(r["error"]["code"], "alreadyblocked", "{r}");
    let r = alice
        .api_post(&format!(
            "action=block&user=Dave&reblock=1&hidename=1&expiry=2099-01-01T00:00:00Z&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ipb_expiry_temp", "{r}");
    let r = alice
        .api_post(&format!(
            "action=block&user=Dave&reblock=1&hidename=1&token={t}"
        ))
        .await;
    assert_eq!(r["block"]["hidename"], true, "{r}");
    let block_id = r["block"]["id"].as_u64().unwrap();
    let l = bob.api("action=query&list=logevents&letype=block").await;
    let actions: Vec<Value> = l["query"]["logevents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].clone())
        .collect();
    assert_eq!(actions, vec![json!("reblock"), json!("block")], "{l}");
    let u = anon
        .api("action=query&list=usercontribs&ucuser=Dave&uclimit=50")
        .await;
    assert_eq!(
        u["query"]["usercontribs"],
        json!([]),
        "the name is hidden: {u}"
    );
    let l = anon.api("action=query&list=logevents&letype=block").await;
    assert!(
        !l.to_string().contains("Dave"),
        "the block log hides the name: {l}"
    );
    // Nor does an event about the account give its comment, which says of the person
    // what the name would: here the reason of the first block (09 §6.3; 0023 A26).
    assert!(!l.to_string().contains("Spam"), "{l}");
    let events = l["query"]["logevents"].as_array().unwrap();
    assert_eq!(events.len(), 2, "{l}");
    assert!(events.iter().all(|e| e["commenthidden"] == true), "{l}");
    let a = anon.rest("GET", "/activity", None).await;
    assert!(!a.body.to_string().contains("Spam"), "{}", a.body);
    let l = anon.api("action=query&list=logevents&letype=rights").await;
    assert!(
        !l.to_string().contains("Dave"),
        "the rights log hides the name: {l}"
    );
    // `list=blocks` leaves out a block whose name is hidden from the caller, as MediaWiki
    // does without `hideuser`: its reason, blocker and time would describe the person,
    // and its `userid` would lead to the account.
    let b = anon.api("action=query&list=blocks").await;
    assert_eq!(b["query"]["blocks"], json!([]), "{b}");
    // Nor does the account's key lead to the name: the issuer is public and the user ID
    // may be known, but `list=users` answers `missing` to whoever may not see the name.
    let issuer = anon
        .api("action=query&meta=siteinfo&siprop=triplespace")
        .await["query"]["triplespace"]["issuer"]
        .as_str()
        .unwrap()
        .to_string();
    let id = dave.api("action=query&meta=userinfo").await["query"]["userinfo"]["id"].clone();
    let u = anon
        .api(&format!("action=query&list=users&ususers={issuer}:{id}"))
        .await;
    assert_eq!(u["query"]["users"][0]["missing"], true, "{u}");
    assert!(!u.to_string().contains("Dave"), "{u}");
    let b = alice.api("action=query&list=blocks&bkusers=Dave").await;
    assert_eq!(
        b["query"]["blocks"],
        json!([]),
        "a hidden name finds nothing: {b}"
    );
    // The name is hidden from Alice too, who is not in `suppress`: she unblocks by the
    // block's ID.
    let r = alice
        .api_post(&format!("action=unblock&user=Dave&token={t}"))
        .await;
    assert_eq!(r["error"]["code"], "nosuchuser", "{r}");
    let r = alice
        .api_post(&format!(
            "action=unblock&id={block_id}&reason=Appeal&token={t}"
        ))
        .await;
    assert!(r["unblock"]["id"].is_u64(), "{r}");
    assert!(
        !r.to_string().contains("Dave"),
        "the answer hides the name: {r}"
    );
    // Alice holds `hideuser`, so her unblock also lifted the hide: the name is back.
    let u = anon
        .api("action=query&list=usercontribs&ucuser=Dave&uclimit=50")
        .await;
    assert!(
        u.to_string().contains("Library Base:Dave"),
        "the name is back after the unblock: {u}"
    );
    let r = alice
        .api_post(&format!("action=unblock&id={block_id}&token={t}"))
        .await;
    assert_eq!(r["error"]["code"], "cantunblock", "{r}");
    let r = dave
        .api_post(&format!(
            "action=edit&title=Project:Dave&text=Again.&token={dt}"
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "unblocked: {r}");
    let n = dave.notifications("").await;
    assert_eq!(
        n["query"]["notifications"]["list"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "sysop, block, reblock, unblock: {n}"
    );

    // The empty-group report: a confidential restriction whose group has emptied.
    let r = alice
        .rest(
            "PUT",
            "/group/vault",
            Some(json!({"permissions": [], "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    alice.userrights("user=Alice&add=vault").await;
    alice
        .api_post(&format!(
            "action=edit&title=Project:Vault&text=Gold.&token={t}"
        ))
        .await;
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Vault&protections=read%3Dvault&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = alice.rest("GET", "/acl/empty-groups", None).await;
    assert_eq!(r.body["groups"], json!([]), "{}", r.body);
    alice.userrights("user=Alice&remove=vault").await;
    let r = alice.rest("GET", "/acl/empty-groups", None).await;
    assert_eq!(
        r.body["groups"],
        json!([{"group": "vault", "restrictions": 1}]),
        "{}",
        r.body
    );
    let r = carol.rest("GET", "/acl/empty-groups", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
}

/// Entities under ACLs (09 §4.2, §5.3, §6.2; 0023 §4): a confidential item is absent on
/// every entity route for outsiders and served to the group; a deleted item is missing
/// outside the deletion group, undeletable by it; a set holds entities; `/acl/entity`;
/// writes are refused as a protected page's are.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn entities_under_acls() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("entities").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Carol", "board").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let mut ids = Vec::new();
    for label in ["Secretive", "Goner", "Membership"] {
        let data = enc(&format!(
            r#"{{"labels":{{"en":{{"language":"en","value":"{label}"}}}}}}"#
        ));
        let r = alice
            .api_post(&format!(
                "action=wbeditentity&new=item&data={data}&token={t}"
            ))
            .await;
        ids.push(r["entity"]["id"].as_str().expect("an item").to_string());
    }
    let (secret, gone, member) = (ids[0].clone(), ids[1].clone(), ids[2].clone());

    // Confidential to board, through the entity's own ACL.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/entity/{secret}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let get = |id: &str| format!("action=wbgetentities&ids={id}");
    let search = "action=wbsearchentities&search=Secret&language=en";
    let bt = enc(&bob.csrf().await);
    for who in [&mut anon, &mut bob] {
        let e = who.api(&get(&secret)).await;
        assert!(e["entities"][&secret].get("missing").is_some(), "{e}");
        let s = who.api(search).await;
        assert_eq!(s["search"], json!([]), "{s}");
        let h = who
            .rest("GET", &format!("/entity/{secret}/history"), None)
            .await;
        assert_eq!(h.status, StatusCode::NOT_FOUND, "{}", h.body);
        let d = who
            .rest("GET", &format!("/entity/{secret}/provenance"), None)
            .await;
        assert_eq!(d.status, StatusCode::NOT_FOUND, "{}", d.body);
        // The page bundle answers as every entity route does (0012 §5, A70).
        let b = who
            .rest("GET", &format!("/entity/{secret}/page"), None)
            .await;
        assert_eq!(b.status, StatusCode::NOT_FOUND, "{}", b.body);
        let i = who
            .api(&format!("action=query&prop=info&titles=Item:{secret}"))
            .await;
        assert_eq!(i["query"]["pages"][0]["missing"], true, "{i}");
        let rc = who
            .api("action=query&list=recentchanges&rcprop=title&rclimit=50")
            .await;
        assert!(!rc.to_string().contains(&secret), "{rc}");
        let a = who
            .rest("GET", &format!("/acl/entity/{secret}"), None)
            .await;
        assert_eq!(a.status, StatusCode::NOT_FOUND, "{}", a.body);
    }
    // An outsider's write is a write to a missing entity; a sysop's too.
    let w = bob
        .api_post(&format!(
            "action=wbsetlabel&id={secret}&language=en&value=Pwned&token={bt}"
        ))
        .await;
    assert_eq!(w["error"]["code"], "no-such-entity", "{w}");
    let w = bob
        .api_post(&format!("action=delete&title=Item:{secret}&token={bt}"))
        .await;
    assert_eq!(w["error"]["code"], "missingtitle", "{w}");
    // The group reads and writes it.
    let e = carol.api(&get(&secret)).await;
    assert_eq!(
        e["entities"][&secret]["labels"]["en"]["value"], "Secretive",
        "{e}"
    );
    let s = carol.api(search).await;
    assert_eq!(s["search"][0]["id"], secret.as_str(), "{s}");
    // The group's page bundle names who may read it, as `ts-visibility` does.
    let b = carol
        .rest("GET", &format!("/entity/{secret}/page"), None)
        .await;
    assert_eq!(b.status, StatusCode::OK, "{}", b.body);
    assert_eq!(b.body["entity"]["labels"]["en"]["value"], "Secretive");
    assert_eq!(
        b.body["visibility"], e["ts-visibility"][&secret],
        "{}",
        b.body
    );
    assert!(b.body["visibility"].is_object(), "{}", b.body);
    // Bulk labels are the public form, whoever asks: the restricted item is left out
    // even for its group, and the open one beside it is named (0012 §5, A70).
    for who in [&mut anon, &mut bob, &mut carol] {
        let l = who
            .rest(
                "GET",
                &format!("/labels?ids={secret}|{member}&language=en"),
                None,
            )
            .await;
        assert_eq!(l.status, StatusCode::OK, "{}", l.body);
        assert!(l.body["labels"].get(&secret).is_none(), "{}", l.body);
        assert_eq!(
            l.body["labels"][&member]["value"], "Membership",
            "{}",
            l.body
        );
    }
    let ct = enc(&carol.csrf().await);
    let w = carol
        .api_post(&format!(
            "action=wbsetlabel&id={secret}&language=en&value=Still+secret&token={ct}"
        ))
        .await;
    assert_eq!(w["success"], 1, "{w}");

    // Protection on an entity: edit restricted to sysop refuses an ordinary user.
    let r = alice
        .api_post(&format!(
            "action=protect&title=Item:{member}&protections=edit%3Dsysop&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let w = carol
        .api_post(&format!(
            "action=wbsetlabel&id={member}&language=en&value=Nope&token={ct}"
        ))
        .await;
    assert_eq!(w["error"]["code"], "protectedpage", "{w}");
    let w = bob
        .api_post(&format!(
            "action=wbsetlabel&id={member}&language=en&value=Sysop+may&token={bt}"
        ))
        .await;
    assert_eq!(w["success"], 1, "{w}");

    // A set with an entity member hides it from outsiders.
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(
                json!({"name": "Vault", "restrictions": {"read": {"group": "board"}},
                        "members": [{"kind": "entity", "id": member}], "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let e = anon.api(&get(&member)).await;
    assert!(e["entities"][&member].get("missing").is_some(), "{e}");
    let e = carol.api(&get(&member)).await;
    assert!(e["entities"][&member].get("missing").is_none(), "{e}");
    // An entity named by its page ID, as `prop=info` gives it and Special:ProtectedPages
    // sends it, is the entity (09 §4.7): added, held once, and removed by the same ID.
    let vault = r.body["id"].as_u64().expect("the set's ID");
    let i = alice
        .api(&format!("action=query&prop=info&titles=Item:{gone}"))
        .await;
    let page = i["query"]["pages"][0]["pageid"]
        .as_u64()
        .expect("a page ID");
    let r = alice
        .rest(
            "POST",
            &format!("/acl/set/{vault}/members"),
            Some(json!({"kind": "page", "id": page, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        r.body["acl"]["members"].to_string().contains(&gone),
        "recorded as the entity: {}",
        r.body
    );
    let e = anon.api(&get(&gone)).await;
    assert!(e["entities"][&gone].get("missing").is_some(), "{e}");
    let r = alice
        .rest(
            "POST",
            &format!("/acl/set/{vault}/members"),
            Some(json!({"kind": "entity", "id": gone, "token": at})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-already-member", "{}", r.body);
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/set/{vault}/members/page/{page}"),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let e = anon.api(&get(&gone)).await;
    assert!(e["entities"][&gone].get("missing").is_none(), "{e}");

    // Deletion: missing outside sysop, seen as deleted within, undeleted by it.
    let r = bob
        .api_post(&format!(
            "action=delete&title=Item:{gone}&reason=Spam&token={bt}"
        ))
        .await;
    assert!(r["delete"]["logid"].is_u64(), "{r}");
    let e = anon.api(&get(&gone)).await;
    assert!(e["entities"][&gone].get("missing").is_some(), "{e}");
    let s = anon
        .api("action=wbsearchentities&search=Goner&language=en")
        .await;
    assert_eq!(s["search"], json!([]), "{s}");
    let w = carol
        .api_post(&format!(
            "action=wbsetlabel&id={gone}&language=en&value=Back&token={ct}"
        ))
        .await;
    assert_eq!(w["error"]["code"], "no-such-entity", "{w}");
    let l = anon.api("action=query&list=logevents&letype=delete").await;
    assert!(l.to_string().contains(&gone), "a deletion is public: {l}");
    let r = carol
        .api_post(&format!("action=undelete&title=Item:{gone}&token={ct}"))
        .await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    let r = bob
        .api_post(&format!("action=undelete&title=Item:{gone}&token={bt}"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let e = anon.api(&get(&gone)).await;
    assert_eq!(
        e["entities"][&gone]["labels"]["en"]["value"], "Goner",
        "{e}"
    );
    let r = bob
        .api_post(&format!("action=undelete&title=Item:{gone}&token={bt}"))
        .await;
    assert_eq!(r["error"]["code"], "cantundelete", "{r}");
    // Found on a live instance: deleting an entity no graph holds wrote a deletion ACL.
    let r = bob
        .api_post(&format!("action=delete&title=Item:Q999999&token={bt}"))
        .await;
    assert_eq!(r["error"]["code"], "missingtitle", "{r}");
    let r = bob
        .api_post(&format!(
            "action=protect&title=Item:Q999999&protections=edit%3Dsysop&token={bt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");

    // A restricted graph hides the entities it serves from search as from every read
    // (0056 §8, A30; 03 §11.6). No route writes a graph's `read` restriction yet, so the
    // row goes into view.acl directly.
    let find = "action=wbsearchentities&search=Goner&language=en";
    let s = anon.api(find).await;
    assert_eq!(s["search"][0]["id"], gone.as_str(), "{s}");
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    common::write_acl(
        &db,
        TENANT,
        "acl:graph:local",
        "board",
        "confidential",
        None,
    )
    .await;
    for who in [&mut anon, &mut bob] {
        let e = who.api(&get(&gone)).await;
        assert!(e["entities"][&gone].get("missing").is_some(), "{e}");
        let s = who.api(find).await;
        assert_eq!(s["search"], json!([]), "{s}");
        let s = who
            .api("action=query&list=search&srsearch=Goner&srnamespace=120")
            .await;
        assert!(!s.to_string().contains(&gone), "{s}");
        let s = who.rest("GET", "/suggest?q=Goner&language=en", None).await;
        assert!(!s.body.to_string().contains(&gone), "{}", s.body);
    }
    // The group finds it.
    let s = carol.api(find).await;
    assert_eq!(s["search"][0]["id"], gone.as_str(), "{s}");
    let s = carol
        .rest("GET", "/suggest?q=Goner&language=en", None)
        .await;
    assert!(s.body.to_string().contains(&gone), "{}", s.body);
}

/// A confidential restriction may take the talk page and its threads (09 §4.4; 0056
/// A24): `tstalk` on `action=protect`, `talk` on `/acl`; kept through delete and undelete.
#[tokio::test(flavor = "multi_thread")]
async fn a_confidential_restriction_may_take_the_talk_page() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("talk").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    alice
        .api_post(&format!(
            "action=edit&title=Project:Secret&text=Hush.&token={t}"
        ))
        .await;
    let page = alice
        .api("action=query&prop=info&titles=Project:Secret")
        .await["query"]["pages"][0]["pageid"]
        .as_u64()
        .unwrap();
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(json!({"target": {"kind": "page", "id": page}, "subject": "Secret talk", "text": "4711", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let talk = alice
        .rest("GET", &format!("/thread/{thread}"), None)
        .await
        .body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();

    // Without the flag the talk page stays public, as 09 §4.4 has it.
    alice
        .api_post(&format!(
            "action=protect&title=Project:Secret&protections=read%3Dboard&token={t}"
        ))
        .await;
    let r = anon.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // With it, the talk page and the thread go under the restriction.
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Secret&protections=read%3Dboard&tstalk=1&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = anon.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let r = anon
        .rest("GET", &format!("/page/{talk}/threads"), None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let i = anon
        .api("action=query&prop=info&titles=Project_talk:Secret")
        .await;
    assert_eq!(i["query"]["pages"][0]["missing"], true, "{i}");
    let rc = anon
        .api("action=query&list=recentchanges&rcprop=title&rclimit=50")
        .await;
    assert!(!rc.to_string().contains("Secret"), "{rc}");
    let r = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "the group reads: {}", r.body);
    // Through delete and undelete.
    alice
        .api_post(&format!("action=delete&title=Project:Secret&token={t}"))
        .await;
    let r = alice
        .api_post(&format!("action=undelete&title=Project:Secret&token={t}"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = anon.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "kept: {}", r.body);
    // Over REST, and off again.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{page}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "talk": false, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["acl"]["talk"], Value::Null, "{}", r.body);
    let r = anon.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// Moderation completeness (0023 §8; 18 §2.4): `inprop=protection` lists the restrictions
/// along the chain; `prop=deletedrevisions` serves the deletion group; `list=protectedpages`,
/// `protectedtitles` and `protectedsets` list what the caller may read; a hidden user's own
/// pages are absent for those outside the suppression group (09 §6.3).
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn moderation_completeness() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("completeness").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Alice", "board").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Bob", "sysop").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    for (title, text) in [("Project:Index", "Index."), ("Project:Gone", "Bye.")] {
        alice
            .api_post(&format!("action=edit&title={title}&text={text}&token={t}"))
            .await;
    }
    let mt = enc(&mallory.csrf().await);
    mallory
        .api_post(&format!(
            "action=edit&title=User:Mallory&text=Me.&token={mt}"
        ))
        .await;
    mallory
        .api_post(&format!(
            "action=edit&title=User:Mallory/Notes&text=Notes.&token={mt}"
        ))
        .await;
    alice
        .api_post(&format!(
            "action=edit&title=Project:Plain&text=Plain.&token={t}"
        ))
        .await;
    let hers = mallory
        .api_post(&format!(
            "action=edit&title=Project:Plain&appendtext=%20Hers.&token={mt}"
        ))
        .await["edit"]["newrevid"]
        .as_u64()
        .expect("her edit to a page anyone reads");

    // inprop=protection: the page's own, and an enclosing namespace's with its source.
    alice
        .api_post(&format!(
            "action=protect&title=Project:Index&protections=edit%3Dsysop%7Cread%3Dboard&expiry=infinite%7C2099-01-01T00:00:00Z&token={t}"
        ))
        .await;
    let r = alice
        .rest(
            "PUT",
            "/acl/namespace/4",
            Some(json!({"restrictions": {"move": {"group": "sysop"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let i = alice
        .api("action=query&prop=info&inprop=protection&titles=Project:Index")
        .await;
    let prot = i["query"]["pages"][0]["protection"]
        .as_array()
        .unwrap()
        .clone();
    let find = |kind: &str| {
        prot.iter()
            .find(|p| p["type"] == kind)
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(find("edit")["level"], "sysop", "{i}");
    assert_eq!(find("edit")["expiry"], "infinity");
    assert_eq!(find("read")["level"], "board");
    assert!(
        find("read")["expiry"].as_str().unwrap().starts_with("2099"),
        "{i}"
    );
    assert_eq!(find("move")["source"], "acl:namespace:4", "{i}");
    assert!(find("move").get("source").is_some());

    // list=protectedpages: the confidential page is listed to the group, not to others.
    let l = alice
        .api("action=query&list=protectedpages&prlimit=50")
        .await;
    assert!(l.to_string().contains("Index"), "{l}");
    let l = bob.api("action=query&list=protectedpages&prlimit=50").await;
    assert!(!l.to_string().contains("Index"), "{l}");
    let l = alice
        .api("action=query&list=protectedpages&prtype=read&prlevel=board")
        .await;
    assert_eq!(
        l["query"]["protectedpages"].as_array().unwrap().len(),
        1,
        "{l}"
    );
    // list=protectedtitles: a reservation.
    alice
        .api_post(&format!(
            "action=protect&title=Project:Reserved&protections=create%3Dsysop&token={t}"
        ))
        .await;
    let l = anon.api("action=query&list=protectedtitles").await;
    assert_eq!(l["query"]["protectedtitles"][0]["level"], "sysop", "{l}");
    assert!(l.to_string().contains("Reserved"), "{l}");
    // inprop=protection on a title with no page: what it may be restricted on, and the
    // reservation's restriction, for the Protect form.
    let i = anon
        .api("action=query&prop=info&inprop=protection&titles=Project:Reserved|Project:Free")
        .await;
    let pages = i["query"]["pages"].as_array().unwrap();
    let reserved = pages
        .iter()
        .find(|p| p["title"].as_str().unwrap().ends_with("Reserved"))
        .unwrap();
    assert_eq!(reserved["missing"], true, "{i}");
    assert_eq!(
        reserved["restrictiontypes"],
        json!(["create", "read"]),
        "{i}"
    );
    assert_eq!(reserved["protection"][0]["type"], "create", "{i}");
    assert_eq!(reserved["protection"][0]["level"], "sysop", "{i}");
    let free = pages
        .iter()
        .find(|p| p["title"].as_str().unwrap().ends_with("Free"))
        .unwrap();
    assert_eq!(free["protection"], json!([]), "{i}");
    // list=protectedsets: a set and its readable members.
    let gone_id = alice
        .api("action=query&prop=info&titles=Project:Gone")
        .await["query"]["pages"][0]["pageid"]
        .clone();
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(
                json!({"name": "Board set", "restrictions": {"read": {"group": "board"}},
                        "members": [{"kind": "page", "id": gone_id}], "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let l = alice.api("action=query&list=protectedsets").await;
    assert_eq!(l["query"]["protectedsets"][0]["name"], "Board set", "{l}");
    assert!(l.to_string().contains("Gone"), "{l}");
    let l = bob.api("action=query&list=protectedsets").await;
    assert_eq!(l["query"]["protectedsets"], json!([]), "{l}");

    // prop=deletedrevisions: the deletion group reads a deleted page's revisions.
    let bt = enc(&bob.csrf().await);
    alice
        .rest(
            "DELETE",
            &format!(
                "/acl/set/{}",
                r.body["target"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("acl:set:")
            ),
            Some(json!({"token": at})),
        )
        .await;
    let r = bob
        .api_post(&format!("action=delete&title=Project:Gone&token={bt}"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let d = bob
        .api("action=query&prop=deletedrevisions&drvprop=content%7Cuser&titles=Project:Gone")
        .await;
    assert_eq!(
        d["query"]["pages"][0]["deletedrevisions"][0]["content"], "Bye.",
        "{d}"
    );
    let d = mallory
        .api("action=query&prop=deletedrevisions&drvprop=content&titles=Project:Gone")
        .await;
    assert_eq!(d["error"]["code"], "permissiondenied", "{d}");
    let d = anon
        .api("action=query&prop=revisions&rvprop=content&titles=Project:Gone")
        .await;
    assert_eq!(d["query"]["pages"][0]["missing"], true, "{d}");
    // letitle: a deleted page's events are found by its title, by everyone for a public
    // deletion; an unknown title has none.
    let l = anon
        .api("action=query&list=logevents&letitle=Project:Gone&letype=delete")
        .await;
    assert_eq!(l["query"]["logevents"][0]["action"], "delete", "{l}");
    assert_eq!(l["query"]["logevents"][0]["pageid"], gone_id, "{l}");
    let l = anon
        .api("action=query&list=logevents&letitle=Project:Nonesuch")
        .await;
    assert_eq!(l["query"]["logevents"], json!([]), "{l}");

    // A hidden user's own pages are absent for outsiders, read by the suppression group.
    let r = alice
        .api_post(&format!("action=block&user=Mallory&hidename=1&token={t}"))
        .await;
    assert_eq!(r["block"]["hidename"], true, "{r}");
    for title in ["User:Mallory", "User:Mallory/Notes"] {
        let i = anon
            .api(&format!("action=query&prop=info&titles={title}"))
            .await;
        assert_eq!(i["query"]["pages"][0]["missing"], true, "{title}: {i}");
        let i = bob
            .api(&format!("action=query&prop=info&titles={title}"))
            .await;
        assert_eq!(i["query"]["pages"][0]["missing"], true, "{title}: {i}");
        let i = alice
            .api(&format!(
                "action=query&prop=revisions&rvprop=content&titles={title}"
            ))
            .await;
        assert!(
            i["query"]["pages"][0].get("missing").is_none(),
            "{title}: {i}"
        );
    }
    let a = anon.api("action=query&list=allpages&apnamespace=2").await;
    assert!(!a.to_string().contains("Mallory"), "{a}");

    // 0130 §1 (A1); 08 §6.9: the MediaWiki export writes her revision of a page anyone reads with its
    // user hidden in the public's file, and in the file of a reader who may see the name
    // it writes that revision, alone of its page: that file holds what the account may
    // read and the public may not, of a page the public's file has too, and the manifest
    // counts it.
    let out = std::env::temp_dir().join(format!("tsmod-mwdump-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    triplespace_cli::mediawiki_dump::run(triplespace_cli::mediawiki_dump::MediawikiDump {
        database: database.clone(),
        tenant: TENANT.into(),
        out: out.clone(),
        reader: Some("Alice".into()),
    })
    .await
    .expect("the dump");
    let public = std::fs::read_to_string(out.join("pages.xml")).unwrap();
    let restricted = std::fs::read_to_string(out.join("restricted.xml")).unwrap();
    let page_of = |file: &str| {
        file.split("<page>")
            .find(|p| p.contains("<title>Library Base:Plain</title>"))
            .map(str::to_owned)
    };
    let theirs = page_of(&public).expect("the page is in the public's file");
    assert!(theirs.contains(&format!("<id>{hers}</id>")), "{theirs}");
    assert!(!public.contains("Mallory"), "{public}");
    let ours = page_of(&restricted).expect("the page is in the reader's file too");
    assert_eq!(
        ours.matches("<revision>").count(),
        1,
        "only the revision the public's file wrote with a part hidden: {ours}"
    );
    assert!(ours.contains(&format!("<id>{hers}</id>")), "{ours}");
    assert!(ours.contains("<username>Mallory</username>"), "{ours}");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(out.join("manifest.json")).unwrap()).unwrap();
    let counted = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["file"] == "restricted.xml")
        .expect("the file is in the manifest");
    assert_eq!(
        counted["revisions"].as_u64(),
        u64::try_from(restricted.matches("<revision>").count()).ok(),
        "{manifest}"
    );
    let _ = std::fs::remove_dir_all(&out);
}

/// A thread is listed on a talk page only by those who may edit that page (0019 §12, A32; 09 §4.4):
/// the first thread on a page answers to the talk namespace before the talk page exists,
/// and a thread for an actor to their user talk page.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn thread_listings_answer_to_the_talk_page() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("threadlistings").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    grant(&app, "Bob", "sysop").await;
    let at = alice.csrf().await;
    let bt = bob.csrf().await;
    let mt = mallory.csrf().await;
    let mut pages = Vec::new();
    for title in ["Project:Hall", "Project:Quiet"] {
        let r = alice
            .api_post(&format!(
                "action=edit&title={title}&text=Here.&token={}",
                enc(&at)
            ))
            .await;
        pages.push(r["edit"]["pageid"].as_u64().unwrap());
    }
    let (hall, quiet) = (pages[0], pages[1]);
    for ns in [3, 5] {
        let r = alice
            .rest(
                "PUT",
                &format!("/acl/namespace/{ns}"),
                Some(json!({"restrictions": {"edit": {"group": "sysop"}}, "reason": "Sysops only", "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let on_page = |id: u64| json!({"kind": "page", "id": id});
    let on_alice = || json!({"kind": "actor", "name": "Alice"});
    let body = |target: Value, token: &str| json!({"subject": "Hello", "target": target, "text": "Hi", "token": token});

    // No talk page exists yet for either target: the namespace still decides.
    for target in [on_page(hall), on_alice()] {
        let r = mallory
            .rest("POST", "/thread", Some(body(target.clone(), &mt)))
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
        assert_eq!(r.body["code"], "protectednamespace", "{}", r.body);
        let r = bob.rest("POST", "/thread", Some(body(target, &bt))).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    }
    // And once the talk pages exist.
    for target in [on_page(hall), on_alice()] {
        let r = mallory
            .rest("POST", "/thread", Some(body(target, &mt)))
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
        assert_eq!(r.body["code"], "protectednamespace", "{}", r.body);
    }
    // Without the namespace restrictions anyone may start a thread in either place.
    for ns in [3, 5] {
        let r = alice
            .rest(
                "DELETE",
                &format!("/acl/namespace/{ns}"),
                Some(json!({"token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    for target in [on_page(quiet), on_alice()] {
        let r = mallory
            .rest("POST", "/thread", Some(body(target, &mt)))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    }
    // A user talk page protected by itself stops threads for its actor.
    let r = alice
        .api_post(&format!(
            "action=protect&title=User_talk:Alice&protections=edit%3Dsysop&token={}",
            enc(&at)
        ))
        .await;
    assert!(r["protect"].is_object(), "{r}");
    let r = mallory
        .rest("POST", "/thread", Some(body(on_alice(), &mt)))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["code"], "protectedpage", "{}", r.body);
}

/// Every thread write that names `target`, sent by someone who may not write there, each
/// with what else is wrong with it: the whole answer to each, by the write's name. The
/// target's page ID, which the sender gave, is taken out of the text.
async fn answers_about(
    who: &mut Client,
    own: u64,
    base: &Value,
    target: &Value,
) -> Vec<(String, StatusCode, String)> {
    let token = who.csrf().await;
    let home = json!({"kind": "actor", "name": "Bob"});
    let create = json!({"subject": "Hello", "target": target, "text": "Hi", "token": token});
    let with = |mut body: Value, more: Value| {
        for (k, v) in more.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };
    let mut asked = vec![
        ("create".to_string(), "/thread".to_string(), create.clone()),
        (
            "create, pinned, of an unknown status".into(),
            "/thread".into(),
            with(create.clone(), json!({"status": "no-such", "pinned": true})),
        ),
        (
            "create, also listed there".into(),
            "/thread".into(),
            with(create, json!({"target": home, "also": [target]})),
        ),
    ];
    for op in ["move", "attach", "detach", "pin", "unpin"] {
        let path = format!("/thread/{own}/{op}");
        let body = json!({"target": target, "token": token});
        let based = with(body.clone(), json!({"base": base}));
        let stale = with(body.clone(), json!({"base": 999_999}));
        asked.push((op.into(), path.clone(), based));
        asked.push((format!("{op}, without a base"), path.clone(), body));
        asked.push((format!("{op}, on a base there is not"), path, stale));
    }
    let id = target["id"].as_u64().map(|id| id.to_string());
    let mut out = Vec::new();
    for (what, path, body) in asked {
        // `also` names an actor by its key alone.
        if what.contains("also") && target.get("name").is_some() {
            continue;
        }
        let r = who.rest("POST", &path, Some(body)).await;
        let mut text = r.body.to_string();
        if let Some(id) = &id {
            text = text.replace(id, "ID");
        }
        out.push((what, r.status, text));
    }
    out
}

/// 09 §5.3, §5.5; 0019 §9 (A46): a thread write that names a target its writer may not read
/// is answered as one that names a target that is not there, in every byte and whatever
/// else is wrong with the write: a user talk page confidential to a group, before it
/// exists and after; an account whose name is hidden; a confidential page; and a page whose
/// talk page is confidential. A member of the group writes there.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_hidden_thread_target_is_answered_as_a_missing_one() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("hiddentargets").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let _carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let bt = bob.csrf().await;
    let db = direct(&database).await;
    let named = |n: &str| json!({"kind": "actor", "name": n});
    let keyed = |k: &str| json!({"kind": "actor", "id": k});
    let on_page = |id: u64| json!({"kind": "page", "id": id});
    let hello = |target: &Value, token: &str| json!({"subject": "Hello", "target": target, "text": "Hi", "token": token});
    let mut keys = Vec::new();
    for name in ["Alice", "Carol"] {
        let key = triplespace_projections::queries::actors::key_of_account(
            &db,
            TENANT,
            &triplespace_projections::queries::actors::UserName::normalize(name),
        )
        .await
        .unwrap()
        .expect("an account's key");
        keys.push(key);
    }
    let restricted = || json!({"restrictions": {"read": {"group": "board"}}, "token": at});

    // Bob's own thread, which he moves and attaches.
    let r = bob
        .rest("POST", "/thread", Some(hello(&named("Bob"), &bt)))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let own = r.body["thread"].as_u64().unwrap();
    let base = r.body["base"].clone();
    let missing_page = answers_about(&mut bob, own, &base, &on_page(987_654)).await;
    let missing_name = answers_about(&mut bob, own, &base, &named("Nobody")).await;
    let missing_key = answers_about(&mut bob, own, &base, &keyed("actor:987654")).await;
    for (what, status, text) in missing_page.iter().chain(&missing_name).chain(&missing_key) {
        assert_eq!(*status, StatusCode::NOT_FOUND, "{what}: {text}");
        assert!(text.contains("\"ts-no-target\""), "{what}: {text}");
    }
    // Every account that is not there is answered in the same words, however it is named.
    assert_eq!(
        missing_name
            .iter()
            .map(|a| &a.2)
            .collect::<std::collections::BTreeSet<_>>(),
        missing_key
            .iter()
            .map(|a| &a.2)
            .collect::<std::collections::BTreeSet<_>>(),
    );

    // A user talk page no thread has made yet, in a namespace confidential to the board.
    let r = alice
        .rest("PUT", "/acl/namespace/3", Some(restricted()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let got = answers_about(&mut bob, own, &base, &named("Alice")).await;
    // Bob's own thread is homed in that namespace, and so is missing for him too.
    assert_eq!(got[..2], missing_name[..2], "before the talk page exists");
    let r = alice
        .rest("DELETE", "/acl/namespace/3", Some(json!({"token": at})))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The user talk page confidential by itself.
    let r = alice
        .rest("POST", "/thread", Some(hello(&named("Alice"), &at)))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let home_of = async |alice: &mut Client, thread: &Value| {
        alice
            .rest("GET", &format!("/thread/{thread}"), None)
            .await
            .body["home"]["talk_page_id"]
            .as_u64()
            .expect("the thread's home")
    };
    let talk = home_of(&mut alice, &r.body["thread"]).await;
    let r = alice
        .rest("PUT", &format!("/acl/page/{talk}"), Some(restricted()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let got = answers_about(&mut bob, own, &base, &named("Alice")).await;
    assert_eq!(got, missing_name, "a confidential user talk page, by name");
    let got = answers_about(&mut bob, own, &base, &keyed(&keys[0])).await;
    assert_eq!(got, missing_key, "a confidential user talk page, by key");
    let r = alice
        .rest("POST", "/thread", Some(hello(&named("Alice"), &at)))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "a member: {}", r.body);

    // An account whose name is hidden.
    let r = alice
        .api_post(&format!(
            "action=block&user=Carol&hidename=1&expiry=infinite&reason=test&token={}",
            enc(&at)
        ))
        .await;
    assert_eq!(r["block"]["hidename"], true, "{r}");
    let got = answers_about(&mut bob, own, &base, &named("Carol")).await;
    assert_eq!(got, missing_name, "a hidden name");
    let got = answers_about(&mut bob, own, &base, &keyed(&keys[1])).await;
    assert_eq!(got, missing_key, "a hidden name's key");

    // A confidential page, and a public page whose talk page is confidential.
    let mut pages = Vec::new();
    for title in ["Project:Vault", "Project:Hush"] {
        let r = alice
            .api_post(&format!(
                "action=edit&title={title}&text=Here.&token={}",
                enc(&at)
            ))
            .await;
        pages.push(r["edit"]["pageid"].as_u64().unwrap());
    }
    let (vault, hush) = (pages[0], pages[1]);
    let r = alice
        .rest("POST", "/thread", Some(hello(&on_page(hush), &at)))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let hush_talk = home_of(&mut alice, &r.body["thread"]).await;
    for page in [vault, hush_talk] {
        let r = alice
            .rest("PUT", &format!("/acl/page/{page}"), Some(restricted()))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    for (what, page) in [("confidential", vault), ("of a confidential talk", hush)] {
        let got = answers_about(&mut bob, own, &base, &on_page(page)).await;
        assert_eq!(got, missing_page, "a page {what}");
        let r = alice
            .rest("POST", "/thread", Some(hello(&on_page(page), &at)))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "a member: {}", r.body);
    }
}

/// A new page takes the model its namespace's title rules give it (10 §1.2; 0043 §2): a
/// template's `.css` subpage is a stylesheet, and its other pages are wikitext.
#[tokio::test]
async fn a_new_page_takes_the_model_of_its_title_rule() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, _app, mut alice) = instance("titlerules").await;
    let t = enc(&alice.csrf().await);
    for (title, text, model) in [
        ("Template:Box", "A box.", "wikitext"),
        (
            "Template:Box/styles.css",
            ".box%20%7B%20color%3A%20red%3B%20%7D",
            "sanitized-css",
        ),
    ] {
        let r = alice
            .api_post(&format!("action=edit&title={title}&text={text}&token={t}"))
            .await;
        assert_eq!(r["edit"]["result"], "Success", "{title}: {r}");
        assert_eq!(r["edit"]["contentmodel"], model, "{title}: {r}");
    }
}

/// `action=move` (10 §2.5): one `move` record and a redirect at the old title; the
/// `move/move` event; moving over a one-revision redirect; subpages; `noredirect`; and
/// the ACL checks at both ends.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn moves() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("moves").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let mt = enc(&mallory.csrf().await);
    let bt = enc(&bob.csrf().await);
    for (title, text) in [
        ("Project:Old", "The page."),
        ("Project:Old/Sub", "Its subpage."),
        ("Project:Locked", "Locked."),
        ("Project:Secret", "Hidden."),
    ] {
        alice
            .api_post(&format!("action=edit&title={title}&text={text}&token={t}"))
            .await;
    }
    mallory
        .api_post(&format!(
            "action=edit&title=User:Mallory/Draft&text=Draft.&token={mt}"
        ))
        .await;

    // The move: a redirect is left, the page keeps its history, the event is titled by
    // the old title and names the new one and the redirect.
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Old&to=Project:New&reason=renamed&token={t}"
        ))
        .await;
    assert_eq!(r["move"]["from"], "Library Base:Old", "{r}");
    assert_eq!(r["move"]["to"], "Library Base:New", "{r}");
    assert_eq!(r["move"]["redirectcreated"], true, "{r}");
    let i = anon
        .api("action=query&prop=info&titles=Project:New|Project:Old")
        .await;
    let pages = i["query"]["pages"].as_array().unwrap();
    let find = |title: &str| {
        pages
            .iter()
            .find(|p| p["title"] == title)
            .cloned()
            .unwrap_or_default()
    };
    assert!(find("Library Base:New").get("missing").is_none(), "{i}");
    assert_eq!(find("Library Base:Old")["redirect"], true, "{i}");
    let redirect_id = find("Library Base:Old")["pageid"].as_u64().unwrap();
    let page_id = find("Library Base:New")["pageid"].as_u64().unwrap();
    let h = anon
        .api("action=query&prop=revisions&rvprop=ids|comment&rvlimit=10&titles=Project:New")
        .await;
    assert_eq!(
        h["query"]["pages"][0]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{h}"
    );
    let rd = anon
        .api("action=query&prop=revisions&rvprop=content&rvslots=main&titles=Project:Old")
        .await;
    assert!(
        rd.to_string().contains("#REDIRECT [[Library Base:New]]"),
        "{rd}"
    );
    let l = anon.api("action=query&list=logevents&letype=move").await;
    let e = &l["query"]["logevents"][0];
    assert_eq!(e["action"], "move", "{l}");
    // 10 §2.5, §3.5; 0008 A61, A62: the log names both titles under the wiki's name.
    assert_eq!(e["title"], "Library Base:Old", "{l}");
    assert_eq!(e["pageid"], page_id, "{l}");
    assert_eq!(e["params"]["target_title"], "Library Base:New", "{l}");
    assert_eq!(e["params"]["ts-redirect"], redirect_id, "{l}");
    assert!(e["comment"].as_str().unwrap().ends_with("renamed"), "{l}");
    let l = anon
        .api("action=query&list=logevents&letitle=Project:New")
        .await;
    assert_eq!(l["query"]["logevents"][0]["action"], "move", "{l}");
    // 0051 A11: and under the title it left, where MediaWiki files it and its clients
    // look, though the title is now the redirect's.
    let l = anon
        .api("action=query&list=logevents&letitle=Project:Old&letype=move")
        .await;
    let found = l["query"]["logevents"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{l}");
    assert_eq!(found[0]["pageid"], page_id, "{l}");
    assert_eq!(
        found[0]["params"]["target_title"], "Library Base:New",
        "{l}"
    );
    // A title nothing was moved from, and no page has, still finds nothing.
    let l = anon
        .api("action=query&list=logevents&letitle=Project:Never_was")
        .await;
    assert_eq!(l["query"]["logevents"], json!([]), "{l}");

    // Moving back over the one-revision redirect displaces it: the redirect is deleted
    // with the move as its reason, and the title is the page's again.
    let r = bob
        .api_post(&format!(
            "action=move&from=Project:New&to=Project:Old&token={bt}"
        ))
        .await;
    assert_eq!(r["move"]["moveoverredirect"], true, "{r}");
    assert_eq!(r["move"]["redirectcreated"], true, "{r}");
    let i = anon
        .api(&format!("action=query&prop=info&pageids={page_id}"))
        .await;
    assert_eq!(i["query"]["pages"][0]["title"], "Library Base:Old", "{i}");
    let l = anon.api("action=query&list=logevents&letype=delete").await;
    let e = &l["query"]["logevents"][0];
    assert_eq!(e["pageid"], redirect_id, "{l}");
    assert!(
        e["comment"]
            .as_str()
            .unwrap()
            .contains("Moved over redirect"),
        "{l}"
    );
    // The move itself is logged under MediaWiki's action for a move over a redirect,
    // and names what it displaced (0051 §5, A10); `leaction` finds it.
    let l = anon.api("action=query&list=logevents&letype=move").await;
    let e = &l["query"]["logevents"][0];
    assert_eq!(e["action"], "move_redir", "{l}");
    assert_eq!(e["params"]["ts-displaced"], redirect_id, "{l}");
    assert_eq!(e["params"]["target_title"], "Library Base:Old", "{l}");
    let l = anon
        .api("action=query&list=logevents&leaction=move/move_redir")
        .await;
    assert_eq!(
        l["query"]["logevents"].as_array().map(Vec::len),
        Some(1),
        "{l}"
    );
    // Project:New is now a redirect to Project:Old, with one revision: a further move
    // onto it is allowed; onto a page with history it is not.
    alice
        .api_post(&format!(
            "action=edit&title=Project:New&text=Not%20a%20redirect%20any%20more.&token={t}"
        ))
        .await;
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Old&to=Project:New&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "articleexists", "{r}");

    // Subpages follow with `movesubpages`; without it they stay.
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Old&to=Project:Renamed&movesubpages=1&token={t}"
        ))
        .await;
    assert_eq!(
        r["move"]["subpages"][0]["from"], "Library Base:Old/Sub",
        "{r}"
    );
    assert_eq!(
        r["move"]["subpages"][0]["to"], "Library Base:Renamed/Sub",
        "{r}"
    );
    let i = anon
        .api("action=query&prop=info&titles=Project:Renamed/Sub|Project:Old/Sub")
        .await;
    assert_eq!(i["query"]["pages"].as_array().unwrap().len(), 2, "{i}");
    assert!(
        i["query"]["pages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p.get("missing").is_none()),
        "{i}"
    );

    // `noredirect` needs `suppressredirect`: a plain user is refused, a sysop leaves none.
    let r = mallory
        .api_post(&format!(
            "action=move&from=User:Mallory/Draft&to=User:Mallory/Draft2&noredirect=1&token={mt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    let r = mallory
        .api_post(&format!(
            "action=move&from=User:Mallory/Draft&to=User:Mallory/Draft2&token={mt}"
        ))
        .await;
    assert_eq!(r["move"]["redirectcreated"], true, "{r}");
    let r = bob
        .api_post(&format!(
            "action=move&from=User:Mallory/Draft2&to=User:Mallory/Draft3&noredirect=1&token={bt}"
        ))
        .await;
    assert!(r["move"].get("redirectcreated").is_none(), "{r}");
    let i = anon
        .api("action=query&prop=info&titles=User:Mallory/Draft2")
        .await;
    assert_eq!(i["query"]["pages"][0]["missing"], true, "{i}");
    let l = anon
        .api("action=query&list=logevents&letype=move&lelimit=1")
        .await;
    assert_eq!(
        l["query"]["logevents"][0]["params"]["suppressredirect"], true,
        "{l}"
    );

    // Entities, talk pages and threads do not move; a page cannot move onto itself.
    for from in ["Item:Q1", "Project talk:Old", "Property:P1"] {
        let r = alice
            .api_post(&format!("action=move&from={from}&to=Project:X&token={t}"))
            .await;
        assert!(
            ["immobilenamespace", "missingtitle"]
                .contains(&r["error"]["code"].as_str().unwrap_or("")),
            "{from}: {r}"
        );
    }
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Renamed&to=Item:Q99&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "immobilenamespace", "{r}");
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Renamed&to=Project:Renamed&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "selfmove", "{r}");

    // The ACLs at both ends: a `move` restriction on the source, a reservation at the
    // destination, and a confidential page there, which is a title taken.
    alice
        .api_post(&format!(
            "action=protect&title=Project:Locked&protections=move%3Dsysop&token={t}"
        ))
        .await;
    let r = mallory
        .api_post(&format!(
            "action=move&from=Project:Locked&to=Project:Unlocked&token={mt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "protectedpage", "{r}");
    let r = bob
        .api_post(&format!(
            "action=move&from=Project:Locked&to=Project:Unlocked&token={bt}"
        ))
        .await;
    assert_eq!(r["move"]["to"], "Library Base:Unlocked", "{r}");
    alice
        .api_post(&format!(
            "action=protect&title=Project:Reserved&protections=create%3Dsysop&token={t}"
        ))
        .await;
    let r = mallory
        .api_post(&format!(
            "action=move&from=User:Mallory/Draft3&to=Project:Reserved&token={mt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");
    let r = bob
        .api_post(&format!(
            "action=move&from=Project:Unlocked&to=Project:Reserved&token={bt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");
    alice
        .api_post(&format!(
            "action=protect&title=Project:Secret&protections=read%3Dboard&token={t}"
        ))
        .await;
    let r = mallory
        .api_post(&format!(
            "action=move&from=User:Mallory/Draft3&to=Project:Secret&token={mt}"
        ))
        .await;
    // A destination held by a page the caller cannot read answers as a reserved title
    // does (09 §4.8, §5.3); its group is told a page is there.
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:New&to=Project:Secret&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "articleexists", "{r}");
    // A confidential source is missing for those outside its group, even sysops.
    let r = bob
        .api_post(&format!(
            "action=move&from=Project:Secret&to=Project:Public&token={bt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "missingtitle", "{r}");
    // Its group moves it, and the redirect left behind is a public page naming the new
    // title: the group is told so by the response, which a form may warn on.
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Secret&to=Project:Secret2&noredirect=1&token={t}"
        ))
        .await;
    assert_eq!(r["move"]["to"], "Library Base:Secret2", "{r}");
    let i = bob
        .api("action=query&prop=info&titles=Project:Secret2|Project:Secret")
        .await;
    assert!(
        i["query"]["pages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["missing"] == true),
        "{i}"
    );
    let _ = &app;
    // A subpage the mover may not read is neither moved nor named (09 §5.3): Bob, an
    // administrator outside `board`, moves the tree and learns nothing of the leaf.
    for (title, text) in [
        ("Project:Tree", "Root."),
        ("Project:Tree/Open", "Open."),
        ("Project:Tree/Hidden", "Confidential."),
    ] {
        alice
            .api_post(&format!("action=edit&title={title}&text={text}&token={t}"))
            .await;
    }
    let p = alice
        .api_post(&format!(
            "action=protect&title=Project:Tree/Hidden&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let r = bob
        .api_post(&format!(
            "action=move&from=Project:Tree&to=Project:Grove&movesubpages=1&token={bt}"
        ))
        .await;
    assert_eq!(
        r["move"]["subpages"].as_array().map(Vec::len),
        Some(1),
        "{r}"
    );
    assert_eq!(
        r["move"]["subpages"][0]["to"], "Library Base:Grove/Open",
        "{r}"
    );
    assert!(!r.to_string().contains("Hidden"), "{r}");
    let i = alice
        .api("action=query&prop=info&titles=Project:Tree/Hidden")
        .await;
    assert!(i["query"]["pages"][0].get("missing").is_none(), "{i}");
    // Nor does a move of the hidden page itself say that it exists: the answer is the one
    // for a missing page, by title and by ID, before any test that would tell them apart
    // (a move onto itself, a namespace that cannot take it).
    let hidden_id = i["query"]["pages"][0]["pageid"].as_u64().expect("the page");
    for (to, by_id) in [
        ("Project:Tree/Hidden", false),
        ("Project:Tree/Hidden", true),
        ("Special:Elsewhere", false),
        ("Special:Elsewhere", true),
    ] {
        let from = if by_id {
            format!("fromid={hidden_id}")
        } else {
            "from=Project:Tree/Hidden".to_string()
        };
        let r = bob
            .api_post(&format!("action=move&{from}&to={to}&token={bt}"))
            .await;
        assert_eq!(
            r["error"]["code"],
            if by_id {
                "nosuchpageid"
            } else {
                "missingtitle"
            },
            "{r}"
        );
        assert!(!r.to_string().contains("Hidden"), "{r}");
    }
}

/// Partial undeletion (09 §4.3) and hiding log events (`type=logging`).
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn partial_undelete_and_hidden_events() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("partial").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let bt = enc(&bob.csrf().await);
    let mt = enc(&mallory.csrf().await);
    let mut revids = Vec::new();
    for text in ["one", "two", "three"] {
        let r = alice
            .api_post(&format!(
                "action=edit&title=Project:Partial&text={text}&token={t}"
            ))
            .await;
        revids.push(r["edit"]["newrevid"].as_u64().unwrap());
    }
    let page_id = alice
        .api("action=query&prop=info&titles=Project:Partial")
        .await["query"]["pages"][0]["pageid"]
        .as_u64()
        .unwrap();
    alice
        .api_post(&format!("action=delete&title=Project:Partial&token={t}"))
        .await;

    // Restore the latest revision only: the page is back, the two older revisions stay
    // hidden, and the restore event lists them.
    let r = alice
        .api_post(&format!(
            "action=undelete&title=Project:Partial&revisions={}&token={t}",
            revids[2]
        ))
        .await;
    assert_eq!(r["undelete"]["revisions"], 1, "{r}");
    assert_eq!(
        r["undelete"]["ts-kept"],
        json!([revids[0], revids[1]]),
        "{r}"
    );
    let i = anon
        .api("action=query&prop=revisions&rvprop=ids|content&rvslots=main&rvlimit=10&titles=Project:Partial")
        .await;
    let revs = i["query"]["pages"][0]["revisions"].as_array().unwrap();
    assert_eq!(revs.len(), 3, "{i}");
    let find = |id: u64| revs.iter().find(|r| r["revid"] == id).cloned().unwrap();
    assert_eq!(find(revids[0])["texthidden"], true, "{i}");
    assert_eq!(find(revids[1])["texthidden"], true, "{i}");
    assert!(find(revids[2]).get("texthidden").is_none(), "{i}");
    assert!(i.to_string().contains("three"), "{i}");
    assert!(!i.to_string().contains("\"one\""), "{i}");
    let l = anon
        .api("action=query&list=logevents&letype=delete&lelimit=5")
        .await;
    let e = &l["query"]["logevents"][0];
    assert_eq!(e["action"], "restore", "{l}");
    assert_eq!(e["pageid"], page_id, "{l}");
    assert_eq!(e["params"]["kept"], json!([revids[0], revids[1]]), "{l}");
    // The two revision-deletion events sit behind it.
    assert_eq!(l["query"]["logevents"][1]["action"], "revision", "{l}");
    // Naming nothing that is deleted is refused; naming a second of history works.
    let r = alice
        .api_post(&format!(
            "action=undelete&title=Project:Partial&revisions=999999&token={t}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "cantundelete", "{r}");

    // A log event is hidden by its log ID: the block's comment and action go.
    let b = bob
        .api_post(&format!(
            "action=block&user=Mallory&reason=naughty&token={bt}"
        ))
        .await;
    let logid = b["block"]["id"].as_u64().unwrap();
    let r = mallory
        .api_post(&format!(
            "action=revisiondelete&type=logging&ids={logid}&hide=comment&token={mt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=logging&ids={logid}|999999&hide=comment%7Ccontent&token={t}"
        ))
        .await;
    let items = r["revisiondelete"]["items"].as_array().unwrap();
    assert_eq!(items[0]["status"], "Success", "{r}");
    assert_eq!(items[0]["commenthidden"], true, "{r}");
    assert_eq!(items[1]["errors"][0]["code"], "nosuchlogid", "{r}");
    let l = anon
        .api("action=query&list=logevents&letype=block&lelimit=5")
        .await;
    let e = &l["query"]["logevents"][0];
    assert_eq!(e["actionhidden"], true, "{l}");
    assert_eq!(e["commenthidden"], true, "{l}");
    assert!(e.get("params").is_none(), "{l}");
    assert!(e.get("title").is_none(), "{l}");
    assert!(!l.to_string().contains("naughty"), "{l}");
    let l = anon
        .api("action=query&list=logevents&letype=delete&lelimit=1")
        .await;
    assert_eq!(l["query"]["logevents"][0]["action"], "event", "{l}");
    // Shown again.
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=logging&ids={logid}&show=comment%7Ccontent&token={t}"
        ))
        .await;
    assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    let l = anon
        .api("action=query&list=logevents&letype=block&lelimit=1")
        .await;
    assert!(l.to_string().contains("naughty"), "{l}");
    assert!(
        l["query"]["logevents"][0].get("actionhidden").is_none(),
        "{l}"
    );
}

/// Interface pages need `editinterface` (0095 §4), which `sysop` holds and a user does not;
/// and one under a read restriction is no override (§5).
#[tokio::test]
async fn interface_pages_need_editinterface() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("interface").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bt = enc(&bob.csrf().await);
    let refused = bob
        .api_post(&format!(
            "action=edit&title=Interface:Ts-new&text=Mine&token={bt}"
        ))
        .await;
    assert_eq!(refused["error"]["code"], "permissiondenied", "{refused}");
    grant(&app, "Bob", "sysop").await;
    let made = bob
        .api_post(&format!(
            "action=edit&title=Interface:Ts-new&text=Create&token={bt}"
        ))
        .await;
    assert_eq!(made["edit"]["result"], "Success", "{made}");
    // Restricted to a group, the page is no longer an override.
    let p = bob
        .api_post(&format!(
            "action=protect&title=Interface:Ts-new&protections=read%3Dsysop&token={bt}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let si = alice
        .api_post("action=query&meta=siteinfo&siprop=triplespace")
        .await;
    assert!(
        si["query"]["triplespace"]["interface"]["messages"]
            .get("ts-new")
            .is_none(),
        "{si}"
    );
}

/// A list's titles from an Action API reply.
fn listed_titles(reply: &Value, list: &str) -> Vec<String> {
    reply["query"][list]
        .as_array()
        .unwrap_or_else(|| panic!("{list}: {reply}"))
        .iter()
        .filter_map(|row| row["title"].as_str().map(str::to_owned))
        .collect()
}

/// The titles in recent changes' edits, Alice's contributions and her watchlist.
async fn change_lists(client: &mut Client) -> [Vec<String>; 3] {
    let rc = client
        .api("action=query&list=recentchanges&rcprop=title%7Cids&rctype=edit%7Cnew&rclimit=500")
        .await;
    let uc = client
        .api("action=query&list=usercontribs&ucuser=Alice&ucprop=title%7Cids&uclimit=500")
        .await;
    let wl = client
        .api("action=query&list=watchlist&wlprop=title%7Cids&wltype=edit%7Cnew&wllimit=500")
        .await;
    [
        listed_titles(&rc, "recentchanges"),
        listed_titles(&uc, "usercontribs"),
        listed_titles(&wl, "watchlist"),
    ]
}

/// A deleted page's changes leave recent changes, contributions and the watchlist, for
/// everyone, its administrator included, as MediaWiki moves a deleted page's revisions out
/// of `recentchanges`: an adopted item's and an edited page's alike. The deletions' log
/// events stay; `prop=deletedrevisions` still has the revisions; an undeletion brings the
/// rows back (16 §4.1; 0020 §1, A19).
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_deleted_pages_changes_leave_the_lists() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice) =
        instance_with("deleted", Some(format!("https://{HOST}/"))).await;
    // The e2e fixture's items and properties, adopted with their revisions dated yesterday
    // so that they are inside recent changes' window.
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let yesterday = triplespace_projections::feed::iso8601(
        u64::try_from(now.as_micros()).unwrap() - 86_400_000_000,
    );
    let xml = std::fs::read_to_string(fixtures.join("site-entities.xml"))
        .unwrap()
        .replace("2026-09-20T14:02:11Z", &yesterday);
    let dump =
        std::env::temp_dir().join(format!("tsmoderation-{}-entities.xml", std::process::id()));
    std::fs::write(&dump, xml).unwrap();
    adopt::run(adopt::Adopt {
        job_id: None,
        database: database.clone(),
        tenant: TENANT.into(),
        dump: dump.clone(),
        source: format!("https://{HOST}/"),
        version: Some("test".into()),
        frozen: true,
        current_only: false,
        counters: Some("item=6,property=12".into()),
        log_floor: 0,
        entity_sources: vec![],
        subsidiary: None,
        batch: 200,
        skip_talk: false,
        wiki: triplespace_cli::common::WikiArgs::default(),
        no_accounts: false,
    })
    .await
    .expect("adopt");
    let _ = std::fs::remove_file(&dump);

    let token = enc(&alice.csrf().await);
    let edit = alice
        .api_post(&format!(
            "action=edit&title=Project:Note&text=Hello.&token={token}"
        ))
        .await;
    assert_eq!(edit["edit"]["result"], "Success", "{edit}");
    let tokens = alice.api("action=query&meta=tokens&type=watch").await;
    let wt = enc(tokens["query"]["tokens"]["watchtoken"].as_str().unwrap());
    let watched = alice
        .api_post(&format!(
            "action=watch&titles=Item:Q6%7CProject:Note&token={wt}"
        ))
        .await;
    assert!(watched.get("error").is_none(), "{watched}");

    let names = ["recent changes", "contributions", "watchlist"];
    for (list, name) in change_lists(&mut alice).await.iter().zip(names) {
        for title in ["Item:Q6", "Library Base:Note"] {
            assert!(list.iter().any(|x| x == title), "{name} before: {list:?}");
        }
    }

    for title in ["Item:Q6", "Project:Note"] {
        let deletion = alice
            .api_post(&format!(
                "action=delete&title={title}&reason=Test&token={token}"
            ))
            .await;
        assert!(deletion.get("error").is_none(), "{title}: {deletion}");
    }
    for (list, name) in change_lists(&mut alice).await.iter().zip(names) {
        for title in ["Item:Q6", "Library Base:Note"] {
            assert!(
                !list.iter().any(|x| x == title),
                "{name} after deleting {title}: {list:?}"
            );
        }
    }
    // The deletions themselves are in recent changes, as log events.
    let rc = alice
        .api("action=query&list=recentchanges&rcprop=title%7Cloginfo&rctype=log&rclimit=500")
        .await;
    let deleted: Vec<String> = rc["query"]["recentchanges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["logtype"] == "delete")
        .filter_map(|row| row["title"].as_str().map(str::to_owned))
        .collect();
    for title in ["Item:Q6", "Library Base:Note"] {
        assert!(
            deleted.iter().any(|x| x == title),
            "the deletion of {title}: {rc}"
        );
    }
    // The deletion group still reads the revisions.
    let dr = alice
        .api("action=query&prop=deletedrevisions&titles=Project:Note&drvprop=ids")
        .await;
    assert!(
        dr["query"]["pages"][0]["deletedrevisions"]
            .as_array()
            .is_some_and(|revisions| !revisions.is_empty()),
        "{dr}"
    );
    // An undeletion brings the page's rows back.
    let undeletion = alice
        .api_post(&format!("action=undelete&title=Project:Note&token={token}"))
        .await;
    assert!(undeletion.get("error").is_none(), "{undeletion}");
    let [rc, _, _] = change_lists(&mut alice).await;
    assert!(
        rc.iter().any(|x| x == "Library Base:Note"),
        "after undeletion: {rc:?}"
    );
    assert!(!rc.iter().any(|x| x == "Item:Q6"), "still deleted: {rc:?}");
}

/// 0117 §1, §3, §4 (09 §6.7): `action=rollback` undoes the latest actor's run of edits to
/// a page and to a local entity in one step, tagged `mw-rollback`, for a holder of
/// `rollback`; it refuses when someone else edited last, when there is nobody to go back
/// to, and without the right.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn rollback() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("rollback").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let t = enc(&alice.csrf().await);
    let bt = enc(&bob.csrf().await);
    let rollback_token = |c: Value| {
        enc(c["query"]["tokens"]["rollbacktoken"]
            .as_str()
            .expect("a rollback token"))
    };
    let rt = rollback_token(alice.api("action=query&meta=tokens&type=rollback").await);
    let brt = rollback_token(bob.api("action=query&meta=tokens&type=rollback").await);

    // A page Alice wrote and Bob edited twice.
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Roll&text=One.&token={t}"
        ))
        .await;
    let first = e["edit"]["newrevid"].as_u64().unwrap();
    bob.api_post(&format!(
        "action=edit&title=Project:Roll&text=Two.&token={bt}"
    ))
    .await;
    let e = bob
        .api_post(&format!(
            "action=edit&title=Project:Roll&text=Three.&token={bt}"
        ))
        .await;
    let third = e["edit"]["newrevid"].as_u64().unwrap();

    // Without the right, with a token of the wrong session, or naming the wrong user,
    // nothing is rolled back.
    let r = bob
        .api_post(&format!(
            "action=rollback&title=Project:Roll&user=Bob&token={brt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Roll&user=Bob&token={brt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "badtoken", "{r}");
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Roll&user=Alice&token={rt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "alreadyrolled", "{r}");
    assert_eq!(r["error"]["currentrevid"], third, "{r}");
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Roll&user=Nobody&token={rt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "nosuchuser", "{r}");
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Missing&user=Bob&token={rt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "missingtitle", "{r}");

    // Rolled back: Alice's text again, in one revision, tagged, with MediaWiki's summary.
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Roll&user=Bob&token={rt}"
        ))
        .await;
    let done = &r["rollback"];
    assert_eq!(done["title"], "Library Base:Roll", "{r}");
    assert_eq!(done["old_revid"], third, "{r}");
    assert_eq!(done["last_revid"], first, "{r}");
    assert_eq!(done["records"], 1, "{r}");
    let new = done["revid"].as_u64().unwrap();
    assert!(new > third, "{r}");
    let v = alice
        .api("action=query&prop=revisions&titles=Project:Roll&rvprop=ids%7Cuser%7Ccomment%7Ctags%7Ccontent&rvslots=main&rvlimit=1")
        .await;
    let rev = &v["query"]["pages"][0]["revisions"][0];
    assert_eq!(rev["revid"], new, "{v}");
    assert_eq!(rev["user"], "Alice", "{v}");
    assert_eq!(rev["slots"]["main"]["content"], "One.", "{v}");
    assert!(
        rev["tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().any(|x| x == "mw-rollback")),
        "{v}"
    );
    let comment = rev["comment"].as_str().unwrap_or_default();
    assert!(
        comment.starts_with("Reverted edits by [[Special:Contributions/Bob|Bob]]")
            && comment.ends_with("to last revision by [[User:Alice|Alice]]"),
        "{v}"
    );
    // A second rollback finds Alice's own revision on top.
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Roll&user=Bob&token={rt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "alreadyrolled", "{r}");

    // A page only Bob wrote has nobody to go back to.
    bob.api_post(&format!(
        "action=edit&title=Project:Solo&text=Mine.&token={bt}"
    ))
    .await;
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Solo&user=Bob&token={rt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "onlyauthor", "{r}");

    // An entity: Bob's two edits go in one rollback, by inverse operations, with the
    // summary given; Alice's label is back and Bob's description gone.
    let data = enc(r#"{"labels":{"en":{"language":"en","value":"Catalogue"}}}"#);
    let r = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={data}&token={t}"
        ))
        .await;
    let q = r["entity"]["id"].as_str().expect("an item").to_string();
    let r = bob
        .api_post(&format!(
            "action=wbsetlabel&id={q}&language=en&value=Vandalised&token={bt}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = bob
        .api_post(&format!(
            "action=wbsetdescription&id={q}&language=en&value=Nonsense&token={bt}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Item:{q}&user=Bob&summary=Vandalism&token={rt}"
        ))
        .await;
    let done = &r["rollback"];
    assert_eq!(done["id"], q.as_str(), "{r}");
    assert_eq!(done["summary"], "Vandalism", "{r}");
    assert!(done["records"].as_u64().is_some_and(|n| n >= 1), "{r}");
    let v = alice.api(&format!("action=wbgetentities&ids={q}")).await;
    let entity = &v["entities"][&q];
    assert_eq!(entity["labels"]["en"]["value"], "Catalogue", "{v}");
    assert!(entity["descriptions"].get("en").is_none(), "{v}");
    assert_eq!(entity["lastrevid"], done["revid"], "{v}");
    let rc = alice
        .api("action=query&list=recentchanges&rcprop=title%7Ctags%7Ccomment%7Cuser&rctag=mw-rollback&rclimit=20")
        .await;
    let rows = rc["query"]["recentchanges"].as_array().unwrap();
    assert!(
        rows.iter().any(|row| row["title"] == format!("Item:{q}")
            && row["user"] == "Alice"
            && row["comment"]
                .as_str()
                .is_some_and(|c| c.ends_with("Vandalism"))),
        "{rc}"
    );
    assert!(
        rows.iter().any(|row| row["title"] == "Library Base:Roll"),
        "{rc}"
    );

    // A holder who may not edit the page may not roll it back: `rollback` is checked
    // with `edit` along the page's chain (0117 §3). Bob, now an administrator, rolls
    // back Carol's edit to an open page, and not her edit to one protected beyond him.
    grant(&app, "Bob", "sysop").await;
    let ct = enc(&carol.csrf().await);
    for title in ["Project:Roll", "Project:Solo"] {
        alice
            .api_post(&format!("action=edit&title={title}&text=Ours.&token={t}"))
            .await;
        let e = carol
            .api_post(&format!("action=edit&title={title}&text=Hers.&token={ct}"))
            .await;
        assert!(e.get("error").is_none(), "{e}");
    }
    let p = alice
        .api_post(&format!(
            "action=protect&title=Project:Roll&protections=edit%3Dsuppress&token={t}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let brt = rollback_token(bob.api("action=query&meta=tokens&type=rollback").await);
    let r = bob
        .api_post(&format!(
            "action=rollback&title=Project:Solo&user=Carol&token={brt}"
        ))
        .await;
    assert_eq!(r["rollback"]["records"], 1, "{r}");
    let r = bob
        .api_post(&format!(
            "action=rollback&title=Project:Roll&user=Carol&token={brt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "protectedpage", "{r}");
}

/// 0117 §3 (09 §6.7, §5.3): a holder of `rollback` who may not read a page learns nothing
/// of it from `action=rollback` by title. Whoever is named and whichever token is sent,
/// the answer is the one a title with no page gets, and nothing is written: no revision,
/// no `mw-rollback` tag, no log event.
#[tokio::test(flavor = "multi_thread")]
async fn rollback_of_a_page_the_caller_cannot_read_is_the_answer_for_a_missing_title() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    rollback_unreadable("rollbackhidden", false).await;
}

/// 0117 §3 (09 §6.7, §5.3): the same by page ID, where the answer is the one an ID with
/// no page gets, so that page IDs cannot be tried one by one to find what exists.
#[tokio::test(flavor = "multi_thread")]
async fn rollback_of_a_page_the_caller_cannot_read_is_the_answer_for_a_missing_page_id() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    rollback_unreadable("rollbackhiddenid", true).await;
}

/// The two tests above: Bob, an administrator outside `board`, asks to roll back a page
/// confidential to `board`, naming it by title or (`by_id`) by page ID.
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn rollback_unreadable(name: &str, by_id: bool) {
    let (_database, app, mut alice) = instance(name).await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    // Alice and Carol sit on the board; Bob is an administrator outside it, so he holds
    // `rollback` and `edit` and cannot read what is confidential to `board`.
    grant(&app, "Alice", "board").await;
    grant(&app, "Carol", "board").await;
    grant(&app, "Bob", "sysop").await;
    let t = enc(&alice.csrf().await);
    let ct = enc(&carol.csrf().await);
    let bt = enc(&bob.csrf().await);
    let rollback_token = |c: Value| {
        enc(c["query"]["tokens"]["rollbacktoken"]
            .as_str()
            .expect("a rollback token"))
    };
    let brt = rollback_token(bob.api("action=query&meta=tokens&type=rollback").await);
    let art = rollback_token(alice.api("action=query&meta=tokens&type=rollback").await);

    // Two pages alike, Alice's text with Carol's two edits on top: one stays open, as
    // proof that Bob's rollback of such a page works, and one is made confidential.
    let mut latest = Vec::new();
    for title in ["Project:Open", "Project:Minutes"] {
        let e = alice
            .api_post(&format!("action=edit&title={title}&text=Ours.&token={t}"))
            .await;
        assert!(e.get("error").is_none(), "{e}");
        for text in ["Hers.", "Hers+again."] {
            let e = carol
                .api_post(&format!("action=edit&title={title}&text={text}&token={ct}"))
                .await;
            assert!(e.get("error").is_none(), "{e}");
            if text == "Hers+again." {
                latest.push(e["edit"]["newrevid"].as_u64().expect("a revision"));
            }
        }
    }
    let hidden_latest = latest[1];
    let p = alice
        .api_post(&format!(
            "action=protect&title=Project:Minutes&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let i = alice
        .api("action=query&prop=info&titles=Project:Minutes")
        .await;
    let hidden_id = i["query"]["pages"][0]["pageid"].as_u64().expect("the page");
    // Bob cannot read it: for him it is missing.
    let i = bob
        .api("action=query&prop=info&titles=Project:Minutes")
        .await;
    assert_eq!(i["query"]["pages"][0]["missing"], true, "{i}");
    let events = "action=query&list=logevents&leprop=ids%7Ctype%7Ctitle%7Cuser&lelimit=500";
    let log_before = alice.api(events).await["query"]["logevents"].clone();
    assert!(log_before.as_array().is_some_and(|l| !l.is_empty()));

    // What a page that does not exist answers, by title or by ID. The hidden page must
    // answer the same, whole error object, for every way of asking: the right user, a
    // user who did not edit last (`alreadyrolled` on a readable page), a user who does not
    // exist, the caller's CSRF token in place of the rollback token, and a token that is
    // nobody's. Nothing in the order of the tests may tell the two apart.
    let absent_id = 999_999_u64;
    let asks = [
        ("user=Carol", brt.as_str()),
        ("user=Alice", brt.as_str()),
        ("user=Bob", brt.as_str()),
        ("user=Nobody", brt.as_str()),
        ("user=Carol", bt.as_str()),
        ("user=Carol&summary=Why&markbot=1&tags=x", brt.as_str()),
        ("user=Carol", "nonsense%2B%5C"),
        ("user=Alice", "nonsense%2B%5C"),
    ];
    for (ask, token) in asks {
        let (hidden, absent) = if by_id {
            (format!("pageid={hidden_id}"), format!("pageid={absent_id}"))
        } else {
            (
                "title=Project:Minutes".to_string(),
                "title=Project:Absent".to_string(),
            )
        };
        let h = bob
            .api_post(&format!("action=rollback&{hidden}&{ask}&token={token}"))
            .await;
        let a = bob
            .api_post(&format!("action=rollback&{absent}&{ask}&token={token}"))
            .await;
        assert!(h.get("rollback").is_none(), "{ask} {hidden}: {h}");
        // The same answer, but for the ID the request itself named.
        let echo = |v: &Value, id: u64| v.to_string().replace(&id.to_string(), "ID");
        assert_eq!(
            echo(&h["error"], hidden_id),
            echo(&a["error"], absent_id),
            "{ask} {hidden}: a hidden page answers {h}, a missing one {a}"
        );
        assert_eq!(
            echo(&h, hidden_id),
            echo(&a, absent_id),
            "{ask} {hidden}: a hidden page answers {h}, a missing one {a}"
        );
        assert!(!h.to_string().contains("Minutes"), "{h}");
        assert!(!h.to_string().contains(&hidden_latest.to_string()), "{h}");
        // With a good token and a real user, that answer is "no such page".
        if token != "nonsense%2B%5C" && ask != "user=Nobody" {
            let code = if by_id {
                "nosuchpageid"
            } else {
                "missingtitle"
            };
            assert_eq!(h["error"]["code"], code, "{ask}: {h}");
        }
        if token == "nonsense%2B%5C" {
            assert_eq!(h["error"]["code"], "badtoken", "{ask}: {h}");
        }
    }

    // Nothing was written: Carol's revision is still the latest, untagged, no change
    // anywhere carries `mw-rollback`, and the log is as it was.
    let v = alice
        .api("action=query&prop=revisions&titles=Project:Minutes&rvprop=ids%7Cuser%7Ctags%7Ccontent&rvslots=main&rvlimit=10")
        .await;
    let revs = v["query"]["pages"][0]["revisions"]
        .as_array()
        .expect("revisions");
    assert_eq!(revs.len(), 3, "{v}");
    assert_eq!(revs[0]["revid"], hidden_latest, "{v}");
    assert_eq!(revs[0]["user"], "Carol", "{v}");
    assert_eq!(revs[0]["slots"]["main"]["content"], "Hers again.", "{v}");
    assert!(
        revs.iter()
            .all(|r| !r["tags"].as_array().is_some_and(|tags| tags
                .iter()
                .any(|x| x == "mw-rollback" || x == "mw-reverted"))),
        "{v}"
    );
    let rc = alice
        .api("action=query&list=recentchanges&rcprop=title%7Ctags%7Cuser&rctag=mw-rollback&rclimit=50")
        .await;
    assert_eq!(rc["query"]["recentchanges"], json!([]), "{rc}");
    let log_after = alice.api(events).await["query"]["logevents"].clone();
    assert_eq!(log_after, log_before);

    // The refusals were for want of reading, not of anything else: the open twin rolls
    // back for Bob, and so does the hidden page for Alice, who may read it.
    let r = bob
        .api_post(&format!(
            "action=rollback&title=Project:Open&user=Carol&token={brt}"
        ))
        .await;
    assert_eq!(r["rollback"]["old_revid"], latest[0], "{r}");
    assert_eq!(r["rollback"]["records"], 1, "{r}");
    let r = alice
        .api_post(&format!(
            "action=rollback&pageid={hidden_id}&user=Carol&token={art}"
        ))
        .await;
    assert_eq!(r["rollback"]["old_revid"], hidden_latest, "{r}");
    assert_eq!(r["rollback"]["records"], 1, "{r}");
}

/// 0047 §7, §11 (21 §4.1; 18 §3.2): `GET /nuke/preview` lists what an account did, by
/// kind, with what will be left alone marked, and `POST /nuke` queues one job that
/// deletes what the account created, rolls back its latest edits to others' pages and
/// entities, and hides its posts in others' threads, leaving alone what someone else
/// edited since and what the selection left out. Both need `nuke`.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn nuke() {
    use triplespace_api_ingest::jobs;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("nuke").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let t = enc(&alice.csrf().await);
    let bt = enc(&bob.csrf().await);
    let ct = enc(&carol.csrf().await);
    let (token, btoken) = (alice.csrf().await, bob.csrf().await);

    // What Bob did: a page of his own; two edits to Alice's page; an edit Carol edited
    // over; a label on Alice's item; an item of his own; a thread, and a post in Alice's.
    bob.api_post(&format!(
        "action=edit&title=Project:Spam&text=Buy.&token={bt}"
    ))
    .await;
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Good&text=Fine.&token={t}"
        ))
        .await;
    let good = e["edit"]["pageid"].as_u64().unwrap();
    for text in ["Worse.", "Worst."] {
        bob.api_post(&format!(
            "action=edit&title=Project:Good&text={text}&token={bt}"
        ))
        .await;
    }
    alice
        .api_post(&format!(
            "action=edit&title=Project:Mixed&text=One.&token={t}"
        ))
        .await;
    bob.api_post(&format!(
        "action=edit&title=Project:Mixed&text=Two.&token={bt}"
    ))
    .await;
    carol
        .api_post(&format!(
            "action=edit&title=Project:Mixed&text=Three.&token={ct}"
        ))
        .await;
    let data = enc(r#"{"labels":{"en":{"language":"en","value":"Catalogue"}}}"#);
    let r = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={data}&token={t}"
        ))
        .await;
    let q = r["entity"]["id"].as_str().expect("an item").to_string();
    bob.api_post(&format!(
        "action=wbsetlabel&id={q}&language=en&value=Vandalised&token={bt}"
    ))
    .await;
    let r = bob
        .api_post(&format!(
            "action=wbeditentity&new=item&data={data}&token={bt}"
        ))
        .await;
    let q2 = r["entity"]["id"].as_str().expect("an item").to_string();
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Welcome", "target": {"kind": "page", "id": good}, "text": "Hello", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let hers = r.body["thread"].as_u64().unwrap();
    let base = r.body["base"].as_u64().unwrap();
    let read = alice.rest("GET", &format!("/thread/{hers}"), None).await;
    let first = read.body["posts"][0]["id"].as_u64().unwrap();
    let r = bob
        .rest(
            "POST",
            &format!("/thread/{hers}/post"),
            Some(json!({"inReplyTo": first, "text": "Buy now", "base": base, "token": btoken})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = bob
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Offers", "target": {"kind": "page", "id": good}, "text": "Cheap", "token": btoken})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let his = r.body["thread"].as_u64().unwrap();

    // The preview needs the right, and a target.
    let r = bob.rest("GET", "/nuke/preview?target=Bob", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = alice.rest("GET", "/nuke/preview", None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "nuke-target", "{}", r.body);
    let r = alice.rest("GET", "/nuke/preview?target=Nobody", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    let r = alice.rest("GET", "/nuke/preview?target=Bob", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let found = r.body["candidates"].as_array().unwrap().clone();
    let by_group = |group: &str| -> Vec<Value> {
        found
            .iter()
            .filter(|c| c["group"] == group)
            .cloned()
            .collect()
    };
    let spam = by_group("created-page");
    assert_eq!(spam.len(), 1, "{}", r.body);
    assert!(
        spam[0]["title"].as_str().unwrap().ends_with(":Spam"),
        "{}",
        r.body
    );
    let edited = by_group("edited-page");
    assert_eq!(edited.len(), 2, "{}", r.body);
    let mixed = edited
        .iter()
        .find(|c| c["title"].as_str().unwrap().ends_with(":Mixed"))
        .expect("Mixed");
    assert_eq!(mixed["left"], "edited since by someone else", "{}", r.body);
    let rolled = edited
        .iter()
        .find(|c| c["title"].as_str().unwrap().ends_with(":Good"))
        .expect("Good");
    assert!(rolled.get("left").is_none(), "{}", r.body);
    assert_eq!(rolled["records"], 2, "{}", r.body);
    assert_eq!(by_group("created-entity")[0]["id"], format!("entity:{q2}"));
    assert_eq!(by_group("edited-entity")[0]["id"], format!("entity:{q}"));
    assert_eq!(by_group("created-thread")[0]["id"], format!("thread:{his}"));
    let posts = by_group("post");
    assert_eq!(posts.len(), 1, "{}", r.body);
    assert_eq!(posts[0]["title"], "Welcome", "{}", r.body);
    assert_eq!(r.body["actionable"], 6, "{}", r.body);
    assert_eq!(r.body["counts"]["edited-page"], 2, "{}", r.body);

    // A pattern and a namespace narrow it.
    let r = alice
        .rest("GET", "/nuke/preview?target=Bob&pattern=Sp%25", None)
        .await;
    assert_eq!(
        r.body["candidates"].as_array().unwrap().len(),
        1,
        "{}",
        r.body
    );
    let r = alice
        .rest("GET", "/nuke/preview?target=Bob&namespace=4", None)
        .await;
    assert!(
        r.body["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["ns"] == 4),
        "{}",
        r.body
    );
    // Carol did nothing Bob-like: her own edit to Alice's page is the latest.
    let r = alice.rest("GET", "/nuke/preview?target=Carol", None).await;
    assert_eq!(r.body["actionable"], 1, "{}", r.body);

    // Starting it needs the right and a token; the selection leaves Bob's item out.
    let select: Vec<Value> = found
        .iter()
        .filter(|c| c["id"] != format!("entity:{q2}").as_str())
        .map(|c| c["id"].clone())
        .collect();
    let r = bob
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Bob", "token": btoken})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = alice
        .rest("POST", "/nuke", Some(json!({"target": "Bob"})))
        .await;
    assert_ne!(r.status, StatusCode::OK, "{}", r.body);
    let r = alice
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Bob", "select": [], "token": token})),
        )
        .await;
    assert_eq!(r.body["code"], "nuke-nothing", "{}", r.body);
    let r = alice
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Bob", "select": select, "reason": "Spam", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let job = r.body["job"].as_u64().expect("a job");
    assert_eq!(r.body["candidates"], 5, "{}", r.body);

    // The runner carries it, under the ID the route answered with.
    let ran = jobs::run_once(
        app.store(),
        app.pipeline(),
        &jobs::Runner::new("runner test"),
        triplespace_cli::common::now,
    )
    .await
    .expect("the pass")
    .expect("a job waited");
    assert_eq!(ran.job_id, job);
    assert_eq!(ran.error, None);

    // Bob's page and thread are deleted; his item, left out, is not.
    let v = carol.api("action=query&titles=Project:Spam").await;
    assert_eq!(v["query"]["pages"][0]["missing"], true, "{v}");
    assert!(!v.to_string().contains("pageid"), "{v}");
    let r = carol.rest("GET", &format!("/thread/{his}"), None).await;
    assert_ne!(r.status, StatusCode::OK, "{}", r.body);
    let v = carol.api(&format!("action=wbgetentities&ids={q2}")).await;
    assert_eq!(
        v["entities"][&q2]["labels"]["en"]["value"], "Catalogue",
        "{v}"
    );
    // Alice's page and item are back as she left them, in one rollback each.
    let v = carol
        .api("action=query&prop=revisions&titles=Project:Good&rvprop=content%7Ctags")
        .await;
    let rev = &v["query"]["pages"][0]["revisions"][0];
    assert_eq!(rev["content"], "Fine.", "{v}");
    assert!(
        rev["tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().any(|x| x == "mw-rollback")),
        "{v}"
    );
    let v = carol.api(&format!("action=wbgetentities&ids={q}")).await;
    assert_eq!(
        v["entities"][&q]["labels"]["en"]["value"], "Catalogue",
        "{v}"
    );
    // The page Carol edited over is as she left it.
    let v = carol
        .api("action=query&prop=revisions&titles=Project:Mixed&rvprop=content")
        .await;
    assert_eq!(
        v["query"]["pages"][0]["revisions"][0]["content"], "Three.",
        "{v}"
    );
    // Bob's post in Alice's thread is hidden from Carol; the thread stands.
    let r = carol.rest("GET", &format!("/thread/{hers}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(!r.body.to_string().contains("Buy now"), "{}", r.body);
    assert!(r.body.to_string().contains("Hello"), "{}", r.body);

    // The job says what it did and what it left alone, and each deletion is its own
    // `delete/delete` event.
    let r = alice.rest("GET", &format!("/jobs/{job}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["mode"], "nuke", "{}", r.body);
    let did = &r.body["counts"]["nuke"];
    assert_eq!(did["deleted"], 2, "{}", r.body);
    assert_eq!(did["rolled_back"], 2, "{}", r.body);
    assert_eq!(did["hidden"], 1, "{}", r.body);
    assert_eq!(
        did["left"][0]["reason"], "edited since by someone else",
        "{}",
        r.body
    );
    let v = alice
        .api("action=query&list=logevents&letype=delete&leprop=title%7Ctype%7Ccomment")
        .await;
    let events = v["query"]["logevents"].as_array().unwrap();
    assert!(
        events.iter().any(|e| e["title"] == "Library Base:Spam"
            && e["action"] == "delete"
            && e["comment"].as_str().is_some_and(|c| c.ends_with("Spam"))),
        "{v}"
    );

    // Nothing is left for a second Nuke but what the first left alone.
    let r = alice.rest("GET", "/nuke/preview?target=Bob", None).await;
    let again = r.body["candidates"].as_array().unwrap();
    assert!(
        again
            .iter()
            .filter(|c| c.get("left").is_none())
            .all(|c| c["id"] == format!("entity:{q2}").as_str()),
        "{}",
        r.body
    );
}

/// 0047 §7 (21 §4.1): with `deletetalk` a deleted page's talk page goes with it, and with
/// `hide_summaries` the edit summaries of the target's records are hidden, which needs
/// `deleterevision`.
#[tokio::test(flavor = "multi_thread")]
async fn nuke_takes_talk_pages_and_hides_summaries() {
    use triplespace_api_ingest::jobs;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("nukeoptions").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let t = enc(&alice.csrf().await);
    let bt = enc(&bob.csrf().await);
    let token = alice.csrf().await;

    // Bob's page, with a thread of Alice's on its talk page, and his edit to her page.
    let e = bob
        .api_post(&format!(
            "action=edit&title=Project:Junk&text=Buy.&token={bt}"
        ))
        .await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");
    let junk =
        bob.api("action=query&prop=info&titles=Project:Junk").await["query"]["pages"][0]["pageid"]
            .as_u64()
            .unwrap();
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": junk}, "subject": "What is this?",
                "text": "Spam?", "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    alice
        .api_post(&format!(
            "action=edit&title=Project:Good&text=Fine.&summary=A+start&token={t}"
        ))
        .await;
    bob.api_post(&format!(
        "action=edit&title=Project:Good&text=Worse.&summary=Call+555-0100&token={bt}"
    ))
    .await;

    let r = alice
        .rest(
            "POST",
            "/nuke",
            Some(
                json!({"target": "Bob", "reason": "Spam", "deletetalk": true,
                "hide_summaries": true, "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let job = r.body["job"].as_u64().expect("a job");
    let ran = jobs::run_once(
        app.store(),
        app.pipeline(),
        &jobs::Runner::new("runner test"),
        triplespace_cli::common::now,
    )
    .await
    .expect("the pass")
    .expect("a job waited");
    assert_eq!(ran.error, None);

    // The page is gone, and its talk page with it: Alice's thread is no longer read.
    let v = carol.api("action=query&titles=Project:Junk").await;
    assert_eq!(v["query"]["pages"][0]["missing"], true, "{v}");
    assert!(!v.to_string().contains("pageid"), "{v}");
    let r = carol.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_ne!(r.status, StatusCode::OK, "{}", r.body);
    // Bob's summary is hidden from Carol; Alice's stands.
    let v = carol
        .api("action=query&prop=revisions&titles=Project:Good&rvprop=comment%7Cuser&rvlimit=10")
        .await;
    assert!(!v.to_string().contains("555-0100"), "{v}");
    assert!(v.to_string().contains("A start"), "{v}");
    let revs = v["query"]["pages"][0]["revisions"].as_array().unwrap();
    assert!(
        revs.iter()
            .any(|r| r["user"] == "Bob" && r["commenthidden"] == true),
        "{v}"
    );
    let r = alice.rest("GET", &format!("/jobs/{job}"), None).await;
    assert!(
        r.body["counts"]["nuke"]["summaries"].as_u64() >= Some(1),
        "{}",
        r.body
    );
}

/// 0047 §7 (A44; 21 §4.1) and 0104 §3, §6 (A20; 05 §3.3): Nuke and the job routes are no
/// way round a confidential restriction. The preview and the job leave out what the
/// administrator may not read; a deletion the job writes keeps the restriction; the
/// finish record names no restricted page; a queued job's parameters are its submitter's
/// alone; and a revert leaves alone what its actor may not read.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn nuke_and_jobs_keep_confidential_pages() {
    use triplespace_api_ingest::jobs;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("nukeconfidential").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut nell = account(&alice.router, "Nell", "nell-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Carol", "sysop").await;
    for name in ["Alice", "Carol", "Nell"] {
        grant(&app, name, "board").await;
    }
    let t = enc(&alice.csrf().await);
    let nt = enc(&nell.csrf().await);
    let (btoken, ctoken) = (bob.csrf().await, carol.csrf().await);

    // What Nell did: a page then restricted, an edit to a restricted page, an edit to a
    // restricted page that was edited since, and a public page.
    for (who, token, title, text) in [
        ("nell", &nt, "Dossier", "Dossier+body."),
        ("alice", &t, "Ledger", "As+left."),
        ("nell", &nt, "Ledger", "Scribble."),
        ("alice", &t, "Stale", "First."),
        ("nell", &nt, "Stale", "Second."),
        ("alice", &t, "Stale", "Third."),
        ("nell", &nt, "Litter", "Litter."),
    ] {
        let c = if who == "nell" { &mut nell } else { &mut alice };
        let r = c
            .api_post(&format!(
                "action=edit&title=Project:{title}&text={text}&token={token}"
            ))
            .await;
        assert!(r.get("error").is_none(), "{r}");
    }
    for title in ["Dossier", "Ledger", "Stale"] {
        let p = alice
            .api_post(&format!(
                "action=protect&title=Project:{title}&protections=read%3Dboard&token={t}"
            ))
            .await;
        assert!(p.get("error").is_none(), "{p}");
    }
    let run = || async {
        jobs::run_once(
            app.store(),
            app.pipeline(),
            &jobs::Runner::new("runner test"),
            triplespace_cli::common::now,
        )
        .await
        .expect("the pass")
        .expect("a job waited")
    };
    let latest = |v: &Value| v["query"]["pages"][0]["revisions"][0]["content"].clone();
    let content = "action=query&prop=revisions&rvprop=content&rvlimit=1&titles=Project:";
    let restricted = |text: &str| {
        ["Dossier", "Ledger", "Stale"]
            .iter()
            .any(|n| text.contains(n))
    };

    // The preview: a sysop outside the board sees the public page alone, whatever the
    // pattern; one on the board sees all four.
    let r = bob.rest("GET", "/nuke/preview?target=Nell", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["candidates"].as_array().unwrap().len(),
        1,
        "{}",
        r.body
    );
    assert!(!restricted(&r.body.to_string()), "{}", r.body);
    let r = bob
        .rest("GET", "/nuke/preview?target=Nell&pattern=Dossier%25", None)
        .await;
    assert_eq!(r.body["actionable"], 0, "{}", r.body);
    assert!(
        r.body["candidates"].as_array().unwrap().is_empty(),
        "{}",
        r.body
    );
    let r = carol.rest("GET", "/nuke/preview?target=Nell", None).await;
    assert_eq!(
        r.body["candidates"].as_array().unwrap().len(),
        4,
        "{}",
        r.body
    );

    // The outsider's job deletes the public page and touches nothing else.
    let r = bob
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Nell", "token": btoken})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["candidates"], 1, "{}", r.body);
    let job = r.body["job"].as_u64().expect("a job");
    assert_eq!(run().await.error, None);
    let r = anon.rest("GET", &format!("/jobs/{job}"), None).await;
    assert_eq!(r.body["counts"]["nuke"]["deleted"], 1, "{}", r.body);
    assert!(!restricted(&r.body.to_string()), "{}", r.body);
    let v = alice.api(&format!("{content}Dossier")).await;
    assert_eq!(latest(&v), "Dossier body.", "{v}");
    let v = alice.api(&format!("{content}Ledger")).await;
    assert_eq!(latest(&v), "Scribble.", "{v}");

    // The board sysop's job. While it waits, its parameters are hers alone.
    let r = carol
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Nell", "token": ctoken})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let job = r.body["job"].as_u64().expect("a job");
    let r = carol.rest("GET", &format!("/jobs/{job}"), None).await;
    assert_eq!(r.body["status"], "queued", "{}", r.body);
    assert!(r.body["params"]["target"].is_string(), "{}", r.body);
    for c in [&mut anon, &mut bob] {
        let r = c.rest("GET", &format!("/jobs/{job}"), None).await;
        assert_eq!(r.body["status"], "queued", "{}", r.body);
        assert!(r.body["params"].is_null(), "{}", r.body);
        let r = c.rest("GET", "/jobs?status=queued", None).await;
        assert!(r.body["jobs"][0]["params"].is_null(), "{}", r.body);
    }
    assert_eq!(run().await.error, None);

    // It deleted the page and rolled the edit back; what it left is listed without a
    // title, and nothing everyone reads names a restricted page.
    let r = anon.rest("GET", &format!("/jobs/{job}"), None).await;
    let did = &r.body["counts"]["nuke"];
    assert_eq!(did["deleted"], 1, "{}", r.body);
    assert_eq!(did["rolled_back"], 1, "{}", r.body);
    let stale = did["left"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["reason"] == "edited since by someone else")
        .expect("the page edited since");
    assert_eq!(stale["title"], "", "{}", r.body);
    assert!(!restricted(&r.body.to_string()), "{}", r.body);
    for c in [&mut anon, &mut bob] {
        let v = c.api("action=query&list=logevents&lelimit=50").await;
        assert!(!restricted(&v.to_string()), "{v}");
        let v = c
            .api("action=query&list=recentchanges&rclimit=50&rcprop=title%7Ccomment%7Cloginfo")
            .await;
        assert!(!restricted(&v.to_string()), "{v}");
    }
    // The deletion kept the restriction: the deleted page is no sysop's to see.
    let v = bob
        .api("action=query&prop=info&titles=Project:Dossier")
        .await;
    assert_eq!(v["query"]["pages"][0]["missing"], true, "{v}");
    let v = bob
        .api("action=query&list=logevents&letype=delete&lelimit=50")
        .await;
    assert!(!v.to_string().contains("Dossier"), "{v}");
    let v = alice
        .api("action=query&list=logevents&letype=delete&lelimit=50")
        .await;
    assert!(v.to_string().contains("Dossier"), "{v}");
    let v = alice.api(&format!("{content}Ledger")).await;
    assert_eq!(latest(&v), "As left.", "{v}");

    // A revert by the sysop outside the board leaves both as they are.
    let r = bob
        .rest(
            "POST",
            &format!("/jobs/{job}/revert"),
            Some(json!({"token": btoken})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let revert = r.body["job"].as_u64().expect("a job");
    assert_eq!(run().await.error, None);
    let v = alice.api(&format!("{content}Ledger")).await;
    assert_eq!(latest(&v), "As left.", "{v}");
    let v = alice.api(&format!("{content}Dossier")).await;
    assert!(!v.to_string().contains("Dossier body."), "{v}");
    let r = anon.rest("GET", &format!("/jobs/{revert}"), None).await;
    assert!(!restricted(&r.body.to_string()), "{}", r.body);

    // One by the board sysop takes both back, the page still restricted.
    let r = carol
        .rest(
            "POST",
            &format!("/jobs/{job}/revert"),
            Some(json!({"token": ctoken})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(run().await.error, None);
    let v = alice.api(&format!("{content}Ledger")).await;
    assert_eq!(latest(&v), "Scribble.", "{v}");
    let v = alice.api(&format!("{content}Dossier")).await;
    assert_eq!(latest(&v), "Dossier body.", "{v}");
    let v = bob
        .api("action=query&prop=info&titles=Project:Dossier")
        .await;
    assert_eq!(v["query"]["pages"][0]["missing"], true, "{v}");
}

/// A page of a MediaWiki XML export, with one revision: its title with its namespace's
/// prefix, the namespace's number, the revision's time, the name of the account that made
/// it, its summary where it has one, and its text.
fn export_page(
    title: &str,
    ns: i32,
    at: &str,
    contributor: &str,
    comment: Option<&str>,
    text: &str,
) -> String {
    let comment = comment.map_or_else(String::new, |c| format!("<comment>{c}</comment>"));
    format!(
        "<page><title>{title}</title><ns>{ns}</ns><id>1</id><revision><id>1</id>\
         <timestamp>{at}</timestamp><contributor><username>{contributor}</username><id>1</id>\
         </contributor>{comment}<model>wikitext</model><format>text/x-wiki</format>\
         <text xml:space=\"preserve\">{text}</text></revision></page>"
    )
}

/// A MediaWiki XML export of `pages`, as a wiki named Elsewhere writes one.
fn export_of(pages: &[String]) -> String {
    format!(
        "<mediawiki xmlns=\"http://www.mediawiki.org/xml/export-0.11/\" version=\"0.11\" \
         xml:lang=\"en\"><siteinfo><sitename>Elsewhere</sitename><dbname>elsewhere</dbname>\
         </siteinfo>{}</mediawiki>",
        pages.concat()
    )
}

/// `action=import` with `xml` as the file, in a multipart body.
async fn import_file(c: &mut Client, token: &str, census: bool, xml: &str) -> Value {
    let census: &[(&str, &str)] = if census { &[("census", "1")] } else { &[] };
    import_file_with(c, token, census, xml).await
}

/// [`import_file`], with the module's other parameters as `more` gives them.
async fn import_file_with(c: &mut Client, token: &str, more: &[(&str, &str)], xml: &str) -> Value {
    const B: &str = "----triplespace-test-boundary";
    let mut body = String::new();
    let mut fields = vec![("token", token)];
    fields.extend_from_slice(more);
    for (k, v) in fields {
        body += &[
            "--",
            B,
            "\r\nContent-Disposition: form-data; name=\"",
            k,
            "\"\r\n\r\n",
            v,
            "\r\n",
        ]
        .concat();
    }
    body += &[
        "--",
        B,
        "\r\nContent-Disposition: form-data; name=\"xml\"; filename=\"export.xml\"\r\nContent-Type: application/xml\r\n\r\n",
        xml,
        "\r\n--",
        B,
        "--\r\n",
    ]
    .concat();
    c.send(
        "POST",
        "/w/api.php?action=import&format=json&formatversion=2",
        Some(&format!("multipart/form-data; boundary={B}")),
        Some(body),
        &[],
    )
    .await
    .body
}

/// 0008 §9.4 (A56; 10 §6.4): an import writes only what its importer may edit or create.
/// A sysop outside `board` imports nothing onto a board page, a page protected above
/// them or a title reserved above them, each refused with the same reason, while the
/// rest of the file is imported; the census does not tell them the board page exists;
/// and a sysop on the board imports onto it.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_import_writes_only_what_its_importer_may() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("importrights").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    grant(&app, "Bob", "sysop").await;
    grant(&app, "Carol", "sysop").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Carol", "board").await;
    let t = enc(&alice.csrf().await);
    for (title, text) in [("Vault", "Vault+text."), ("Locked", "Locked+text.")] {
        let r = alice
            .api_post(&format!(
                "action=edit&title=Project:{title}&text={text}&token={t}"
            ))
            .await;
        assert!(r.get("error").is_none(), "{r}");
    }
    for (title, protections) in [
        ("Vault", "read%3Dboard"),
        ("Locked", "edit%3Downer"),
        ("Kept", "create%3Downer"),
    ] {
        let p = alice
            .api_post(&format!(
                "action=protect&title=Project:{title}&protections={protections}&token={t}"
            ))
            .await;
        assert!(p.get("error").is_none(), "{p}");
    }
    let page = |title: &str, at: &str, text: &str| {
        export_page(&format!("Project:{title}"), 4, at, "Someone", None, text)
    };
    let file = |pages: &[String]| export_of(pages);
    let later = "2030-01-01T00:00:00Z";
    let xml = file(&[
        page("Vault", later, "Planted."),
        page("Locked", later, "Planted."),
        page("Kept", later, "Planted."),
        page("Ghost", later, "Ghost text."),
    ]);
    let latest = "action=query&prop=revisions&rvprop=content&rvlimit=1&titles=Project:";
    let content = |v: &Value| v["query"]["pages"][0]["revisions"][0]["content"].clone();

    // The census names the page Bob may read, and not the one he may not.
    let bt = bob.csrf().await;
    let c = import_file(&mut bob, &bt, true, &xml).await;
    assert_eq!(c["census"]["existing"], json!(["Project:Locked"]), "{c}");
    let ct = carol.csrf().await;
    let c = import_file(&mut carol, &ct, true, &xml).await;
    assert_eq!(
        c["census"]["existing"],
        json!(["Project:Locked", "Project:Vault"]),
        "{c}"
    );

    // Bob's import writes the free title alone; the three refusals read alike.
    let r = import_file(&mut bob, &bt, false, &xml).await;
    let wrote = r["import"].as_array().expect("an import");
    assert_eq!(wrote.len(), 1, "{r}");
    assert!(
        wrote[0]["title"].as_str().unwrap().ends_with(":Ghost"),
        "{r}"
    );
    let rejects = r["job"]["rejects"].as_array().unwrap();
    assert_eq!(rejects.len(), 3, "{r}");
    for (reject, title) in rejects.iter().zip(["Vault", "Locked", "Kept"]) {
        assert_eq!(
            reject["reason"],
            format!("`Project:{title}`: you may not edit or create it"),
            "{r}"
        );
    }
    // 0008 A58: the job records them, so its own page says what the answer said.
    let id = r["job"]["id"].as_u64().expect("the job's ID");
    let page = bob.rest("GET", &format!("/jobs/{id}"), None).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert_eq!(page.body["counts"]["rejected"], 3, "{}", page.body);
    assert_eq!(
        page.body["rejects"].as_array().map(Vec::len),
        Some(3),
        "{}",
        page.body
    );
    assert_eq!(
        page.body["rejects"][0]["reason"], "`Project:Vault`: you may not edit or create it",
        "{}",
        page.body
    );
    let v = alice.api(&format!("{latest}Vault")).await;
    assert_eq!(content(&v), "Vault text.", "{v}");
    let v = alice.api(&format!("{latest}Locked")).await;
    assert_eq!(content(&v), "Locked text.", "{v}");
    let v = alice
        .api("action=query&prop=info&titles=Project:Kept")
        .await;
    assert_eq!(v["query"]["pages"][0]["missing"], true, "{v}");
    let v = alice.api(&format!("{latest}Ghost")).await;
    assert_eq!(content(&v), "Ghost text.", "{v}");

    // Carol, on the board, imports onto the board page; Locked is above her too.
    let r = import_file(&mut carol, &ct, false, &xml).await;
    assert!(
        r["import"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["title"].as_str().unwrap().ends_with(":Vault")),
        "{r}"
    );
    let v = alice.api(&format!("{latest}Vault")).await;
    assert_eq!(content(&v), "Planted.", "{v}");
    let v = alice.api(&format!("{latest}Locked")).await;
    assert_eq!(content(&v), "Locked text.", "{v}");
    let v = bob.api("action=query&prop=info&titles=Project:Vault").await;
    assert_eq!(v["query"]["pages"][0]["missing"], true, "{v}");
}

/// 0008 §9.4 (A63; 10 §6.4; 09 §9.5): an import asks of a page what an edit of it asks
/// beside `edit`: `editinterface` for a page of the Interface namespace, one that exists
/// and one that does not, and `editcontentmodel` where it would leave a page that exists
/// under another content model. Before, an importer with neither wrote both.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_import_asks_the_rights_an_edit_asks_beside_edit() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("importasks").await;
    grant(&app, "Alice", "sysop").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let at = alice.csrf().await;
    let t = enc(&at);

    // Every registered user may change a content model until the wiki takes it from them.
    let g = alice.rest("GET", "/group/user", None).await;
    let users: Vec<Value> = g.body["group"]["permissions"]
        .as_array()
        .unwrap_or_else(|| panic!("{}", g.body))
        .iter()
        .filter(|p| **p != json!("editcontentmodel"))
        .cloned()
        .collect();
    let group = async |alice: &mut Client, name: &str, permissions: Value| {
        let r = alice
            .rest(
                "PUT",
                &format!("/group/{name}"),
                Some(json!({"permissions": permissions, "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{name}: {}", r.body);
    };
    group(&mut alice, "user", json!(users)).await;
    group(&mut alice, "importers", json!(["import", "importupload"])).await;
    grant(&app, "Bob", "importers").await;
    let bt = bob.csrf().await;

    for (title, text, model) in [
        ("Interface:Sidebar", "Ours.", "text"),
        ("Project:Data", r#"{"a": 1}"#, "json"),
        ("Project:Plain", "Plain text.", "wikitext"),
    ] {
        let r = alice
            .api_post(&format!(
                "action=edit&title={}&text={}&contentmodel={model}&token={t}",
                enc(title),
                enc(text)
            ))
            .await;
        assert_eq!(r["edit"]["result"], "Success", "{title}: {r}");
    }
    let later = "2030-01-01T00:00:00Z";
    let page = |title: &str, ns: i32| export_page(title, ns, later, "Someone", None, "Planted.");
    let xml = export_of(&[
        page("MediaWiki:Sidebar", 8),
        page("MediaWiki:Tagline", 8),
        page("Project:Data", 4),
        page("Project:Plain", 4),
        page("Project:Free", 4),
    ]);
    let shown = async |c: &mut Client, title: &str| {
        let r = c
            .api(&format!(
                "action=query&prop=revisions&rvprop=content|contentmodel&rvslots=main&titles={}",
                enc(title)
            ))
            .await;
        let slot = &r["query"]["pages"][0]["revisions"][0]["slots"]["main"];
        (
            slot["contentmodel"].as_str().map(str::to_string),
            slot["content"].as_str().map(str::to_string),
        )
    };
    let is = |model: &str, text: &str| (Some(model.to_string()), Some(text.to_string()));
    let data = shown(&mut alice, "Project:Data").await;
    assert_eq!(data.0.as_deref(), Some("json"));

    let r = import_file(&mut bob, &bt, false, &xml).await;
    let reasons: Vec<&str> = r["job"]["rejects"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .iter()
        .map(|x| x["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        [
            "`MediaWiki:Sidebar`: you may not edit or create it",
            "`MediaWiki:Tagline`: you may not edit or create it",
            "`Data` (ns 4): you may not change its content model",
        ],
        "{r}"
    );
    assert_eq!(
        shown(&mut alice, "Interface:Sidebar").await,
        is("text", "Ours.")
    );
    assert_eq!(shown(&mut alice, "Interface:Tagline").await, (None, None));
    assert_eq!(shown(&mut alice, "Project:Data").await, data);
    for title in ["Project:Plain", "Project:Free"] {
        assert_eq!(
            shown(&mut alice, title).await,
            is("wikitext", "Planted."),
            "{title}"
        );
    }

    // Given the rights, the same person imports the rest of the file.
    group(
        &mut alice,
        "importers",
        json!([
            "import",
            "importupload",
            "editinterface",
            "editcontentmodel"
        ]),
    )
    .await;
    let r = import_file(&mut bob, &bt, false, &xml).await;
    assert_eq!(r["job"]["counts"]["rejected"], 0, "{r}");
    for title in ["Interface:Sidebar", "Interface:Tagline"] {
        assert_eq!(
            shown(&mut alice, title).await,
            is("text", "Planted."),
            "{title}"
        );
    }
    assert_eq!(
        shown(&mut alice, "Project:Data").await,
        is("wikitext", "Planted.")
    );
}

/// 0117 §1, §4, §5 (09 §6.7): the rows a rollback undid are tagged `mw-reverted` in the
/// views, `markbot` makes them bot edits with the rollback, and only the latest revision
/// of a page is `top`.
#[tokio::test(flavor = "multi_thread")]
async fn rollback_marks_what_it_undid() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("reverted").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    grant(&app, "Alice", "bot").await;
    let token = enc(&alice.csrf().await);
    let bobs = enc(&bob.csrf().await);
    alice
        .api_post(&format!(
            "action=edit&title=Project:Mark&text=One.&token={token}"
        ))
        .await;
    for text in ["Two.", "Three."] {
        bob.api_post(&format!(
            "action=edit&title=Project:Mark&text={text}&token={bobs}"
        ))
        .await;
    }
    let contribs = "action=query&list=usercontribs&ucuser=Bob&ucprop=ids%7Cflags%7Ctags&uclimit=10";
    let before = bob.api(contribs).await;
    let rows = before["query"]["usercontribs"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{before}");
    // Newest first: only the latest revision is `top`, and nothing is reverted yet.
    assert_eq!(rows[0]["top"], true, "{before}");
    assert_eq!(rows[1]["top"], false, "{before}");
    assert!(!before.to_string().contains("mw-reverted"), "{before}");

    let tokens = alice.api("action=query&meta=tokens&type=rollback").await;
    let rollback = enc(tokens["query"]["tokens"]["rollbacktoken"].as_str().unwrap());
    let done = alice
        .api_post(&format!(
            "action=rollback&title=Project:Mark&user=Bob&markbot=1&token={rollback}"
        ))
        .await;
    assert!(done.get("error").is_none(), "{done}");

    let after = bob.api(contribs).await;
    let rows = after["query"]["usercontribs"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{after}");
    for row in rows {
        assert!(
            row["tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|x| x == "mw-reverted")),
            "{after}"
        );
        assert_eq!(row["top"], false, "{after}");
    }
    // The rollback is not reverted itself, and Alice's first revision is untouched.
    let history = alice
        .api("action=query&prop=revisions&titles=Project:Mark&rvprop=user%7Ctags&rvlimit=10")
        .await;
    let revisions = history["query"]["pages"][0]["revisions"]
        .as_array()
        .unwrap();
    assert_eq!(revisions.len(), 4, "{history}");
    for revision in revisions.iter().filter(|r| r["user"] == "Alice") {
        assert!(
            !revision["tags"].to_string().contains("mw-reverted"),
            "{history}"
        );
    }
    // 0117 §2: a thread has no rollback.
    let csrf = alice.csrf().await;
    let made = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": 1}, "subject": "Talk", "text": "Hi",
                "token": csrf}),
            ),
        )
        .await;
    let thread = made.body["thread"].as_u64().expect("a thread");
    let refused = alice
        .api_post(&format!(
            "action=rollback&pageid={thread}&user=Alice&token={rollback}"
        ))
        .await;
    assert_eq!(refused["error"]["code"], "ts-rollback-thread", "{refused}");

    // `markbot`: the rollback and the edits it undid leave the default recent changes.
    let shown = alice
        .api("action=query&list=recentchanges&rcshow=!bot&rcprop=title%7Cuser&rclimit=50")
        .await;
    let rows = shown["query"]["recentchanges"].as_array().unwrap();
    assert!(
        !rows
            .iter()
            .any(|row| row["title"] == "Library Base:Mark" && row["user"] == "Bob"),
        "{shown}"
    );
    let tagged = alice
        .api("action=query&list=recentchanges&rctag=mw-reverted&rcprop=title%7Cuser&rclimit=50")
        .await;
    assert_eq!(
        tagged["query"]["recentchanges"].as_array().unwrap().len(),
        2,
        "{tagged}"
    );
}

/// 0047 §9 (03 §4.10): `siprop=statistics` counts what an anonymous reader can see, from
/// `view.site_stats`, and keeps the row until it is old enough to count again.
#[tokio::test(flavor = "multi_thread")]
async fn site_statistics_count_what_is_public() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("statistics").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let t = enc(&alice.csrf().await);
    let bt = enc(&bob.csrf().await);
    // A main-namespace page with a link, one without, a redirect, a project page, a
    // deleted page, and an item.
    for (title, text) in [
        ("Linked", "See [[Plain]]."),
        ("Plain", "No links."),
        ("Pointer", "#REDIRECT [[Linked]]"),
        ("Project:Notes", "See [[Linked]]."),
        ("Gone", "See [[Linked]]."),
    ] {
        let e = alice
            .api_post(&format!(
                "action=edit&title={}&text={}&token={t}",
                enc(title),
                enc(text)
            ))
            .await;
        assert_eq!(e["edit"]["result"], "Success", "{e}");
    }
    let e = bob
        .api_post(&format!(
            "action=edit&title=Plain&text=Still+none.&token={bt}"
        ))
        .await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");
    let gone = alice
        .api_post(&format!("action=delete&title=Gone&token={t}"))
        .await;
    assert!(gone.get("error").is_none(), "{gone}");
    let data = enc(r#"{"labels":{"en":{"language":"en","value":"Thing"}}}"#);
    let e = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={data}&token={t}"
        ))
        .await;
    assert_eq!(e["success"], 1, "{e}");

    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let v = anon
        .api("action=query&meta=siteinfo&siprop=statistics")
        .await;
    let stats = &v["query"]["statistics"];
    // Linked, Plain, Pointer, Project:Notes and the item's page; Gone is deleted.
    assert_eq!(stats["pages"], 5, "{v}");
    // Linked (a link, no redirect) and the item.
    assert_eq!(stats["articles"], 2, "{v}");
    assert_eq!(stats["ts-entities"], 1, "{v}");
    // Five edits to pages that stand, and the item's creation; the deleted page's
    // edit is not counted.
    assert_eq!(stats["edits"], 6, "{v}");
    assert_eq!(stats["users"], 2, "{v}");
    assert_eq!(stats["activeusers"], 2, "{v}");
    assert_eq!(stats["admins"], 1, "{v}");
    assert_eq!(stats["images"], 0, "{v}");
    assert_eq!(stats["jobs"], 0, "{v}");

    // The row is kept until it is old enough: a new page shows after the next count.
    alice
        .api_post(&format!("action=edit&title=Later&text=x&token={t}"))
        .await;
    let v = anon
        .api("action=query&meta=siteinfo&siprop=statistics")
        .await;
    assert_eq!(v["query"]["statistics"]["pages"], 5, "{v}");
    let again =
        triplespace_projections::site_stats::read(app.pool(), TENANT, std::time::Duration::ZERO)
            .await
            .expect("the count");
    assert_eq!(again.pages, 6);
}

/// One Action API request from an address.
async fn api_from(client: &mut Client, peer: &str, method: &str, form: &str) -> Value {
    let from = [(header::HeaderName::from_static("x-test-peer"), peer)];
    let r = if method == "GET" {
        client
            .send(
                "GET",
                &format!("/w/api.php?{form}&format=json&formatversion=2"),
                None,
                None,
                &from,
            )
            .await
    } else {
        client
            .send(
                "POST",
                "/w/api.php",
                Some("application/x-www-form-urlencoded"),
                Some(format!("{form}&format=json&formatversion=2")),
                &from,
            )
            .await
    };
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body
}

/// 09 §3.5 (0016 §3, A49): a block with `autoblock` blocks, for a while, each address
/// the blocked account then writes from: for anonymous callers and other accounts, not
/// for a holder of `ipblock-exempt`. The address is never listed, the autoblock ends
/// with the block, and one can be lifted by its ID.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)] // one story, told in order
async fn autoblocks() {
    const HOME: &str = "203.0.113.9";
    const CAFE: &str = "198.51.100.7";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, _app, mut alice) = instance("autoblock").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let t = enc(&alice.csrf().await);
    let bt = enc(&bob.csrf().await);
    let ct = enc(&carol.csrf().await);
    let automatic = |v: &Value| -> Vec<Value> {
        v["query"]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["automatic"] == true)
            .cloned()
            .collect()
    };

    let b = alice
        .api_post(&format!(
            "action=block&user=Bob&reason=Spam&autoblock=1&nocreate=1&token={t}"
        ))
        .await;
    assert_eq!(b["block"]["autoblock"], true, "{b}");
    assert!(b.get("warnings").is_none(), "{b}");
    let l = alice.api("action=query&list=blocks").await;
    assert_eq!(l["query"]["blocks"][0]["autoblock"], true, "{l}");
    assert!(automatic(&l).is_empty(), "{l}");

    // Reading from an address notes nothing; a write does, though the block refuses it.
    api_from(&mut bob, CAFE, "GET", "action=query&meta=userinfo").await;
    assert!(automatic(&alice.api("action=query&list=blocks").await).is_empty());
    let e = api_from(
        &mut bob,
        CAFE,
        "POST",
        &format!("action=edit&title=Project:Spam&text=Buy.&token={bt}"),
    )
    .await;
    assert_eq!(e["error"]["code"], "blocked", "{e}");

    // The list shows it without its address; who it follows is for holders of `block`.
    let l = alice.api("action=query&list=blocks").await;
    let auto = automatic(&l);
    assert_eq!(auto.len(), 1, "{l}");
    assert_eq!(auto[0]["ts-parent"], "Bob", "{l}");
    assert!(!l.to_string().contains(CAFE), "{l}");
    let id = auto[0]["id"].as_i64().unwrap();
    let l = carol.api("action=query&list=blocks").await;
    assert_eq!(automatic(&l).len(), 1, "{l}");
    assert!(automatic(&l)[0].get("ts-parent").is_none(), "{l}");

    // Another account at that address is refused, and told why; elsewhere it is not.
    let edit = format!("action=edit&title=Project:Notes&text=Hello.&token={ct}");
    let e = api_from(&mut carol, CAFE, "POST", &edit).await;
    assert_eq!(e["error"]["code"], "autoblocked", "{e}");
    let u = api_from(
        &mut carol,
        CAFE,
        "GET",
        "action=query&meta=userinfo&uiprop=blockinfo|rights",
    )
    .await;
    assert_eq!(u["query"]["userinfo"]["blockautomatic"], true, "{u}");
    assert_eq!(u["query"]["userinfo"]["blockid"], id, "{u}");
    let rights = |v: &Value| -> Vec<String> {
        v["query"]["userinfo"]["rights"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap().to_string())
            .collect()
    };
    assert!(!rights(&u).contains(&"edit".to_string()), "{u}");
    assert!(rights(&u).contains(&"read".to_string()), "{u}");
    let e = api_from(&mut carol, HOME, "POST", &edit).await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");

    // An anonymous caller there may not create an account, as the block says.
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let rights_q = "action=query&meta=userinfo&uiprop=rights";
    let there = api_from(&mut anon, CAFE, "GET", rights_q).await;
    let here = api_from(&mut anon, HOME, "GET", rights_q).await;
    assert!(
        rights(&here).contains(&"createaccount".to_string()),
        "{here}"
    );
    assert!(
        !rights(&there).contains(&"createaccount".to_string()),
        "{there}"
    );

    // An administrator is exempt.
    let e = api_from(
        &mut alice,
        CAFE,
        "POST",
        &format!("action=edit&title=Project:Admin&text=Fine.&token={t}"),
    )
    .await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");

    // Lifting the one autoblock frees the address until the account writes again.
    let u = alice
        .api_post(&format!("action=unblock&user=%23{id}&token={t}"))
        .await;
    assert_eq!(u["unblock"]["automatic"], true, "{u}");
    let u = alice
        .api_post(&format!("action=unblock&user=%23{id}&token={t}"))
        .await;
    assert_eq!(u["error"]["code"], "cantunblock", "{u}");
    let e = api_from(&mut carol, CAFE, "POST", &edit.replace("Hello.", "Again.")).await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");
    api_from(
        &mut bob,
        CAFE,
        "POST",
        &format!("action=edit&title=Project:Spam&text=Buy.&token={bt}"),
    )
    .await;
    let e = api_from(&mut carol, CAFE, "POST", &edit.replace("Hello.", "Third.")).await;
    assert_eq!(e["error"]["code"], "autoblocked", "{e}");

    // Unblocking the account ends its autoblocks with it.
    let u = alice
        .api_post(&format!("action=unblock&user=Bob&token={t}"))
        .await;
    assert!(u.get("error").is_none(), "{u}");
    let e = api_from(&mut carol, CAFE, "POST", &edit.replace("Hello.", "Third.")).await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");
    assert!(automatic(&alice.api("action=query&list=blocks").await).is_empty());

    // A block without the flag blocks no address.
    alice
        .api_post(&format!("action=block&user=Bob&reason=Spam&token={t}"))
        .await;
    api_from(
        &mut bob,
        CAFE,
        "POST",
        &format!("action=edit&title=Project:Spam&text=Buy.&token={bt}"),
    )
    .await;
    let e = api_from(&mut carol, CAFE, "POST", &edit.replace("Hello.", "Fourth.")).await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");
}

/// 09 §3.5 (0016 §3, A50): a block set by hand on an address or a range applies to
/// anonymous requests from it and to nobody logged in; it is kept out of the log, listed
/// with its address only for holders of `block`, and lifted by address or by ID.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)] // one story, told in order
async fn ip_blocks() {
    const HOME: &str = "203.0.113.9";
    const CAFE: &str = "198.51.100.7";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, _app, mut alice) = instance("ipblock").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let t = enc(&alice.csrf().await);
    let ct = enc(&carol.csrf().await);
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let rights = |v: &Value| -> Vec<String> {
        v["query"]["userinfo"]["rights"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap().to_string())
            .collect()
    };
    let info = "action=query&meta=userinfo&uiprop=rights|blockinfo";
    let before = rights(&api_from(&mut anon, CAFE, "GET", info).await);
    assert!(before.contains(&"createaccount".to_string()), "{before:?}");
    let events = alice.api("action=query&list=logevents&letype=block").await;

    // A range wider than a /16 is refused; a /24 is set, once.
    let b = alice
        .api_post(&format!("action=block&user=10.0.0.0/8&token={t}"))
        .await;
    assert_eq!(b["error"]["code"], "rangeblock-toolarge", "{b}");
    let block = format!(
        "action=block&user=198.51.100.0/24&reason=Spam+range&expiry=1+day&nocreate=1&anononly=1&token={t}"
    );
    let b = alice.api_post(&block).await;
    assert_eq!(b["block"]["user"], "198.51.100.0/24", "{b}");
    assert_eq!(b["block"]["anononly"], true, "{b}");
    assert_eq!(b["block"]["nocreate"], true, "{b}");
    let id = b["block"]["id"].as_i64().unwrap();
    let again = alice.api_post(&block).await;
    assert_eq!(again["error"]["code"], "alreadyblocked", "{again}");
    let again = alice.api_post(&format!("{block}&reblock=1")).await;
    assert_eq!(again["block"]["id"].as_i64(), Some(id), "{again}");
    // Nothing of it is in the log.
    assert_eq!(
        alice.api("action=query&list=logevents&letype=block").await,
        events
    );

    // An anonymous caller in the range loses what the block removes, and is told why.
    let there = api_from(&mut anon, CAFE, "GET", info).await;
    let now = rights(&there);
    for p in ["edit", "createpage", "createaccount"] {
        assert!(!now.contains(&p.to_string()), "{p}: {there}");
    }
    assert!(now.contains(&"read".to_string()), "{there}");
    let u = &there["query"]["userinfo"];
    assert_eq!(u["blockid"].as_i64(), Some(id), "{there}");
    assert_eq!(u["blockreason"], "Spam range", "{there}");
    assert_eq!(u["blockanononly"], true, "{there}");
    assert!(u.get("blockautomatic").is_none(), "{there}");
    // 03 §10.1; 0056 §7: that answer is the caller's own, so no shared cache may keep it,
    // or a proxy would serve one address's block and its reason to every anonymous reader.
    for at in [CAFE, HOME] {
        let r = anon
            .send(
                "GET",
                &format!("/w/api.php?{info}&format=json&formatversion=2"),
                None,
                None,
                &[(header::HeaderName::from_static("x-test-peer"), at)],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(
            r.headers[header::CACHE_CONTROL],
            "private, no-cache",
            "{at}: {}",
            r.body
        );
    }
    let e = api_from(
        &mut anon,
        CAFE,
        "POST",
        "action=edit&title=Project:Spam&text=Buy.&token=%2B%5C",
    )
    .await;
    assert_eq!(e["error"]["code"], "blocked", "{e}");
    // Outside the range nothing changed, and an account inside it is not touched.
    assert_eq!(
        rights(&api_from(&mut anon, HOME, "GET", info).await),
        before
    );
    let e = api_from(
        &mut carol,
        CAFE,
        "POST",
        &format!("action=edit&title=Project:Notes&text=Hello.&token={ct}"),
    )
    .await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");

    // The list tells the address to those who may block, and to nobody else.
    let l = alice.api("action=query&list=blocks").await;
    let row = &l["query"]["blocks"][0];
    assert_eq!(row["user"], "198.51.100.0/24", "{l}");
    assert_eq!(row["by"], "Alice", "{l}");
    assert_eq!(row["reason"], "Spam range", "{l}");
    assert_eq!(row["anononly"], true, "{l}");
    let l = carol.api("action=query&list=blocks").await;
    assert_eq!(l["query"]["blocks"][0]["ts-address-withheld"], true, "{l}");
    assert!(!l.to_string().contains("198.51.100"), "{l}");

    // `bkip` gives the blocks that hold an address, and an address among `bkusers`
    // the block on exactly it: to those who may block, since either tells an address.
    let l = alice
        .api("action=query&list=blocks&bkip=198.51.100.7")
        .await;
    assert_eq!(l["query"]["blocks"][0]["id"].as_i64(), Some(id), "{l}");
    let l = alice.api("action=query&list=blocks&bkip=203.0.113.9").await;
    assert_eq!(l["query"]["blocks"], json!([]), "{l}");
    let l = alice
        .api("action=query&list=blocks&bkusers=198.51.100.0/24")
        .await;
    assert_eq!(l["query"]["blocks"][0]["id"].as_i64(), Some(id), "{l}");
    let l = alice
        .api("action=query&list=blocks&bkusers=198.51.100.7")
        .await;
    assert_eq!(l["query"]["blocks"], json!([]), "{l}");
    let l = carol
        .api("action=query&list=blocks&bkip=198.51.100.7")
        .await;
    assert_eq!(l["error"]["code"], "permissiondenied", "{l}");
    let l = alice
        .api("action=query&list=blocks&bkip=198.51.100.7&bkusers=Carol")
        .await;
    assert_eq!(l["error"]["code"], "invalidparammix", "{l}");

    // Without `anononly` the block also holds for an account in the range, but not
    // for a holder of `ipblock-exempt`, which an administrator is.
    let hard = block.replace("&anononly=1", "&reblock=1");
    let b = alice.api_post(&hard).await;
    assert!(b["block"].get("anononly").is_none(), "{b}");
    let e = api_from(
        &mut carol,
        CAFE,
        "POST",
        &format!("action=edit&title=Project:Notes&text=Again.&token={ct}"),
    )
    .await;
    assert_eq!(e["error"]["code"], "blocked", "{e}");
    let there = api_from(&mut carol, CAFE, "GET", info).await;
    assert_eq!(there["query"]["userinfo"]["blockid"].as_i64(), Some(id));
    assert!(there["query"]["userinfo"].get("blockanononly").is_none());
    let e = api_from(
        &mut carol,
        HOME,
        "POST",
        &format!("action=edit&title=Project:Notes&text=Home.&token={ct}"),
    )
    .await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");
    let e = api_from(
        &mut alice,
        CAFE,
        "POST",
        &format!("action=edit&title=Project:Notes&text=Admin.&token={t}"),
    )
    .await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");

    // One address, lifted by naming it; the range, by its ID.
    let b = alice
        .api_post(&format!("action=block&user=198.51.100.7&token={t}"))
        .await;
    assert_eq!(b["block"]["user"], "198.51.100.7", "{b}");
    let u = alice
        .api_post(&format!("action=unblock&user=198.51.100.7&token={t}"))
        .await;
    assert_eq!(u["unblock"]["user"], "198.51.100.7", "{u}");
    let u = alice
        .api_post(&format!("action=unblock&user=198.51.100.7&token={t}"))
        .await;
    assert_eq!(u["error"]["code"], "cantunblock", "{u}");
    let u = alice
        .api_post(&format!("action=unblock&user=%23{id}&token={t}"))
        .await;
    assert_eq!(u["unblock"]["id"].as_i64(), Some(id), "{u}");
    assert_eq!(
        rights(&api_from(&mut anon, CAFE, "GET", info).await),
        before
    );
    assert_eq!(
        alice.api("action=query&list=blocks").await["query"]["blocks"],
        json!([])
    );

    // An account's own block is reported to it, in MediaWiki's fields (09 §3.3).
    let b = alice
        .api_post(&format!(
            "action=block&user=Carol&reason=Edit+warring&expiry=1+day&nocreate=1&token={t}"
        ))
        .await;
    let logid = b["block"]["id"].as_i64().unwrap();
    let mine = carol.api(info).await;
    let u = &mine["query"]["userinfo"];
    assert_eq!(u["blockid"].as_i64(), Some(logid), "{mine}");
    assert_eq!(u["blockedby"], "Alice", "{mine}");
    assert_eq!(u["blockreason"], "Edit warring", "{mine}");
    assert_eq!(u["blocknocreate"], true, "{mine}");
    assert!(u["blockedtimestamp"].is_string(), "{mine}");
    assert!(u["blockexpiry"].as_str().unwrap().ends_with('Z'), "{mine}");
    assert!(
        alice.api(info).await["query"]["userinfo"]
            .get("blockid")
            .is_none()
    );
    alice
        .api_post(&format!("action=unblock&user=Carol&token={t}"))
        .await;
}

/// 09 §3.5 (0028 §4; 0016 A51): a farm-wide block on an address or range is set at the
/// farm base by a holder of `block` there, removes `edit`, `createpage` and
/// `createaccount` on every tenant, and is listed with its address for those who may
/// block.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)] // one scenario, in order
async fn farm_wide_ip_blocks() {
    const HOME: &str = "203.0.113.9";
    const CAFE: &str = "198.51.100.7";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, _app, mut alice) = instance("farmipblock").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let t = enc(&alice.csrf().await);
    let ct = enc(&carol.csrf().await);
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let info = "action=query&meta=userinfo&uiprop=rights|blockinfo";
    let holds = |v: &Value, p: &str| {
        v["query"]["userinfo"]["rights"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == p)
    };

    // Only an address, only by those who may block.
    let b = carol
        .api_post(&format!(
            "action=globalblock&target=198.51.100.0/24&token={ct}"
        ))
        .await;
    assert_eq!(b["error"]["code"], "permissiondenied", "{b}");
    let b = alice
        .api_post(&format!("action=globalblock&target=Carol&token={t}"))
        .await;
    assert_eq!(b["error"]["code"], "ts-globalblock-address-only", "{b}");
    let block = format!(
        "action=globalblock&target=198.51.100.0/24&reason=Open+proxy&expiry=1+week&anononly=1&token={t}"
    );
    let b = alice.api_post(&block).await;
    assert_eq!(b["globalblock"]["user"], "198.51.100.0/24", "{b}");
    let id = b["globalblock"]["id"].as_i64().unwrap();
    let again = alice.api_post(&block).await;
    assert_eq!(
        again["error"]["code"], "globalblocking-block-alreadyblocked",
        "{again}"
    );

    // An anonymous request from the range may no longer edit or create an account.
    let there = api_from(&mut anon, CAFE, "GET", info).await;
    for p in ["edit", "createpage", "createaccount"] {
        assert!(!holds(&there, p), "{p}: {there}");
    }
    assert!(holds(&there, "read"), "{there}");
    let u = &there["query"]["userinfo"];
    assert_eq!(u["blockid"].as_i64(), Some(id), "{there}");
    assert_eq!(u["blockreason"], "Open proxy", "{there}");
    assert_eq!(u["ts-blockglobal"], true, "{there}");
    assert!(holds(
        &api_from(&mut anon, HOME, "GET", info).await,
        "createaccount"
    ));
    // It is not among the tenant's own blocks.
    let l = alice.api("action=query&list=blocks").await;
    assert_eq!(l["query"]["blocks"], json!([]), "{l}");

    // `anononly` leaves an account alone; `modify` without it does not.
    assert!(holds(
        &api_from(&mut carol, CAFE, "GET", info).await,
        "edit"
    ));
    let b = alice
        .api_post(&block.replace("&anononly=1", "&modify=1"))
        .await;
    assert_eq!(b["globalblock"]["id"].as_i64(), Some(id), "{b}");
    let e = api_from(
        &mut carol,
        CAFE,
        "POST",
        &format!("action=edit&title=Project:Notes&text=Hello.&token={ct}"),
    )
    .await;
    assert_eq!(e["error"]["code"], "blocked", "{e}");

    // The list tells the address to those who may block.
    let l = alice.api("action=query&list=globalblocks").await;
    let row = &l["query"]["globalblocks"][0];
    assert_eq!(row["address"], "198.51.100.0/24", "{l}");
    assert_eq!(row["by"], "Alice", "{l}");
    assert_eq!(row["reason"], "Open proxy", "{l}");
    let l = carol.api("action=query&list=globalblocks").await;
    assert_eq!(
        l["query"]["globalblocks"][0]["ts-address-withheld"], true,
        "{l}"
    );
    assert!(!l.to_string().contains("198.51.100"), "{l}");
    let l = alice
        .api("action=query&list=globalblocks&bgip=198.51.100.7")
        .await;
    assert_eq!(
        l["query"]["globalblocks"][0]["id"].as_i64(),
        Some(id),
        "{l}"
    );
    let l = alice
        .api("action=query&list=globalblocks&bgip=203.0.113.9")
        .await;
    assert_eq!(l["query"]["globalblocks"], json!([]), "{l}");

    // Lifted, it is gone everywhere.
    let u = alice
        .api_post(&format!(
            "action=globalblock&target=198.51.100.0/24&unblock=1&token={t}"
        ))
        .await;
    assert_eq!(u["globalblock"]["unblocked"], "", "{u}");
    let u = alice
        .api_post(&format!(
            "action=globalblock&target=198.51.100.0/24&unblock=1&token={t}"
        ))
        .await;
    assert_eq!(u["error"]["code"], "globalblocking-notblocked", "{u}");
    assert!(holds(
        &api_from(&mut anon, CAFE, "GET", info).await,
        "createaccount"
    ));
}

/// Hiding bumps the `generation` of what it hides, so no cache key for the old public
/// form stays reachable (0014 §5 step 1; 03 §9.4, §9.6): a page's read ACL, set and
/// retired; an entity's; a record's hidden parts, which bump the record's page; a set's
/// restriction, every member, and a set's members coming and going, only those touched.
/// A protection hides nothing and bumps nothing. An account's hide bumps nothing either,
/// and queues its tenant's tag (0014 A50).
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn hiding_bumps_the_generation() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("generation").await;
    grant(&app, "Alice", "board").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    let mut ids = std::collections::HashMap::new();
    for title in ["Hidden", "Revised", "Member", "Joiner"] {
        let e = alice
            .api_post(&format!(
                "action=edit&title=Project:{title}&text=Text.&token={t}"
            ))
            .await;
        ids.insert(title, e["edit"]["pageid"].as_u64().unwrap());
    }
    let item = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Secret"}}}"#)
        ))
        .await;
    let q = item["entity"]["id"].as_str().expect("an item").to_string();

    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let page_gen = |page: u64| {
        let db = &db;
        async move {
            db.query_one(
                "SELECT generation FROM view.page WHERE tenant = $1 AND page_id = $2",
                &[&TENANT, &i64::try_from(page).unwrap()],
            )
            .await
            .unwrap()
            .get::<_, i32>(0)
        }
    };
    let entity_gen = |id: String| {
        let db = &db;
        async move {
            db.query_one(
                "SELECT generation FROM view.entity WHERE tenant = $1 AND id = $2",
                &[&TENANT, &id],
            )
            .await
            .unwrap()
            .get::<_, i32>(0)
        }
    };
    let tagged = |tag: String| {
        let db = &db;
        async move {
            db.query_one(
                "SELECT count(*) FROM ops.purge WHERE tenant = $1 AND tag = $2",
                &[&TENANT, &tag],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
        }
    };
    let hidden = ids["Hidden"];
    assert_eq!(page_gen(hidden).await, 0);
    assert_eq!(entity_gen(q.clone()).await, 0);

    // A protection hides nothing.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{hidden}"),
            Some(json!({"restrictions": {"edit": {"group": "sysop"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(page_gen(hidden).await, 0, "a protection bumps nothing");

    // A page's read ACL, set and then retired: one bump each.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{hidden}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(page_gen(hidden).await, 1);
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/page/{hidden}"),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(page_gen(hidden).await, 2);
    assert_eq!(
        entity_gen(q.clone()).await,
        0,
        "another target is untouched"
    );

    // An entity's read ACL.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/entity/{q}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(entity_gen(q.clone()).await, 1);
    assert_eq!(page_gen(hidden).await, 2);

    // A record's hidden parts bump its page, and queue the page's tag beside the record's.
    let revised = ids["Revised"];
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Revised&text=Libel.&token={t}"
        ))
        .await;
    let libel = e["edit"]["newrevid"].as_u64().unwrap();
    let h = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={libel}&hide=content&reason=Libel&token={t}"
        ))
        .await;
    assert_eq!(h["revisiondelete"]["items"][0]["texthidden"], true, "{h}");
    assert_eq!(page_gen(revised).await, 1);
    let queued = alice.rest("GET", "/purges", None).await;
    let tags: Vec<&str> = queued.body["purges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["reason"] == "acl")
        .filter_map(|p| p["tag"].as_str())
        .collect();
    assert!(
        tags.contains(&format!("page:{revised}").as_str()),
        "{tags:?}"
    );
    assert!(tags.iter().any(|t| t.starts_with("record:")), "{tags:?}");

    // A set: its restriction bumps and tags every member; a member joining or leaving bumps
    // and tags that member alone, so that a page joining a large set does not purge every
    // page in it (03 §9.6: a set's purges are exact).
    let (member, joiner) = (ids["Member"], ids["Joiner"]);
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(json!({
                "name": "Papers",
                "restrictions": {"read": {"group": "board"}},
                "members": [{"kind": "page", "id": member}],
                "token": at,
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let set = r.body["id"].as_u64().expect("a set ID");
    let m = page_gen(member).await;
    assert!(m >= 1, "the set's restriction bumps its member");
    let member_tags = tagged(format!("page:{member}")).await;
    assert!(member_tags >= 1, "the set's restriction tags its member");
    let r = alice
        .rest(
            "POST",
            &format!("/acl/set/{set}/members"),
            Some(json!({"kind": "page", "id": joiner, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(page_gen(joiner).await, 1, "the joiner is bumped");
    assert_eq!(page_gen(member).await, m, "the member already there is not");
    let joiner_tags = tagged(format!("page:{joiner}")).await;
    assert!(joiner_tags >= 1, "the joiner is tagged");
    assert_eq!(
        tagged(format!("page:{member}")).await,
        member_tags,
        "the member already there is not tagged"
    );
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/set/{set}/members/page/{joiner}"),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(page_gen(joiner).await, 2, "leaving bumps it again");
    assert_eq!(page_gen(member).await, m);
    assert!(
        tagged(format!("page:{joiner}")).await > joiner_tags,
        "leaving tags it again"
    );
    assert_eq!(tagged(format!("page:{member}")).await, member_tags);
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/set/{set}"),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        page_gen(member).await > m,
        "retiring the set bumps its member"
    );
    assert_eq!(page_gen(joiner).await, 2, "a former member is untouched");

    // An account's hide (03 §9.6; 0014 A50): no entity or page is the account, so nothing
    // is bumped, and the answers that show it (a history, a thread, a diff, its own pages)
    // carry their subjects' tags and the tenant's, never the account's. So the hide
    // queues the tenant's tag beside the account's, and showing the account again does
    // too: a proxy drops its copies with the name, and then those without it.
    let _mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    let key: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Mallory'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let tenant_tag = format!("tenant:{TENANT}");
    let before = tagged(tenant_tag.clone()).await;
    let pages = (page_gen(hidden).await, page_gen(revised).await);
    let r = alice
        .api_post(&format!("action=block&user=Mallory&hidename=1&token={t}"))
        .await;
    assert_eq!(r["block"]["hidename"], true, "{r}");
    assert_eq!(tagged(format!("actor:{key}")).await, 1);
    assert_eq!(
        tagged(tenant_tag.clone()).await,
        before + 1,
        "hiding an account queues its tenant's tag"
    );
    // Alice is not in the suppression group, so the name no longer leads her to the
    // account (09 §6.3); its key does.
    let r = alice
        .api_post(&format!(
            "action=block&user={}&reblock=1&token={t}",
            enc(&key)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    assert_eq!(tagged(format!("actor:{key}")).await, 2);
    assert_eq!(
        tagged(tenant_tag).await,
        before + 2,
        "and so does showing it again"
    );
    assert_eq!(
        (page_gen(hidden).await, page_gen(revised).await),
        pages,
        "an account's hide bumps nothing"
    );
}

/// L0 holds ACLs and sets under the tenant's L0 epoch (03 §12.2; 0014 A39), which every
/// ACL record moves on: a change made through one process is seen by another on its next
/// read, with no wait. Two apps over one database stand for the two processes; the second
/// has read the entities first, so its L0 holds their chains, sets and the anonymous
/// "nothing hidden", and its listener is not running, so nothing but the epoch tells it.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn another_process_sees_an_acl_at_once() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("l0epoch").await;
    grant(&app, "Alice", "board").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    let mut ids = Vec::new();
    for label in ["Ledger", "Minutes"] {
        let data = enc(&format!(
            r#"{{"labels":{{"en":{{"language":"en","value":"{label}"}}}}}}"#
        ));
        let r = alice
            .api_post(&format!(
                "action=wbeditentity&new=item&data={data}&token={t}"
            ))
            .await;
        ids.push(r["entity"]["id"].as_str().expect("an item").to_string());
    }
    let (ledger, minutes) = (ids[0].clone(), ids[1].clone());

    // The other process.
    let other = App::new(
        triplespace_db::scratch::pools(&database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let mut anon = Client {
        router: router_with(other.clone(), triplespace_api_rest::routes()),
        cookie: None,
    };
    let get = |id: &str| format!("action=wbgetentities&ids={id}");
    let search = |label: &str| format!("action=wbsearchentities&search={label}&language=en");
    let readable = |reply: &Value, id: &str| reply["entities"][id].get("missing").is_none();
    for _ in 0..2 {
        for id in [&ledger, &minutes] {
            let e = anon.api(&get(id)).await;
            assert!(readable(&e, id), "{e}");
            let b = anon.rest("GET", &format!("/entity/{id}/page"), None).await;
            assert_eq!(b.status, StatusCode::OK, "{}", b.body);
        }
        let s = anon.api(&search("Ledger")).await;
        assert_eq!(s["search"][0]["id"], ledger.as_str(), "{s}");
    }
    other.l0().settle().await;
    let held = other.l0().counts();
    assert!(held["acls"] > 0, "the chains are held: {held:?}");
    assert!(held["sets"] > 0, "the sets are held: {held:?}");
    assert!(held["nothing_hidden"] > 0, "{held:?}");

    // Confidential, through this process: the other sees it at once.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/entity/{ledger}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let e = anon.api(&get(&ledger)).await;
    assert!(!readable(&e, &ledger), "{e}");
    let b = anon
        .rest("GET", &format!("/entity/{ledger}/page"), None)
        .await;
    assert_eq!(b.status, StatusCode::NOT_FOUND, "{}", b.body);
    let s = anon.api(&search("Ledger")).await;
    assert_eq!(s["search"], json!([]), "{s}");

    // A set's new member likewise.
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(json!({
                "name": "Board papers",
                "restrictions": {"read": {"group": "board"}},
                "members": [{"kind": "entity", "id": minutes}],
                "token": at,
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let e = anon.api(&get(&minutes)).await;
    assert!(!readable(&e, &minutes), "{e}");

    // And retired: readable again at once.
    let r = alice
        .rest(
            "DELETE",
            &format!("/acl/entity/{ledger}"),
            Some(json!({"token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let e = anon.api(&get(&ledger)).await;
    assert!(readable(&e, &ledger), "{e}");
    let b = anon
        .rest("GET", &format!("/entity/{ledger}/page"), None)
        .await;
    assert_eq!(b.status, StatusCode::OK, "{}", b.body);
}

/// A second connection to a test's database, for rows no record writes yet.
async fn direct(database: &str) -> tokio_postgres::Client {
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    db
}

/// A new item with an English label, by its ID.
async fn item(client: &mut Client, label: &str, token: &str) -> String {
    let data = enc(&format!(
        r#"{{"labels":{{"en":{{"language":"en","value":"{label}"}}}}}}"#
    ));
    let r = client
        .api_post(&format!(
            "action=wbeditentity&new=item&data={data}&token={token}"
        ))
        .await;
    r["entity"]["id"].as_str().expect("an item").to_string()
}

/// What the reading of 2026-12-08 found on the read side and could be fixed where it was
/// (`docs/audits/access-control-2026-12-08.md` R1, R2, R4, R12, R14, R15; 09 §4.4, §4.7,
/// §5.3; 0056 §2, §8): a link's label, an ID looked up, the stored counts and the routes
/// about no one target each follow an entity's own ACL, its namespace's, its graph's and
/// the tenant's.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_restriction_reaches_labels_lookups_counts_and_the_routes_with_no_target() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("auditreads").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Alice", "board").await;
    let db = direct(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let secret = item(&mut alice, "Secretive", &t).await;
    let plain = item(&mut alice, "Plainspoken", &t).await;

    // R1: the label of a linked entity, in a render of any text.
    let link = |id: &str| {
        format!(
            "action=parse&contentmodel=wikitext&prop=text&text={}",
            enc(&format!("[[Item:{id}]]"))
        )
    };
    let html = |v: &Value| v["parse"]["text"].as_str().expect("text").to_string();
    assert!(html(&bob.api(&link(&secret)).await).contains("Secretive"));
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/entity/{secret}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(html(&alice.api(&link(&secret)).await).contains("Secretive"));
    for who in [&mut anon, &mut bob] {
        let h = html(&who.api(&link(&secret)).await);
        assert!(!h.contains("Secretive"), "the label of a hidden item: {h}");
        assert!(h.contains("redlink=1"), "a hidden item is a red link: {h}");
        assert!(html(&who.api(&link(&plain)).await).contains("Plainspoken"));
    }

    // R8, R9: a revision ID or a page ID that is a hidden entity's is answered in the
    // request's own words, as one that names nothing is, and never with the entity's ID.
    let lastrev = alice
        .api(&format!("action=wbgetentities&ids={secret}"))
        .await["entities"][&secret]["lastrevid"]
        .as_u64()
        .expect("a revision");
    let pageid = alice
        .api(&format!("action=query&prop=info&titles=Item:{secret}"))
        .await["query"]["pages"][0]["pageid"]
        .as_u64()
        .expect("a page ID");
    for who in [&mut anon, &mut bob] {
        for (param, n) in [("revids", lastrev), ("pageids", pageid)] {
            let hidden = who
                .api(&format!("action=query&prop=info&{param}={n}"))
                .await;
            let none = who
                .api(&format!("action=query&prop=info&{param}=987654321"))
                .await;
            assert!(!hidden.to_string().contains(&secret), "{param}: {hidden}");
            assert_eq!(
                hidden.to_string().replace(&n.to_string(), "N"),
                none.to_string().replace("987654321", "N"),
                "{param}"
            );
        }
        for (param, n) in [("fromrev", lastrev), ("fromid", pageid)] {
            let code = |v: Value| v["error"]["code"].clone();
            let hidden = code(
                who.api(&format!("action=compare&{param}={n}&torelative=prev"))
                    .await,
            );
            let none = code(
                who.api(&format!("action=compare&{param}=987654321&torelative=prev"))
                    .await,
            );
            assert_eq!(hidden, none, "{param}");
        }
    }

    // The same through the item's namespace and through the graph that holds it; and an
    // ID looked up is not held under a restricted graph (R12).
    let found = |r: &Reply, id: &str| {
        r.status == StatusCode::OK && r.body.to_string().contains(&format!("\"id\":\"{id}\""))
    };
    for target in ["acl:namespace:120", "acl:graph:local"] {
        common::write_acl(&db, TENANT, target, "board", "confidential", None).await;
        assert!(
            html(&alice.api(&link(&plain)).await).contains("Plainspoken"),
            "{target}"
        );
        for who in [&mut anon, &mut bob] {
            let h = html(&who.api(&link(&plain)).await);
            assert!(!h.contains("Plainspoken"), "{target}: {h}");
            for route in ["resolve", "suggest"] {
                let r = who
                    .rest("GET", &format!("/{route}?q={plain}&language=en"), None)
                    .await;
                assert!(!found(&r, &plain), "{target} /{route}: {}", r.body);
            }
        }
        let r = alice
            .rest("GET", &format!("/suggest?q={plain}&language=en"), None)
            .await;
        assert!(found(&r, &plain), "{target}: {}", r.body);
        // R14: the stored public forms count and list none of it.
        let public = triplespace_projections::reports::Public::of(&db, TENANT)
            .await
            .unwrap();
        assert!(
            public.local_graph || public.entity_types.contains(&"item".to_string()),
            "{target}: {public:?}"
        );
        let stats = triplespace_projections::site_stats::rebuild_in(&db, TENANT)
            .await
            .unwrap();
        assert_eq!(stats.entities, 0, "{target}: {stats:?}");
        common::remove_acl(&db, TENANT, target).await;
    }
    let stats = triplespace_projections::site_stats::rebuild_in(&db, TENANT)
        .await
        .unwrap();
    assert_eq!(stats.entities, 1, "the item nothing restricts: {stats:?}");

    // R2: an Interface page is no override under a restricted `pages` graph; and an
    // outsider of a private tenant gets none of the wiki's own messages.
    let made = alice
        .api_post(&format!(
            "action=edit&title=Interface:Ts-new&text=Overridden-4711&token={t}"
        ))
        .await;
    assert_eq!(made["edit"]["result"], "Success", "{made}");
    let messages = "action=query&meta=allmessages&ammessages=ts-new";
    assert!(
        bob.api(messages)
            .await
            .to_string()
            .contains("Overridden-4711"),
        "an override anyone may read"
    );
    common::write_acl(
        &db,
        TENANT,
        "acl:graph:pages",
        "board",
        "confidential",
        None,
    )
    .await;
    let pages = triplespace_projections::pages::interface_pages(&db, TENANT)
        .await
        .unwrap();
    assert!(pages.is_empty(), "{pages:?}");
    common::remove_acl(&db, TENANT, "acl:graph:pages").await;

    // A set nothing hides but its tenant (R15).
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(json!({
                "name": "Guarded papers",
                "restrictions": {"edit": {"group": "sysop"}},
                "members": [{"kind": "entity", "id": plain}],
                "token": at,
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let sets = "action=query&list=protectedsets";
    assert!(bob.api(sets).await.to_string().contains("Guarded papers"));

    // A private tenant: Alice is inside, Bob and an anonymous reader are not.
    let tenant = format!("acl:tenant:{TENANT}");
    common::write_acl(&db, TENANT, &tenant, "board", "confidential", None).await;
    assert!(
        alice
            .api(messages)
            .await
            .to_string()
            .contains("Overridden-4711"),
        "a member keeps the wiki's messages"
    );
    assert!(alice.api(sets).await.to_string().contains("Guarded papers"));
    let r = alice.rest("GET", "/jobs", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for who in [&mut anon, &mut bob] {
        let m = who.api(messages).await;
        assert!(!m.to_string().contains("Overridden-4711"), "{m}");
        let s = who.api(sets).await;
        assert!(!s.to_string().contains("Guarded papers"), "{s}");
        // R4: the routes about no one target.
        for path in [
            "/jobs",
            "/jobs/1",
            "/entity-sources",
            "/provider/wikidata/mirror",
            "/updates/cursor",
        ] {
            let r = who.rest("GET", path, None).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}: {}", r.body);
            assert_eq!(r.body["code"], "permissiondenied", "{path}: {}", r.body);
        }
    }
    common::remove_acl(&db, TENANT, &tenant).await;
    let r = bob.rest("GET", "/jobs", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// What the same reading found on the write side (W2, W5, W10; 09 §4.4, §5.5, §7.6): a
/// thread is not started on a talk page its writer may not read; a tag the server writes
/// is not applied by hand; and `action=revisiondelete` keeps the refusal of an ACL on the
/// revision's page.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_write_meets_the_restriction_on_what_it_writes_to() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("auditwrites").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Bob", "sysop").await;
    let db = direct(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let bt_raw = bob.csrf().await;
    let bt = enc(&bt_raw);

    // W5: `bot` and the reserved prefixes are the server's to write.
    for tag in ["bot", "mw-rollback", "job:7", "oauth:x", "filter:3"] {
        let r = bob
            .api_post(&format!(
                "action=edit&title=Project:Tagged&text=x&tags={}&token={bt}",
                enc(tag)
            ))
            .await;
        assert_eq!(
            r["error"]["code"], "tags-apply-not-allowed-one",
            "{tag}: {r}"
        );
        let data = enc(r#"{"labels":{"en":{"language":"en","value":"Tagged"}}}"#);
        let r = bob
            .api_post(&format!(
                "action=wbeditentity&new=item&data={data}&tags={}&token={bt}",
                enc(tag)
            ))
            .await;
        assert_eq!(
            r["error"]["code"], "tags-apply-not-allowed-one",
            "{tag}: {r}"
        );
    }
    let r = bob
        .api_post(&format!(
            "action=edit&title=Project:Tagged&text=x&tags=mine&token={bt}"
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    let rc = bob
        .api("action=query&list=recentchanges&rcprop=title%7Cflags%7Ctags&rclimit=50")
        .await;
    let row = rc["query"]["recentchanges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["title"] == "Library Base:Tagged")
        .unwrap_or_else(|| panic!("{rc}"));
    assert_eq!(row["tags"], json!(["mine"]), "{row}");
    assert!(row.get("bot").is_none_or(|b| b == false), "{row}");

    // W2: a talk page confidential to a group; its subject stays public.
    alice
        .api_post(&format!(
            "action=edit&title=Project:Hush&text=Public.&token={t}"
        ))
        .await;
    let page = alice
        .api("action=query&prop=info&titles=Project:Hush")
        .await["query"]["pages"][0]["pageid"]
        .as_u64()
        .unwrap();
    let start = |token: &str| json!({"target": {"kind": "page", "id": page}, "subject": "Agenda", "text": "Hello", "token": token});
    let r = alice.rest("POST", "/thread", Some(start(&at))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let first_post = r.body["revid"].as_u64().unwrap();
    let talk = alice
        .rest("GET", &format!("/thread/{thread}"), None)
        .await
        .body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{talk}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = bob.rest("POST", "/thread", Some(start(&bt_raw))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-no-target", "{}", r.body);
    let n: i64 = db
        .query_one(
            "SELECT count(*) FROM view.thread WHERE tenant = $1 AND talk_page_id = $2",
            &[&TENANT, &i64::try_from(talk).unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        n, 1,
        "no thread was homed on the talk page Bob may not read"
    );
    let r = alice.rest("POST", "/thread", Some(start(&at))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);

    // W7: `action=edit` says nothing of a page its caller may not read: not that it
    // exists, and not whether a text sent is the text it has.
    let made = alice
        .api_post(&format!(
            "action=edit&title=Project:Sealed&text=Sealed-4711&token={t}"
        ))
        .await;
    let sealed = made["edit"]["pageid"].as_u64().expect("a page");
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Sealed&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    for form in [
        "title=Project:Sealed&text=Sealed-4711".to_string(),
        "title=Project:Sealed&text=A-wrong-guess".to_string(),
        "title=Project:Sealed&text=x&createonly=1".to_string(),
        "title=Project:Sealed&appendtext=x".to_string(),
    ] {
        let r = bob
            .api_post(&format!("action=edit&{form}&token={bt}"))
            .await;
        assert_eq!(r["error"]["code"], "ts-restricted-title", "{form}: {r}");
    }
    // By its ID the page is one that is not there, and the answer does not name its title
    // (the marker test found the title in it).
    for form in [
        format!("pageid={sealed}&text=Sealed-4711"),
        format!("pageid={sealed}"),
    ] {
        let r = bob
            .api_post(&format!("action=edit&{form}&token={bt}"))
            .await;
        assert_eq!(r["error"]["code"], "nosuchpageid", "{form}: {r}");
        assert!(!r.to_string().contains("Sealed"), "{form}: {r}");
    }

    // R10: a redirect to a page its reader may not read lists its target as missing, as
    // one to a page that is not there does.
    for (from, to) in [
        ("Project:ToSealed", "Project:Sealed"),
        ("Project:ToNothing", "Project:Nothing"),
    ] {
        let made = alice
            .api_post(&format!(
                "action=edit&title={from}&text={}&token={t}",
                enc(&format!("#REDIRECT [[{to}]]"))
            ))
            .await;
        assert_eq!(made["edit"]["result"], "Success", "{made}");
    }
    let follow = |from: &str| format!("action=query&prop=info&redirects=1&titles={from}");
    let sealed_target = bob.api(&follow("Project:ToSealed")).await;
    let no_target = bob.api(&follow("Project:ToNothing")).await;
    let shape = |v: &Value| {
        let pages = v["query"]["pages"].as_array().cloned().unwrap_or_default();
        pages
            .iter()
            .map(|p| (p.get("missing").is_some(), p.get("pageid").is_some()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        shape(&sealed_target),
        shape(&no_target),
        "{sealed_target} / {no_target}"
    );
    assert_eq!(
        shape(&sealed_target),
        vec![(true, false)],
        "{sealed_target}"
    );

    // R11: a reservation confidential to a group shows its restrictions to that group.
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Planned&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let info = "action=query&prop=info&inprop=protection&titles=Project:Planned";
    let seen = alice.api(info).await;
    assert!(seen.to_string().contains("board"), "{seen}");
    let unseen = bob.api(info).await;
    assert_eq!(
        unseen["query"]["pages"][0]["protection"],
        json!([]),
        "{unseen}"
    );

    // W8: a move says nothing of a source its caller may not read, whatever else is
    // wrong with the request; and a namespace that keeps moves to a group keeps moves
    // into it.
    for form in [
        "from=Project:Sealed".to_string(),
        "from=Project:Sealed&to=Bad%7Ctitle".to_string(),
        "from=Project:Sealed&to=Project:Elsewhere&noredirect=1&movesubpages=1".to_string(),
    ] {
        let r = bob
            .api_post(&format!("action=move&{form}&token={bt}"))
            .await;
        assert_eq!(r["error"]["code"], "missingtitle", "{form}: {r}");
    }
    let r = bob
        .api_post(&format!("action=move&fromid={sealed}&token={bt}"))
        .await;
    assert_eq!(r["error"]["code"], "nosuchpageid", "{r}");
    db.execute(
        "INSERT INTO view.acl (tenant, target, restrictions, read_kind, extra, \"offset\")
         VALUES ($1, 'acl:namespace:12', $2, NULL, NULL,
                 (SELECT coalesce(max(\"offset\"), 0) FROM view.acl WHERE tenant = $1) + 2000)",
        &[&TENANT, &json!({"move": {"group": "board"}})],
    )
    .await
    .unwrap();
    triplespace_projections::common::bump_l0_epoch(&db, TENANT)
        .await
        .unwrap();
    let r = bob
        .api_post(&format!(
            "action=move&from=Project:Tagged&to=Help:Tagged&token={bt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");
    common::remove_acl(&db, TENANT, "acl:namespace:12").await;

    // W12: a title under a page the caller may not read is not the caller's to reserve.
    let r = bob
        .api_post(&format!(
            "action=protect&title=Project:Sealed/Annex&protections=create%3Dsysop&token={bt}"
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");
    let r = bob
        .api_post(&format!(
            "action=protect&title=Project:Unsealed/Annex&protections=create%3Dsysop&token={bt}"
        ))
        .await;
    assert!(r.get("error").is_none(), "a free title elsewhere: {r}");

    // W14: what is said of a post is said to those who may read its thread. Carol, who
    // may not, is told the same of a post that exists and of one that does not.
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let ct = carol.csrf().await;
    let mut answers = Vec::new();
    for revid in [first_post, 999_999] {
        let r = carol
            .rest(
                "PUT",
                &format!("/thread/{thread}/post/{revid}"),
                Some(json!({"text": "Mine now", "base": 0, "token": ct})),
            )
            .await;
        answers.push((r.status, r.body["code"].clone()));
    }
    assert_eq!(answers[0], answers[1], "{answers:?}");
    assert_eq!(answers[0].0, StatusCode::NOT_FOUND, "{answers:?}");

    // W9: a thread's page ID names a page whose chain holds its home. A sysop outside
    // the talk page's group can neither delete nor protect the thread, which for it does
    // not exist.
    for form in [
        format!("action=delete&pageid={thread}&token={bt}"),
        format!("action=protect&pageid={thread}&protections=edit%3Dsysop&token={bt}"),
    ] {
        let r = bob.api_post(&form).await;
        assert_eq!(r["error"]["code"], "nosuchpageid", "{form}: {r}");
    }
    let r = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "the thread stands: {}", r.body);

    // R7: a thread under a deleted talk page is removed with it, at its own address too.
    alice
        .api_post(&format!(
            "action=edit&title=Project:Open&text=Public.&token={t}"
        ))
        .await;
    let open = alice
        .api("action=query&prop=info&titles=Project:Open")
        .await["query"]["pages"][0]["pageid"]
        .as_u64()
        .unwrap();
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(json!({"target": {"kind": "page", "id": open}, "subject": "Minutes", "text": "Minuted-4711", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let minutes = r.body["thread"].as_u64().unwrap();
    let open_talk = alice
        .rest("GET", &format!("/thread/{minutes}"), None)
        .await
        .body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let reads = [
        format!("action=parse&pageid={minutes}&prop=text%7Cwikitext"),
        format!("action=query&prop=revisions&pageids={minutes}&rvprop=content&rvslots=main"),
    ];
    for q in &reads {
        let r = anon.api(q).await;
        assert!(r.to_string().contains("Minuted-4711"), "{q}: {r}");
    }
    let r = alice
        .api_post(&format!(
            "action=delete&pageid={open_talk}&reason=Gone&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = anon.rest("GET", &format!("/thread/{minutes}"), None).await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.body);
    for q in &reads {
        let r = anon.api(q).await;
        assert!(!r.to_string().contains("Minuted-4711"), "{q}: {r}");
    }

    // W10: a page whose ACL keeps `deleterevision` to a group Bob, a sysop, is outside.
    let made = alice
        .api_post(&format!(
            "action=edit&title=Project:Guarded&text=Kept.&summary=Kept-summary&token={t}"
        ))
        .await;
    let revid = made["edit"]["newrevid"].as_u64().expect("a revision");
    let guarded = made["edit"]["pageid"].as_u64().expect("a page");
    let hide = format!("action=revisiondelete&type=revision&ids={revid}&hide=comment&token={bt}");
    db.execute(
        "INSERT INTO view.acl (tenant, target, restrictions, read_kind, extra, \"offset\")
         VALUES ($1, $2, $3, NULL, NULL,
                 (SELECT coalesce(max(\"offset\"), 0) FROM view.acl WHERE tenant = $1) + 1000)",
        &[
            &TENANT,
            &format!("acl:page:{guarded}"),
            &json!({"deleterevision": {"group": "board"}}),
        ],
    )
    .await
    .unwrap();
    triplespace_projections::common::bump_l0_epoch(&db, TENANT)
        .await
        .unwrap();
    let r = bob.api_post(&hide).await;
    assert!(
        r.get("error").is_some(),
        "the ACL's refusal is the answer: {r}"
    );
    let comment = |v: &Value| v["query"]["pages"][0]["revisions"][0].clone();
    let shown = alice
        .api("action=query&prop=revisions&titles=Project:Guarded&rvprop=comment")
        .await;
    assert_eq!(comment(&shown)["comment"], "Kept-summary", "{shown}");
    common::remove_acl(&db, TENANT, &format!("acl:page:{guarded}")).await;
    let r = bob.api_post(&hide).await;
    assert!(r.get("error").is_none(), "{r}");
    assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");

    // W12: `deletetalk` does not take a talk page its caller may not read. Bob deletes
    // the subject; its talk page, confidential to board, stands.
    let r = bob
        .api_post(&format!(
            "action=delete&title=Project:Hush&deletetalk=1&reason=Gone&token={bt}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let deleted = |id: u64| {
        let db = &db;
        async move {
            db.query_one(
                "SELECT deleted FROM view.page WHERE tenant = $1 AND page_id = $2",
                &[&TENANT, &i64::try_from(id).unwrap()],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
        }
    };
    assert!(deleted(page).await, "the subject is deleted");
    assert!(
        !deleted(talk).await,
        "the talk page Bob may not read stands"
    );
    let r = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // R18: a block does not name the blocker whose name is hidden (09 §6.3).
    let r = bob
        .api_post(&format!(
            "action=block&user=Carol&reason=Testing&token={bt}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = bob
        .api_post(&format!("action=block&user=203.0.113.0/24&token={bt}"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let blocks = "action=query&list=blocks";
    let seen = anon.api(blocks).await;
    assert_eq!(seen["query"]["blocks"][0]["by"], "Bob", "{seen}");
    let bob_key: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Bob'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    common::write_acl(
        &db,
        TENANT,
        &format!("acl:actor:{bob_key}"),
        "suppress",
        "moderation",
        None,
    )
    .await;
    let unseen = anon.api(blocks).await;
    assert!(!unseen.to_string().contains("Bob"), "{unseen}");
    assert_eq!(unseen["query"]["blocks"][0]["byhidden"], true, "{unseen}");
    // 0128 §1; 09 §9.9: so with a block on an address, which gave the blocker's number.
    let listed = unseen["query"]["blocks"].as_array().unwrap();
    assert_eq!(listed.len(), 2, "{unseen}");
    for b in listed {
        assert_eq!(b["byhidden"], true, "{unseen}");
        assert!(b.get("by").is_none() && b.get("byid").is_none(), "{unseen}");
    }
    assert!(!unseen.to_string().contains(&bob_key), "{unseen}");

    // 0122 A7: the profile of an account whose name is hidden answers as a name with no
    // account does, echoing what was asked and never the key it resolved to.
    for asked in ["Bob", bob_key.as_str(), "Nobody"] {
        let r = anon
            .rest("GET", &format!("/actor/{}", enc(asked)), None)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{asked}: {}", r.body);
        assert_eq!(r.body["code"], "actor-not-found", "{}", r.body);
        let shown = r.body.to_string();
        assert!(shown.contains(&format!("`{asked}`")), "{shown}");
        if asked != bob_key {
            assert!(!shown.contains(&bob_key), "the key is not shown: {shown}");
        }
    }
    // 0128 §1: the route reads the account through the viewer (`Viewer::actor_named`), which
    // answers a hidden one as none and a visible one with its key and name.
    let r = anon.rest("GET", "/actor/Carol", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["name"], "Carol", "{}", r.body);
    assert!(r.body["key"].is_string(), "{}", r.body);

    // 0128 §1, A6; 09 §9.9: a record's own actor is shown as any other, so the block Bob
    // made is by nobody in either feed, with no key or user ID to tie it to him; and a feed
    // asked for by his key answers as one asked for by no account.
    let log = anon
        .api("action=query&list=logevents&letype=block&leprop=user|userid|type")
        .await;
    let event = &log["query"]["logevents"][0];
    assert_eq!(event["userhidden"], true, "{log}");
    assert!(
        event.get("user").is_none() && event.get("userid").is_none(),
        "{log}"
    );
    let feed = anon.rest("GET", "/activity?log_type=block", None).await;
    assert_eq!(feed.status, StatusCode::OK, "{}", feed.body);
    assert_eq!(
        feed.body["rows"][0]["actor"],
        json!({"hidden": true}),
        "{}",
        feed.body
    );
    assert!(!feed.body.to_string().contains(&bob_key), "{}", feed.body);
    let his = anon
        .rest("GET", &format!("/activity?actor={}", enc(&bob_key)), None)
        .await;
    assert_eq!(his.status, StatusCode::OK, "{}", his.body);
    assert_eq!(his.body["rows"], json!([]), "{}", his.body);
    // 0128 A10: nor does a feed of the events about him say which are his.
    let asked = format!("/activity?target={}", enc(&format!("actor:{bob_key}")));
    let r = anon.rest("GET", &asked, None).await;
    assert_eq!(r.status, StatusCode::OK, "{asked}: {}", r.body);
    assert_eq!(r.body["rows"], json!([]), "{asked}: {}", r.body);
    // 0128 A13: a feed that leaves his rows out leaves nothing out, so that it says
    // neither which rows are his nor, by coming back empty, that the key is a hidden
    // account's: it is the feed that leaves out a key no account has, row for row, and
    // his block is in it, by nobody.
    let whole = anon.rest("GET", "/activity", None).await;
    assert_eq!(whole.status, StatusCode::OK, "{}", whole.body);
    assert!(
        whole.body["rows"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["actor"] == json!({"hidden": true}))),
        "{}",
        whole.body
    );
    for left_out in [bob_key.as_str(), "iss:no-such-account"] {
        let asked = format!("/activity?exclude_actor={}", enc(left_out));
        let r = anon.rest("GET", &asked, None).await;
        assert_eq!(r.status, StatusCode::OK, "{asked}: {}", r.body);
        assert_eq!(r.body["rows"], whole.body["rows"], "{asked}: {}", r.body);
    }
    let changes = anon.api("action=query&list=recentchanges").await;
    for left_out in [bob_key.as_str(), "No such account"] {
        let without = anon
            .api(&format!(
                "action=query&list=recentchanges&rcexcludeuser={}",
                enc(left_out)
            ))
            .await;
        assert_eq!(
            without["query"]["recentchanges"], changes["query"]["recentchanges"],
            "{left_out}: {without}"
        );
    }
    let his = anon
        .api(&format!(
            "action=query&list=usercontribs&ucuser={}",
            enc(&bob_key)
        ))
        .await;
    assert!(
        his["query"]["usercontribs"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{his}"
    );

    // 0128 §1; 09 §9.9: a job's account is written from the reader's `ShownActor`, so the
    // job a hidden account ran names nobody, by name or by key, in the list and alone, and
    // a visible account's job gives its key and name.
    let carol_key: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Carol'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    for (job, actor) in [(9001_i64, &bob_key), (9002, &carol_key)] {
        db.execute(
            "INSERT INTO view.job
               (tenant, job_id, actor_key, source, graph, params, status, started, start_offset)
             VALUES ($1, $2, $3, 'upload', 'pages', '{}', 'finished', now(), 0)",
            &[&TENANT, &job, actor],
        )
        .await
        .unwrap();
    }
    let list = anon.rest("GET", "/jobs", None).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    let job = |id: u64| {
        list.body["jobs"]
            .as_array()
            .and_then(|jobs| jobs.iter().find(|j| j["id"] == id))
            .cloned()
            .unwrap_or_else(|| panic!("job {id} is listed: {}", list.body))
    };
    assert!(job(9001)["actor"].is_null(), "{}", list.body);
    assert_eq!(job(9002)["actor"]["key"], carol_key, "{}", list.body);
    assert_eq!(job(9002)["actor"]["name"], "Carol", "{}", list.body);
    let one = anon.rest("GET", "/jobs/9001", None).await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.body);
    assert!(one.body["actor"].is_null(), "{}", one.body);
    for shown in [list.body.to_string(), one.body.to_string()] {
        assert!(
            !shown.contains(&bob_key) && !shown.contains("Bob"),
            "the hidden account is not named: {shown}"
        );
    }

    // 0128 §1, A9; 09 §9.9: the accounts a job names beside the one it runs as are actors
    // too. A batch's operator and the account a job was run for are `null` for a hidden
    // account, and the parameters hold no key of theirs for a reader who is shown them:
    // Dave, who manages jobs and may not see Bob's name.
    db.execute(
        "INSERT INTO view.job
           (tenant, job_id, actor_key, requested_by, source, graph, params, status, started,
            start_offset)
         VALUES ($1, 9003, $2, $3, 'batch', 'pages', $4, 'finished', now(), 0),
                ($1, 9004, $2, $2, 'upload', 'pages', '{}', 'finished', now(), 0)",
        &[
            &TENANT,
            &carol_key,
            &bob_key,
            &json!({"batch": "abc", "operator": bob_key, "requested_by": bob_key}),
        ],
    )
    .await
    .unwrap();
    let mut dave = account(&alice.router, "Dave", "dave-secret-1234").await;
    grant(&app, "Dave", "sysop").await;
    grant(&app, "Dave", "bureaucrat").await;
    let one = anon.rest("GET", "/jobs/9003", None).await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.body);
    assert_eq!(one.body["batch"], "abc", "{}", one.body);
    let whole = dave.rest("GET", "/jobs/9003", None).await;
    assert_eq!(whole.status, StatusCode::OK, "{}", whole.body);
    assert_eq!(
        whole.body["params"],
        json!({"batch": "abc"}),
        "{}",
        whole.body
    );
    for shown in [&one.body, &whole.body] {
        assert!(
            shown["operator"].is_null() && shown["requested_by"].is_null(),
            "{shown}"
        );
        assert!(!shown.to_string().contains(&bob_key), "{shown}");
    }
    let named = anon.rest("GET", "/jobs/9004", None).await;
    assert_eq!(
        named.body["requested_by"],
        json!({"key": carol_key, "name": "Carol"}),
        "{}",
        named.body
    );

    // 0128 §1, A9; 09 §9.9: the account a write was asked about is written as any actor
    // is. By Bob's name there is no such account for Dave; by his ID each write is made,
    // and its answer says that the account is hidden and nothing else of it.
    let dt = enc(&dave.csrf().await);
    let bob_id = bob_key.rsplit(':').next().unwrap().to_string();
    let hidden_alone = |answer: &Value, name: &str, id: &str| {
        assert_eq!(answer["userhidden"], true, "{answer}");
        assert!(
            answer.get(name).is_none() && answer.get(id).is_none(),
            "{answer}"
        );
        assert!(!answer.to_string().contains("Bob"), "{answer}");
    };
    for by_name in [
        format!("action=block&user=Bob&token={dt}"),
        format!("action=renameuser&user=Bob&newuser=Robert&token={dt}"),
    ] {
        let r = dave.api_post(&by_name).await;
        assert_eq!(r["error"]["code"], "nosuchuser", "{by_name}: {r}");
    }
    let r = dave.userrights("user=Bob&add=propertycreator").await;
    assert_eq!(r["error"]["code"], "nosuchuser", "{r}");
    let r = dave
        .api_post(&format!(
            "action=block&userid={bob_id}&reason=Testing&token={dt}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    hidden_alone(&r["block"], "user", "userID");
    let r = dave
        .api_post(&format!("action=unblock&userid={bob_id}&token={dt}"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    hidden_alone(&r["unblock"], "user", "userid");
    let r = dave
        .userrights(&format!("userid={bob_id}&add=propertycreator"))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    hidden_alone(&r["userrights"], "user", "userid");
    assert_eq!(r["userrights"]["added"], json!(["propertycreator"]), "{r}");
    let r = dave
        .api_post(&format!(
            "action=renameuser&userid={bob_id}&newuser=Robert&token={dt}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    hidden_alone(&r["renameuser"], "from", "userid");
    assert_eq!(r["renameuser"]["to"], "Robert", "{r}");
    // A visible account is named in the same fields, by the same writer.
    let carol_id: u64 = carol_key.rsplit(':').next().unwrap().parse().unwrap();
    let r = dave.userrights("user=Carol&add=propertycreator").await;
    assert_eq!(r["userrights"]["user"], "Carol", "{r}");
    assert_eq!(r["userrights"]["userid"], carol_id, "{r}");
    // `list=users` has no flag for a hidden account, which is `missing` there.
    let r = anon
        .api(&format!(
            "action=query&list=users&ususers={}",
            enc("Robert|Carol")
        ))
        .await;
    let users = r["query"]["users"].as_array().unwrap();
    assert_eq!(users[0], json!({"name": "Robert", "missing": true}), "{r}");
    assert_eq!(users[1]["name"], "Carol", "{r}");
    assert_eq!(users[1]["userid"], carol_id, "{r}");
}

/// Two decisions the reading of 2026-12-08 waited on (W6, W11; 09 §2.2, §3.2, §4.2).
/// A new entity asks `createpage` as well as `edit`, on the chain it is created under and
/// before an ID is minted (0016 A54). Adding a member to a set asks `protect` on the member
/// as well as on the set, so a group scoped within a set cannot bring a page into it and
/// gain its permissions there (0016 A55).
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_create_and_a_set_ask_for_what_they_take() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("decided").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let number = |id: &str| id.trim_start_matches('Q').parse::<u64>().unwrap();
    let new_item = |token: &str| {
        format!(
            "action=wbeditentity&new=item&data={}&token={token}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Made"}}}"#)
        )
    };

    // W6. Carol holds `edit` and `createpage`. An `edit` restriction on the Item namespace
    // stops her creating an item there, though she holds `createpage`.
    let first = item(&mut alice, "First", &t).await;
    grant(&app, "Alice", "sysop").await;
    let r = alice
        .rest(
            "PUT",
            "/acl/namespace/120",
            Some(json!({"restrictions": {"edit": {"group": "sysop"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ct = enc(&carol.csrf().await);
    let r = carol.api_post(&new_item(&ct)).await;
    assert_eq!(r["error"]["code"], "protectednamespace", "{r}");
    let r = alice
        .rest("DELETE", "/acl/namespace/120", Some(json!({"token": at})))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Without `createpage` she creates none: `edit` alone no longer does.
    let g = alice.rest("GET", "/group/user", None).await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    let held: Vec<Value> = g.body["group"]["permissions"].as_array().unwrap().clone();
    assert!(held.contains(&json!("createpage")), "{}", g.body);
    let without: Vec<Value> = held
        .iter()
        .filter(|p| **p != json!("createpage"))
        .cloned()
        .collect();
    let mut def = g.body["group"].clone();
    def["permissions"] = json!(without);
    def["token"] = json!(at);
    let r = alice.rest("PUT", "/group/user", Some(def.clone())).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ct = enc(&carol.csrf().await);
    let r = carol.api_post(&new_item(&ct)).await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    assert!(
        r["error"]["info"].as_str().unwrap().contains("createpage"),
        "the right that is missing is named: {r}"
    );
    // She still edits what is there.
    let r = carol
        .api_post(&format!(
            "action=wbsetlabel&id={first}&language=en&value=Renamed&token={ct}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    def["permissions"] = json!(held);
    let r = alice.rest("PUT", "/group/user", Some(def)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // Neither refusal took an ID.
    let second = item(&mut alice, "Second", &t).await;
    assert_eq!(number(&second), number(&first) + 1, "{first} then {second}");

    // W11. A set, a group scoped within it that holds `protect` and `delete`, and Carol
    // in the group.
    let mut ids = std::collections::BTreeMap::new();
    for title in ["Inside", "Outside"] {
        let e = alice
            .api_post(&format!(
                "action=edit&title=Project:{title}&text=Text.&token={t}"
            ))
            .await;
        ids.insert(title, e["edit"]["pageid"].as_u64().unwrap());
    }
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(json!({
                "name": "Kept",
                "restrictions": {"move": {"group": "sysop"}},
                "members": [{"kind": "page", "id": ids["Inside"]}],
                "token": at,
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let set = r.body["id"].as_u64().expect("a set ID");
    let r = alice
        .rest(
            "PUT",
            "/group/keepers",
            Some(json!({"permissions": ["protect", "delete"], "within": [format!("set:{set}")], "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    grant(&app, "Carol", "keepers").await;
    let ct = carol.csrf().await;
    // Her `protect` holds on the set and not on a page outside it, so she adds none.
    let r = carol
        .rest(
            "POST",
            &format!("/acl/set/{set}/members"),
            Some(json!({"kind": "page", "id": ids["Outside"], "token": ct})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let d = carol
        .api_post(&format!(
            "action=delete&title=Project:Outside&token={}",
            enc(&ct)
        ))
        .await;
    assert_eq!(d["error"]["code"], "permissiondenied", "{d}");
    // Removing a member asks `protect` on the set alone, which she holds.
    let r = carol
        .rest(
            "DELETE",
            &format!("/acl/set/{set}/members/page/{}", ids["Inside"]),
            Some(json!({"token": ct})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // An administrator holds `protect` on both, and adds it.
    let r = alice
        .rest(
            "POST",
            &format!("/acl/set/{set}/members"),
            Some(json!({"kind": "page", "id": ids["Outside"], "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// 09 §9.7; 0118 A6 (the audit's R6): a suppression withdraws the dumps taken while what
/// it suppresses was public. They are not listed, `latest` passes over them, their files
/// are 404, and the next dump deletes them. A dump taken before the suppressed record was
/// written holds none of it and stays, and so does one taken while the record was
/// suppressed when the suppression is lifted (0118 A18).
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_suppression_withdraws_the_dumps_taken_before_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("withdrawn").await;
    let dumps = std::env::temp_dir().join(format!("ts-withdrawn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    app.set_dumps_dir(dumps.clone());
    grant(&app, "Alice", "sysop").await;
    grant(&app, "Alice", "suppress").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let t = enc(&alice.csrf().await);
    let dump = || async {
        triplespace_cli::dump::run(triplespace_cli::dump::Dump {
            database: database.clone(),
            replica: None,
            tenant: TENANT.into(),
            dir: dumps.clone(),
            keep: Some(7),
        })
        .await
        .unwrap();
    };
    // A dump is named by the second it shows, so the steps are a second apart.
    let tick = || tokio::time::sleep(std::time::Duration::from_millis(1100));
    let mut edit = async |text: &str| -> u64 {
        let e = alice
            .api_post(&format!(
                "action=edit&title=Project:Page&text={text}&token={t}"
            ))
            .await;
        e["edit"]["newrevid"]
            .as_u64()
            .unwrap_or_else(|| panic!("{e}"))
    };
    edit("Fine.").await;
    let libel = edit("Libel.").await;
    tick().await;
    dump().await;
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let first = listed.body["dumps"][0]["name"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", listed.body))
        .to_string();
    tick().await;
    let later = edit("Later.").await;
    tick().await;
    let mut suppress = async |rev: u64| {
        let h = alice
            .api_post(&format!(
                "action=revisiondelete&type=revision&ids={rev}&hide=content&suppress=yes&token={t}"
            ))
            .await;
        assert!(h.get("error").is_none(), "{h}");
    };

    // The dump was taken before this revision was written, and stays.
    suppress(later).await;
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(
        listed.body["dumps"][0]["name"],
        first.as_str(),
        "{}",
        listed.body
    );

    // It was taken while this one was public, and is withdrawn.
    suppress(libel).await;
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(listed.body["dumps"], json!([]), "{}", listed.body);
    for uri in [
        format!("/dumps/{first}/manifest.json"),
        format!("/dumps/{first}/wikibase.nt.gz"),
        "/dumps/latest/manifest.json".to_string(),
        format!("/dumps/local/{first}/local.nq.gz"),
        format!("/dumps/local/bundle/{first}/"),
        format!("/dumps/local/bundle/{first}/bundle.cbor"),
    ] {
        let r = anon.send("GET", &uri, None, None, &[]).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{uri}");
    }
    let bundles = anon
        .send("GET", "/dumps/local/bundle/", None, None, &[])
        .await;
    assert_eq!(bundles.body["bundles"], json!([]), "{}", bundles.body);
    assert!(dumps.join(TENANT).join(&first).exists(), "still on disk");

    // The next dump is served, and writing it deleted the withdrawn one.
    tick().await;
    dump().await;
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    let names: Vec<&str> = listed.body["dumps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 1, "{}", listed.body);
    assert_ne!(names[0], first);
    assert!(!dumps.join(TENANT).join(&first).exists(), "deleted");

    // Lifting the suppression withdraws nothing: this dump was taken while the revision
    // was suppressed, and holds none of it.
    let second = names[0].to_string();
    tick().await;
    let h = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={libel}&show=content&suppress=no&token={t}"
        ))
        .await;
    assert!(h.get("error").is_none(), "{h}");
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(
        listed.body["dumps"][0]["name"],
        second.as_str(),
        "{}",
        listed.body
    );
    let _ = std::fs::remove_dir_all(&dumps);
}

/// 16 §5.2; 0021 A29 (the audit's R17): a page of an inbox is of the items its reader may
/// see, and so is its continuation. An item left out because its page went into a
/// restricted set fills no place on a page, ends none early, and is not what `continue`
/// is made of: its time and its number are in no answer.
#[tokio::test(flavor = "multi_thread")]
async fn an_inbox_pages_over_what_its_reader_may_see() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("inboxpages").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let mut page = async |title: &str, text: &str| -> u64 {
        let r = alice
            .api_post(&format!("action=edit&title={title}&text={text}&token={t}"))
            .await;
        r["edit"]["pageid"]
            .as_u64()
            .unwrap_or_else(|| panic!("{r}"))
    };
    let shut = page("Project:Shut", "One.").await;
    page("Project:Open", "One.").await;
    let wt = bob.api("action=query&meta=tokens&type=watch").await["query"]["tokens"]["watchtoken"]
        .as_str()
        .unwrap()
        .to_string();
    let r = bob
        .api_post(&format!(
            "action=watch&titles=Project:Shut%7CProject:Open&tsnotify=1&token={}",
            enc(&wt)
        ))
        .await;
    assert_eq!(r["watch"][1]["ts-notify"], true, "{r}");
    // Addressing runs when the inbox is read, so the two first revisions notify as well.
    // Newest to oldest: Shut, Open, Shut, Open, Shut.
    for (title, text) in [
        ("Project:Shut", "Two."),
        ("Project:Open", "Two."),
        ("Project:Shut", "Three."),
    ] {
        page(title, text).await;
    }
    let titles = |n: &Value| -> Vec<String> {
        n["query"]["notifications"]["list"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"]["text"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    let n = bob.notifications("&notprop=list&notlimit=50").await;
    assert_eq!(titles(&n), ["Shut", "Open", "Shut", "Open", "Shut"], "{n}");
    let first = bob.notifications("&notprop=list&notlimit=1").await;
    assert_eq!(titles(&first), ["Shut"], "{first}");
    assert!(
        first["query"]["notifications"]["continue"].is_string(),
        "{first}"
    );

    // The page goes into a set its watcher may not read.
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(
                json!({"name": "Shut", "restrictions": {"read": {"group": "board"}},
                "members": [{"kind": "page", "id": shut}], "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let n = bob.notifications("&notprop=list&notlimit=50").await;
    assert_eq!(titles(&n), ["Open", "Open"], "{n}");
    assert!(n["query"]["notifications"].get("continue").is_none(), "{n}");
    // The first page is the first item its reader may see, not an empty one, and it
    // continues from that item; the second ends the list, the row after it being one
    // the reader may not see.
    let first = bob.notifications("&notprop=list&notlimit=1").await;
    assert_eq!(titles(&first), ["Open"], "{first}");
    let from = first["query"]["notifications"]["continue"]
        .as_str()
        .unwrap_or_else(|| panic!("{first}"))
        .to_string();
    let open = first["query"]["notifications"]["list"][0]["id"]
        .as_i64()
        .unwrap();
    assert!(
        from.ends_with(&format!("|{open}")),
        "{from}: of item {open}"
    );
    let second = bob
        .notifications(&format!(
            "&notprop=list&notlimit=1&notcontinue={}",
            enc(&from)
        ))
        .await;
    assert_eq!(titles(&second), ["Open"], "{second}");
    assert!(
        second["query"]["notifications"].get("continue").is_none(),
        "{second}"
    );
}

/// A thread tells its reader nothing of a page or a person they may not see
/// (`docs/audits/access-control-2026-12-08.md` R16; 09 §5.3, §6.3): a listing on a talk
/// page a confidential restriction hides is left out, and an imported post gives none of the fields that are made of its author's name
/// (0090 §9) where the author is hidden, by the post's own ACL or by the account's.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_thread_names_no_listing_and_no_imported_author_hidden_from_its_reader() {
    use scatter_threads::{ImportedFrom, Limits, Target, ThreadOp, Writer};
    use triplespace_api_ingest::threads::{ThreadWrite, write};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("threadnames").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let _mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let mut pages = Vec::new();
    for title in ["Project:Open", "Project:Vault"] {
        let r = alice
            .api_post(&format!("action=edit&title={title}&text=Here.&token={t}"))
            .await;
        pages.push(r["edit"]["pageid"].as_u64().unwrap());
    }
    let (open, vault) = (pages[0], pages[1]);

    // A thread at home on an open page, listed on the vault's talk page. (A user talk
    // page can only be a thread's home, so a hidden user's is never a listing.)
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(json!({"target": {"kind": "page", "id": open}, "subject": "Plans", "text": "Hi", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let base = r.body["base"].as_u64().unwrap();
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{thread}/attach"),
            Some(json!({"target": {"kind": "page", "id": vault}, "base": base, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let listed = |body: &Value| -> Vec<String> {
        body["listings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["talk_page"]["title"].as_str().unwrap_or("").to_string())
            .collect()
    };
    let open_read = anon.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(listed(&open_read.body), ["Vault"], "{}", open_read.body);

    // The vault goes under a confidential restriction with its talk page, and Mallory's
    // name is hidden: an outsider's thread does not list the vault, in JSON or as drawn.
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Vault&protections=read%3Dboard&tstalk=1&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = alice
        .api_post(&format!("action=block&user=Mallory&hidename=1&token={t}"))
        .await;
    assert_eq!(r["block"]["hidename"], true, "{r}");
    for query in ["", "?html=1"] {
        let r = anon
            .rest("GET", &format!("/thread/{thread}{query}"), None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(r.body["listings"], json!([]), "{query}: {}", r.body);
        let text = r.body.to_string();
        assert!(!text.contains("Vault"), "{query}: {text}");
        assert_eq!(r.body["home"]["talk_page"]["title"], "Open", "{}", r.body);
    }
    // Alice reads the vault: the listing is hers to see.
    let r = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(listed(&r.body), ["Vault"], "{}", r.body);

    // An imported thread: its first post is Mallory's, its reply Alice's. Each carries
    // the DiscussionTools name and ID made of its signer's name.
    let db = direct(&database).await;
    let key_of = |name: &'static str| {
        let db = &db;
        async move {
            db.query_one(
                "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2",
                &[&TENANT, &name],
            )
            .await
            .unwrap()
            .get::<_, String>(0)
        }
    };
    let (mallory_key, alice_key) = (key_of("Mallory").await, key_of("Alice").await);
    let from = |user: &str, time: &str, parent: &str| ImportedFrom {
        name: Some(format!("c-{user}-{time}")),
        id: Some(format!("c-{user}-{time}{parent}")),
        legacy_id: Some(format!("c-{user}_-{time}{parent}")),
        signed_as: Some(user.to_string()),
        timestamp: Some(time.to_string()),
        ..ImportedFrom::default()
    };
    let wikitext = || Some(scatter_threads::WIKITEXT.to_string());
    let store = app.store();
    let mut cx = scatter_projection::Backend::begin(store).await.unwrap();
    let first = write(
        store,
        app.pipeline(),
        &mut cx,
        &scatter_ingest::Request::new(
            TENANT,
            scatter_ingest::Attestation::by(&mallory_key),
            triplespace_api_action::edit::now_micros(),
        ),
        ThreadWrite {
            thread: None,
            op: ThreadOp::Create {
                name: "Old plans".into(),
                target: Target::Page(open),
                also: Vec::new(),
                status: None,
                pinned: false,
                media_type: wikitext(),
                imported_from: Some(from("Mallory", "2019-04-12T09:30:00.000Z", "-Old_plans")),
            },
            text: Some("Shall we?".into()),
            writer: Writer::Import,
            limits: Limits::default(),
            date: Some("2019-04-12".into()),
            signer: None,
        },
    )
    .await
    .unwrap();
    let reply = write(
        store,
        app.pipeline(),
        &mut cx,
        &scatter_ingest::Request::new(
            TENANT,
            scatter_ingest::Attestation::by(&alice_key),
            triplespace_api_action::edit::now_micros(),
        ),
        ThreadWrite {
            thread: Some(first.thread),
            op: ThreadOp::Post {
                in_reply_to: Some(first.revid),
                status: None,
                media_type: wikitext(),
                heading: None,
                collapse: None,
                uncollapse: None,
                imported_from: Some(from(
                    "Alice",
                    "2019-04-13T10:15:00.000Z",
                    "-Mallory-2019-04-12T09:30:00.000Z",
                )),
            },
            text: Some("Yes.".into()),
            writer: Writer::Import,
            limits: Limits::default(),
            date: Some("2019-04-12".into()),
            signer: None,
        },
    )
    .await
    .unwrap();
    scatter_projection::Backend::commit(store, cx)
        .await
        .unwrap();
    let imported = first.thread;
    let post = |body: &Value, revid: u64| -> Value {
        body["posts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == revid)
            .unwrap()
            .clone()
    };
    let only_the_time = |time: &str| json!({"timestamp": time});

    // Mallory's name is hidden by the account's ACL: her post keeps its time alone, for
    // an outsider; Alice's post is whole, and Alice reads both whole.
    for query in ["", "?html=1"] {
        let r = anon
            .rest("GET", &format!("/thread/{imported}{query}"), None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert_eq!(
            post(&r.body, first.revid)["importedFrom"],
            only_the_time("2019-04-12T09:30:00.000Z"),
            "{query}: {}",
            r.body
        );
        assert!(
            !r.body.to_string().contains("Mallory"),
            "{query}: {}",
            r.body
        );
        // Alice's reply keeps what is made of her name, and loses the ID, which is made of
        // its parent's author too.
        assert_eq!(
            post(&r.body, reply.revid)["importedFrom"],
            json!({"name": "c-Alice-2019-04-13T10:15:00.000Z", "signed_as": "Alice",
                "timestamp": "2019-04-13T10:15:00.000Z"}),
            "{}",
            r.body
        );
    }
    let r = alice
        .rest("GET", &format!("/thread/{imported}"), None)
        .await;
    assert_eq!(
        post(&r.body, first.revid)["importedFrom"]["name"],
        "c-Mallory-2019-04-12T09:30:00.000Z",
        "{}",
        r.body
    );

    // The reply's author is hidden on the post itself: the same fields go.
    let h = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={}&hide=user&reason=Outing&token={t}",
            reply.revid
        ))
        .await;
    assert_eq!(h["revisiondelete"]["items"][0]["userhidden"], true, "{h}");
    let r = anon.rest("GET", &format!("/thread/{imported}"), None).await;
    let p = post(&r.body, reply.revid);
    assert_eq!(p["userhidden"], true, "{p}");
    assert_eq!(
        p["importedFrom"],
        only_the_time("2019-04-13T10:15:00.000Z"),
        "{p}"
    );
    assert!(!p.to_string().contains("Alice"), "{p}");
}

/// A hidden account is not named by a diff, and its name finds no account
/// (`docs/audits/access-control-2026-12-08.md` R18; 09 §6.3): both REST diffs give a
/// revision by a hidden account with `actor` null and `userhidden`, as a change list
/// does, and a thread addressed to the account by its name is answered as one addressed
/// to a name nobody holds.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_hidden_account_is_not_named_by_a_diff_or_found_by_its_name() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("hiddendiff").await;
    grant(&app, "Alice", "suppress").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    let at = alice.csrf().await;
    let bt = bob.csrf().await;
    let mt = enc(&mallory.csrf().await);

    // Mallory makes an item and edits it: two revisions of hers.
    let id = item(&mut mallory, "Ledger", &mt).await;
    let data = enc(r#"{"descriptions":{"en":{"language":"en","value":"a book of accounts"}}}"#);
    let r = mallory
        .api_post(&format!(
            "action=wbeditentity&id={id}&data={data}&token={mt}"
        ))
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let db = direct(&database).await;
    let rows = db
        .query(
            "SELECT partition, \"offset\", revid, actor_key FROM view.activity
             WHERE tenant = $1 AND target_id = $2 AND revid IS NOT NULL ORDER BY \"offset\"",
            &[&TENANT, &id],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "two revisions of {id}");
    let partition = scatter_log_postgres::ids::partition_from_db(rows[0].get(0));
    let (o1, o2): (i64, i64) = (rows[0].get(1), rows[1].get(1));
    let (r1, r2): (i64, i64) = (rows[0].get(2), rows[1].get(2));
    let key: String = rows[0].get(3);
    let change = format!("/entity/{id}/changes/{partition}/{o2}");
    let compare = format!("/entity/{id}/compare?from={r1}&to={r2}");
    let _ = o1;

    // Before the hide, both diffs say who.
    let c = anon.rest("GET", &change, None).await;
    assert_eq!(c.status, StatusCode::OK, "{}", c.body);
    assert_eq!(
        c.body["revision"]["actor"]["key"],
        key.as_str(),
        "{}",
        c.body
    );
    let c = anon.rest("GET", &compare, None).await;
    // 0128 §1, A8: an author is written as every actor is, with its name.
    assert_eq!(c.body["from"]["actor"]["key"], key.as_str(), "{}", c.body);
    assert!(c.body["from"]["actor"]["name"].is_string(), "{}", c.body);
    // And her name finds her account, for a thread on her talk page.
    let hello = |name: &str, token: &str| json!({"subject": "Hello", "target": {"kind": "actor", "name": name}, "text": "Hi", "token": token});
    let r = bob
        .rest("POST", "/thread", Some(hello("Mallory", &bt)))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);

    let r = alice
        .api_post(&format!(
            "action=block&user=Mallory&hidename=1&token={}",
            enc(&at)
        ))
        .await;
    assert_eq!(r["block"]["hidename"], true, "{r}");

    // Outside the group the attribution reads as hidden, anonymous or signed in.
    for client in [&mut anon, &mut bob] {
        let c = client.rest("GET", &change, None).await;
        assert_eq!(c.status, StatusCode::OK, "{}", c.body);
        assert_eq!(c.body["revision"]["actor"], Value::Null, "{}", c.body);
        assert_eq!(c.body["revision"]["userhidden"], true, "{}", c.body);
        let c = client.rest("GET", &compare, None).await;
        assert_eq!(c.status, StatusCode::OK, "{}", c.body);
        for side in ["from", "to"] {
            assert_eq!(c.body[side]["actor"], Value::Null, "{side}: {}", c.body);
            assert_eq!(c.body[side]["userhidden"], true, "{side}: {}", c.body);
        }
        assert!(!c.body.to_string().contains(&key), "{}", c.body);
    }
    // Alice is in the suppression group and reads the account's name: the diff names it
    // to her.
    let c = alice.rest("GET", &change, None).await;
    assert_eq!(
        c.body["revision"]["actor"]["key"],
        key.as_str(),
        "{}",
        c.body
    );

    // The hidden name is no account's, as a name nobody holds is none: the same status
    // and code, and a message that differs only by the name asked.
    let hidden = bob
        .rest("POST", "/thread", Some(hello("Mallory", &bt)))
        .await;
    let nobody = bob
        .rest("POST", "/thread", Some(hello("Nobody", &bt)))
        .await;
    assert_eq!(nobody.status, StatusCode::NOT_FOUND, "{}", nobody.body);
    assert_eq!(hidden.status, nobody.status, "{}", hidden.body);
    assert_eq!(hidden.body["code"], nobody.body["code"], "{}", hidden.body);
    assert_eq!(
        hidden.body.to_string().replace("Mallory", "Nobody"),
        nobody.body.to_string()
    );
    // To Alice the account is there.
    let r = alice
        .rest("POST", "/thread", Some(hello("Mallory", &at)))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
}

/// `wbgetentities` of one entity, with `If-None-Match` when `held`.
async fn get_entity(c: &mut Client, id: &str, held: Option<&str>) -> Reply {
    let uri = format!("/w/api.php?action=wbgetentities&ids={id}&format=json&formatversion=2");
    let extra: Vec<(header::HeaderName, &str)> = held
        .map(|h| vec![(header::IF_NONE_MATCH, h)])
        .unwrap_or_default();
    c.send("GET", &uri, None, None, &extra).await
}

fn etag_of(r: &Reply) -> String {
    r.headers[header::ETAG].to_str().unwrap().to_string()
}

async fn set_label(c: &mut Client, token: &str, id: &str, label: &str) {
    let w = c
        .api_post(&format!(
            "action=wbsetlabel&id={id}&language=en&value={}&token={}",
            enc(label),
            enc(token)
        ))
        .await;
    assert!(w.get("error").is_none(), "{w}");
}

/// Version `ETag`s (03 §9.3; 0014 §3, A40): `wbgetentities` is tagged by the versions it
/// is drawn from, and a request naming the tag is answered `304` without the answer
/// being built. A request with credentials checks the versions in Postgres, so an edit
/// made through another process is seen at once; one without checks L0's, held for a few
/// seconds, and the process that wrote drops its own. An ACL changes the tag.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn version_etags_answer_without_building() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("versionetag").await;
    grant(&app, "Alice", "board").await;
    let token = alice.csrf().await;
    let data = enc(r#"{"labels":{"en":{"language":"en","value":"Ledger"}}}"#);
    let r = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={data}&token={}",
            enc(&token)
        ))
        .await;
    let q = r["entity"]["id"].as_str().expect("an item").to_string();
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };

    // Tagged by its versions, and answered 304 for the tag.
    let first = get_entity(&mut anon, &q, None).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let e1 = etag_of(&first);
    assert!(e1.starts_with("\"ev-"), "a version ETag: {e1}");
    let again = get_entity(&mut anon, &q, Some(&e1)).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    assert_eq!(etag_of(&again), e1);

    // Without building: what the answer is drawn from, taken away behind the versions'
    // back, is not read for a 304; and is, for a request that names no tag.
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    db.batch_execute(&format!(
        "CREATE TABLE public.kept AS SELECT * FROM view.entity_source
           WHERE tenant = '{TENANT}' AND entity_id = '{q}';
         DELETE FROM view.entity_source WHERE tenant = '{TENANT}' AND entity_id = '{q}';"
    ))
    .await
    .unwrap();
    let unbuilt = get_entity(&mut anon, &q, Some(&e1)).await;
    assert_eq!(unbuilt.status, StatusCode::NOT_MODIFIED, "{}", unbuilt.body);
    let built = get_entity(&mut anon, &q, None).await;
    assert!(
        built.body["entities"][&q].get("missing").is_some(),
        "built without its state: {}",
        built.body
    );
    db.batch_execute(
        "INSERT INTO view.entity_source SELECT * FROM public.kept; DROP TABLE public.kept;",
    )
    .await
    .unwrap();

    // The process that wrote drops the versions it held: the old tag is stale at once.
    set_label(&mut alice, &token, &q, "Ledger two").await;
    let after = get_entity(&mut anon, &q, Some(&e1)).await;
    assert_eq!(after.status, StatusCode::OK, "{}", after.body);
    assert_eq!(
        after.body["entities"][&q]["labels"]["en"]["value"],
        "Ledger two"
    );
    let e2 = etag_of(&after);
    assert_ne!(e1, e2);

    // A write through another process: the editor's next read sees it at once, since a
    // request with credentials checks the versions in Postgres.
    let e3 = etag_of(&get_entity(&mut alice, &q, None).await);
    assert_ne!(e3, e2, "the caller's groups are part of the tag");
    assert_eq!(
        get_entity(&mut alice, &q, Some(&e3)).await.status,
        StatusCode::NOT_MODIFIED
    );
    let other = App::new(
        triplespace_db::scratch::pools(&database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let mut elsewhere = Client {
        router: router_with(other, triplespace_api_rest::routes()),
        cookie: alice.cookie.clone(),
    };
    set_label(&mut elsewhere, &token, &q, "Ledger three").await;
    // A request without credentials is answered from L0's versions, as a proxy answers
    // from its copy, for a few seconds.
    let held = get_entity(&mut anon, &q, Some(&e2)).await;
    assert_eq!(held.status, StatusCode::NOT_MODIFIED);
    let fresh = get_entity(&mut alice, &q, Some(&e3)).await;
    assert_eq!(fresh.status, StatusCode::OK, "{}", fresh.body);
    assert_eq!(
        fresh.body["entities"][&q]["labels"]["en"]["value"],
        "Ledger three"
    );
    // What the editor's request read from Postgres, L0 holds from then on.
    let refreshed = get_entity(&mut anon, &q, Some(&e2)).await;
    assert_eq!(refreshed.status, StatusCode::OK, "{}", refreshed.body);
    let e2 = etag_of(&refreshed);

    // An ACL changes the tag, whoever holds it: the outsider's copy is not confirmed.
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/entity/{q}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let hidden = get_entity(&mut anon, &q, Some(&e2)).await;
    assert_eq!(hidden.status, StatusCode::OK, "{}", hidden.body);
    assert!(
        hidden.body["entities"][&q].get("missing").is_some(),
        "{}",
        hidden.body
    );

    // A POST is tagged by its body: a version tag does not confirm it.
    let e4 = etag_of(&get_entity(&mut alice, &q, None).await);
    let p = alice
        .send(
            "POST",
            "/w/api.php",
            Some("application/x-www-form-urlencoded"),
            Some(format!(
                "action=wbgetentities&ids={q}&format=json&formatversion=2"
            )),
            &[(header::IF_NONE_MATCH, e4.as_str())],
        )
        .await;
    assert_eq!(p.status, StatusCode::OK, "{}", p.body);
    assert!(p.body["entities"][&q]["labels"].is_object(), "{}", p.body);
}

/// `cache.s_maxage` (0014 §5 rule 3, §6; 03 §9.6 step 3, §10.1; 0014 A43): a deployment whose proxy cannot
/// purge by tag gives it a shorter `s-maxage`, and every public answer about subjects carries it, with
/// `stale-while-revalidate` following it down; an answer to a session stays private. Two
/// apps over one database: the second is set before its first request, as the server is.
#[tokio::test]
async fn a_deployment_sets_the_proxy_s_maxage() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _, mut alice) = instance("smaxage").await;
    let t = alice.csrf().await;
    let item = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Kept"}}}"#),
            enc(&t)
        ))
        .await;
    let q = item["entity"]["id"].as_str().expect("an item").to_string();

    let app = App::new(
        triplespace_db::scratch::pools(&database, 2),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    assert!(app.set_s_maxage(10));
    assert!(!app.set_s_maxage(20), "set once");
    let router = router_with(app, triplespace_api_rest::routes());
    let mut anonymous = Client {
        router: router.clone(),
        cookie: None,
    };
    let r = get_entity(&mut anonymous, &q, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.headers[header::CACHE_CONTROL],
        "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
    );
    // An answer about no one target takes the deployment's value where it is under the
    // default, and is never kept longer than the default (0127 §1, A5, A8; 03 §10.4).
    let r = anonymous
        .send("GET", "/w/rest.php/triplespace/v0/version", None, None, &[])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.headers[header::CACHE_CONTROL],
        "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
    );
    // A session's answer is private, whatever the proxy keeps.
    let mut session = Client {
        router,
        cookie: alice.cookie.clone(),
    };
    let r = get_entity(&mut session, &q, None).await;
    assert_eq!(r.headers[header::CACHE_CONTROL], "private, no-cache");
}

/// 0117 A6 (09 §6.3): a rollback's default summary is kept in the log for every reader,
/// so it names neither the author reverted nor the author restored to where that name is
/// hidden, even when the one rolling back may read it.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_summary_names_no_hidden_user() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("rollbackhidden").await;
    // Alice may see the hidden name, and still writes no summary that names it.
    grant(&app, "Alice", "suppress").await;
    let mut mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let t = enc(&alice.csrf().await);
    let mt = enc(&mallory.csrf().await);
    let ct = enc(&carol.csrf().await);
    let rt = enc(
        alice.api("action=query&meta=tokens&type=rollback").await["query"]["tokens"]
            ["rollbacktoken"]
            .as_str()
            .unwrap(),
    );
    // Mallory edits after Alice on one page, and is followed by Carol on another.
    alice
        .api_post(&format!(
            "action=edit&title=Project:Hid&text=One.&token={t}"
        ))
        .await;
    mallory
        .api_post(&format!(
            "action=edit&title=Project:Hid&text=Two.&token={mt}"
        ))
        .await;
    mallory
        .api_post(&format!(
            "action=edit&title=Project:Back&text=One.&token={mt}"
        ))
        .await;
    carol
        .api_post(&format!(
            "action=edit&title=Project:Back&text=Two.&token={ct}"
        ))
        .await;
    let r = alice
        .api_post(&format!("action=block&user=Mallory&hidename=1&token={t}"))
        .await;
    assert_eq!(r["block"]["hidename"], true, "{r}");

    let summary = |title: &'static str| {
        let mut anon = Client {
            router: anon.router.clone(),
            cookie: None,
        };
        async move {
            let v = anon
                .api(&format!(
                    "action=query&prop=revisions&titles={title}&rvprop=comment&rvlimit=1"
                ))
                .await;
            v["query"]["pages"][0]["revisions"][0]["comment"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        }
    };
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Hid&user=Mallory&token={rt}"
        ))
        .await;
    assert!(r["error"].is_null(), "{r}");
    let comment = summary("Project:Hid").await;
    assert_eq!(
        comment,
        "Reverted edits by a hidden user to last revision by [[User:Alice|Alice]]"
    );
    let r = alice
        .api_post(&format!(
            "action=rollback&title=Project:Back&user=Carol&token={rt}"
        ))
        .await;
    assert!(r["error"].is_null(), "{r}");
    let comment = summary("Project:Back").await;
    assert_eq!(
        comment,
        "Reverted edits by [[Special:Contributions/Carol|Carol]] ([[User talk:Carol|talk]]) to the last revision by another user"
    );
    let v = anon
        .api("action=query&prop=revisions&titles=Project:Hid%7CProject:Back&rvprop=comment")
        .await;
    assert!(!v.to_string().contains("Mallory"), "{v}");
}
