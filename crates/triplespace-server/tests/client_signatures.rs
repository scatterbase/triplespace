//! Client signatures on the write path (01 §2.4; 07 §5.4; ADR 0015 §1; ADR 0024 §4, §8),
//! end to end over a real database: an operator registers a subsidiary's signing key,
//! which becomes a `scatter:v0/key` record, a row of `view.signing_key` and a
//! `key/register` log event; the subsidiary signs an entity write with
//! `triplespace-client`, and the record carries the signature, which a third party
//! verifies from the record route alone; a signature over other bytes, by an unregistered
//! key, by another account's key or by a revoked key is refused with `ts-bad-signature`
//! and appends nothing; a key another account holds is not registered for a second one,
//! and signs only for the first (0024 A32); and under `signing.require_for_bot` an
//! unsigned write by a subsidiary is refused with `ts-signature-required` while a
//! person's is not.
//! Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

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
use triplespace_cli::instance;
use triplespace_client::{Client as SiteClient, ServiceTransport};

const DB: &str = "tsclientsig_test";
const HOST: &str = "librarybase.org";
const TENANT: &str = "lbwiki";
const REST: &str = "/w/rest.php/triplespace/v0";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database() -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = &triplespace_db::scratch::name(DB);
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
    triplespace_db::scratch::drop_at_thread_end(db);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{db}"))
        .unwrap()
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A client with one session cookie.
struct Client {
    router: Router,
    cookie: Option<String>,
    bearer: Option<String>,
}

struct Reply {
    status: StatusCode,
    body: Value,
    text: String,
}

impl Client {
    async fn send(
        &mut self,
        method: &str,
        uri: &str,
        content_type: Option<&str>,
        body: Option<String>,
        extra: &[(header::HeaderName, String)],
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("https://{HOST}"));
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        if let Some(ct) = content_type {
            req = req.header(header::CONTENT_TYPE, ct);
        }
        for (name, value) in extra {
            req = req.header(name, value);
        }
        let mut req = req.body(body.map_or_else(Body::empty, Body::from)).unwrap();
        if let Some(b) = &self.bearer {
            req.headers_mut().insert(
                header::AUTHORIZATION,
                format!("Bearer {b}").parse().unwrap(),
            );
        }
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        for sc in headers.get_all(header::SET_COOKIE) {
            if let Some(v) = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
            {
                self.cookie = (!v.is_empty()).then(|| v.to_string());
            }
        }
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply { status, body, text }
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

    /// A write with the session's CSRF token.
    async fn write(&mut self, method: &str, path: &str, mut body: Value) -> Reply {
        let token = self.csrf().await;
        body["token"] = json!(token);
        self.rest(method, path, Some(body)).await
    }

    /// `action=login` with a bot password; the answer's `result`.
    async fn bot_login(&mut self, lgname: &str, password: &str) -> Value {
        let t = self.api("action=query&meta=tokens&type=login").await;
        let token = t["query"]["tokens"]["logintoken"]
            .as_str()
            .unwrap()
            .to_string();
        self.api_post(&format!(
            "action=login&lgname={}&lgpassword={}&lgtoken={}",
            enc(lgname),
            enc(password),
            enc(&token)
        ))
        .await["login"]
            .clone()
    }
}

/// The headers a client call forwards: the tenant's host and the session.
fn incoming(c: &Client) -> triplespace_client::Incoming {
    let mut h = axum::http::HeaderMap::new();
    h.insert(header::HOST, HOST.parse().unwrap());
    h.insert(header::ORIGIN, format!("https://{HOST}").parse().unwrap());
    if let Some(cookie) = &c.cookie {
        h.insert(
            header::COOKIE,
            format!("triplespace_session={cookie}").parse().unwrap(),
        );
    }
    triplespace_client::Incoming::new(&h, Some(SocketAddr::from(([203, 0, 113, 9], 50000))))
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap()
}

/// How many records the tenant's `local` partition holds for an entity.
async fn revisions(db: &triplespace_db::pool::Pools, id: &str) -> i64 {
    db.server
        .get()
        .await
        .unwrap()
        .query_one(
            "SELECT count(*) FROM log.record r JOIN log.partition p USING (partition)
             WHERE p.tenant = $1 AND p.name = 'local' AND r.key = $2",
            &[&TENANT, &id],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_subsidiary_signs_its_writes() {
    use triplespace_client::signing::parts;
    use triplespace_client::{Signer, WriteSignature};

    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tsclientsig-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: Some("Library Base".into()),
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec![],
        adopt: None,
        owner: Some(7),
        owner_name: "Alice".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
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
    // The credentials an issuer uploads (25 §4.3).
    let blobs = std::env::temp_dir().join(format!("ts-client-signatures-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&blobs);
    std::fs::create_dir_all(&blobs).unwrap();
    app.set_blobs(scatter_blob::BlobStore::filesystem(&blobs).unwrap());
    let api = router_with(app.clone(), triplespace_api_rest::routes());
    let db = triplespace_db::scratch::pools(&database, 2);
    let sdk = SiteClient::new(ServiceTransport::new(api.clone()));
    let mut alice = Client {
        router: api.clone(),
        cookie: None,
        bearer: None,
    };
    let tokens = alice.api("action=query&meta=tokens&type=login").await;
    let login = tokens["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = alice
        .api_post(&format!(
            "action=clientlogin&username=Alice&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(&login)
        ))
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");

    // An item to write to, and two subsidiaries, each with an API key.
    let token = alice.csrf().await;
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Award"}}}"#),
            enc(&token)
        ))
        .await;
    let item = made["entity"]["id"].as_str().expect("an item").to_string();
    let mut secrets = Vec::new();
    for name in ["IssuerOne", "IssuerTwo"] {
        let r = alice
            .write("POST", "/account/subsidiaries", json!({"name": name}))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        let r = alice
            .write(
                "POST",
                &format!("/account/subsidiaries/{name}/keys"),
                json!({"label": "issuer", "grants": ["editentity", "createeditmovepage"], "expires_days": 1}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        secrets.push(r.body["issued"]["secret"].as_str().unwrap().to_string());
    }

    // 07 §5.4: the operator registers the public half; the private half stays here.
    let signer = Signer::from_seed(&[5; 32]);
    let token = alice.csrf().await;
    let r = alice
        .rest(
            "POST",
            "/account/subsidiaries/IssuerOne/signing-keys",
            Some(json!({"public_key": "bm90IGEga2V5", "token": token})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-bad-key", "{}", r.body);
    let r = alice
        .rest(
            "POST",
            "/account/subsidiaries/IssuerOne/signing-keys",
            Some(json!({"public_key": b64(&signer.public_key())})),
        )
        .await;
    assert_eq!(r.body["code"], "badtoken", "{}", r.body);
    let registered = sdk
        .register_signing_key(
            &incoming(&alice),
            "IssuerOne",
            &signer.public_key(),
            None,
            &token,
        )
        .await
        .unwrap()
        .expect("registered");
    assert_eq!(registered["registered"]["key_id"], signer.key_id().as_str());
    assert_eq!(registered["registered"]["alg"], "ed25519");
    let bot_actor = registered["registered"]["actor"]["key"]
        .as_str()
        .unwrap()
        .to_string();
    let listed = sdk
        .signing_keys(&incoming(&alice), "IssuerOne")
        .await
        .unwrap()
        .expect("listed");
    let keys = listed["signing_keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1, "{listed}");
    assert_eq!(keys[0]["key_id"], signer.key_id().as_str());
    assert_eq!(keys[0]["public_key"], b64(&signer.public_key()));
    assert!(keys[0]["revoked"].is_null() && keys[0]["valid_until"].is_null());
    // The registration is a `key/register` log event on the subsidiary (16 §2.3).
    let log = alice
        .api("action=query&list=logevents&letype=key&leprop=type|title|user|details")
        .await;
    let events = log["query"]["logevents"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{log}");
    assert_eq!(events[0]["action"], "register", "{log}");
    assert_eq!(events[0]["user"], "Alice", "{log}");
    // A subsidiary registers no key of its own: the routes are its operator's.
    let mut one = Client {
        router: api.clone(),
        cookie: None,
        bearer: None,
    };
    let answer = one.bot_login("IssuerOne@issuer", &secrets[0]).await;
    assert_eq!(answer["result"], "Success", "{answer}");
    let r = one
        .rest("GET", "/account/subsidiaries/IssuerOne/signing-keys", None)
        .await;
    assert_eq!(r.body["code"], "ts-not-primary", "{}", r.body);

    // 01 §2.4: the subsidiary signs the record its write appends. The content is the
    // change set's operation, which the client states itself; the comment the summary.
    let data = json!({"descriptions": {"en": {"language": "en", "value": "signed by its issuer"}}});
    let content = json!({"op": "add", "id": item, "descriptions": {"en": "signed by its issuer"}});
    let summary = "award recorded";
    let signature = signer.sign(&content, Some(summary)).unwrap();
    let before = revisions(&db, &item).await;

    // A signature over other bytes (another summary) is refused, and the refusal names
    // the parts the server would have appended, which are the ones stated above.
    let token = one.csrf().await;
    let tampered = signer.sign(&content, Some("another summary")).unwrap();
    let refused = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &data,
            Some(summary),
            &[tampered],
            &token,
        )
        .await
        .unwrap()
        .expect_err("a signature over another comment");
    assert_eq!(refused.code, "ts-bad-signature", "{refused:?}");
    let expected = refused
        .expected
        .expect("the parts the signature had to cover");
    let ours = parts(&content, Some(summary)).unwrap();
    assert_eq!(
        (expected.content.clone(), expected.comment.clone()),
        ours,
        "the server would append {}",
        scatter_log::cbor::decode(&expected.content)
            .unwrap()
            .to_json()
            .unwrap()
    );
    // So is the right signature beside other content, a key nobody registered, and a
    // malformed parameter; none appends anything.
    let other = json!({"descriptions": {"en": {"language": "en", "value": "something else"}}});
    let refused = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &other,
            Some(summary),
            std::slice::from_ref(&signature),
            &token,
        )
        .await
        .unwrap()
        .expect_err("a signature beside other content");
    assert_eq!(refused.code, "ts-bad-signature", "{refused:?}");
    let stranger = Signer::from_seed(&[6; 32]);
    let refused = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &data,
            Some(summary),
            &[stranger.sign(&content, Some(summary)).unwrap()],
            &token,
        )
        .await
        .unwrap()
        .expect_err("an unregistered key");
    assert_eq!(refused.code, "ts-bad-signature", "{refused:?}");
    assert!(
        refused.info.contains("no current signing key"),
        "{refused:?}"
    );
    // 0129 §2; 22 §1.2 rule 14: the right signature naming its key in another spelling
    // names no key, and is refused as an unknown key is.
    let respelled = WriteSignature {
        key: signature.key.to_uppercase(),
        sig: signature.sig,
    };
    assert_ne!(respelled.key, signature.key);
    let refused = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &data,
            Some(summary),
            &[respelled],
            &token,
        )
        .await
        .unwrap()
        .expect_err("a key ID in another spelling");
    assert_eq!(refused.code, "ts-bad-signature", "{refused:?}");
    assert!(
        refused.info.contains("no current signing key"),
        "{refused:?}"
    );
    let r = one
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&ts-signature=nonsense&token={}",
            enc(&data.to_string()),
            enc(&token)
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-bad-signature", "{r}");
    // Two signatures for a write of one record: a signature covers one record.
    let refused = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &data,
            Some(summary),
            &[signature.clone(), signature.clone()],
            &token,
        )
        .await
        .unwrap()
        .expect_err("two signatures for one record");
    assert_eq!(refused.code, "ts-bad-signature", "{refused:?}");
    assert_eq!(revisions(&db, &item).await, before, "nothing was appended");

    // The signed write is accepted, and its record carries the signature.
    let saved = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &data,
            Some(summary),
            std::slice::from_ref(&signature),
            &token,
        )
        .await
        .unwrap()
        .expect("the signed write");
    assert_eq!(saved["success"], 1, "{saved}");
    assert_eq!(
        saved["entity"]["descriptions"]["en"]["value"], "signed by its issuer",
        "{saved}"
    );
    assert_eq!(revisions(&db, &item).await, before + 1);

    // 07 §5.4: a third party checks it from the record route alone: the parts as they
    // were appended, the signature, and the public key the key ID is the hash of.
    let admin = db.server.get().await.unwrap();
    let row = admin
        .query_one(
            "SELECT r.partition, r.\"offset\" FROM log.record r
             JOIN log.partition p USING (partition)
             WHERE p.tenant = $1 AND p.name = 'local' ORDER BY r.\"offset\" DESC LIMIT 1",
            &[&TENANT],
        )
        .await
        .unwrap();
    let (partition, offset): (i64, i64) = (row.get(0), row.get(1));
    // Partition IDs are 64 random bits, which the database keeps signed.
    let partition = u64::from_ne_bytes(partition.to_ne_bytes());
    let record = alice
        .rest("GET", &format!("/record/{partition}/{offset}"), None)
        .await;
    assert_eq!(record.status, StatusCode::OK, "{}", record.text);
    let stored = &record.body["signature"];
    assert_eq!(stored["key"], signer.key_id().as_str(), "{}", record.body);
    assert_eq!(stored["alg"], "ed25519");
    assert_eq!(
        unb64(stored["sig"].as_str().unwrap()),
        signature.sig.to_vec()
    );
    {
        use ed25519_dalek::Verifier as _;
        let whole =
            scatter_log::record::Record::decode(&unb64(record.body["record"].as_str().unwrap()))
                .unwrap();
        let body = whole.body();
        let preimage = scatter_log::hash::signature_preimage(
            body.content().bytes().unwrap(),
            body.comment().bytes().unwrap(),
        );
        let public = unb64(keys[0]["public_key"].as_str().unwrap());
        assert_eq!(
            scatter_zbase32::KeyId::of(&public).as_str(),
            stored["key"].as_str().unwrap()
        );
        ed25519_dalek::VerifyingKey::from_bytes(&<[u8; 32]>::try_from(public).unwrap())
            .unwrap()
            .verify(
                &preimage,
                &ed25519_dalek::Signature::from_slice(&unb64(stored["sig"].as_str().unwrap()))
                    .unwrap(),
            )
            .unwrap();
        let attestation = body.attestation().value().unwrap().unwrap();
        assert_eq!(
            attestation.get("actor").and_then(|a| a.as_text()),
            Some(bot_actor.as_str())
        );
    }

    // A key signs for the account it is registered to, and no other.
    let mut two = Client {
        router: api.clone(),
        cookie: None,
        bearer: None,
    };
    let answer = two.bot_login("IssuerTwo@issuer", &secrets[1]).await;
    assert_eq!(answer["result"], "Success", "{answer}");
    let token_two = two.csrf().await;
    let data2 = json!({"descriptions": {"fr": {"language": "fr", "value": "signé"}}});
    let content2 = json!({"op": "add", "id": item, "descriptions": {"fr": "signé"}});
    let refused = sdk
        .edit_entity_signed(
            &incoming(&two),
            &item,
            &data2,
            None,
            &[signer.sign(&content2, None).unwrap()],
            &token_two,
        )
        .await
        .unwrap()
        .expect_err("another account's key");
    assert_eq!(refused.code, "ts-bad-signature", "{refused:?}");
    // 0129 §1 (A5): the account holds no row for the key, and the refusal says whose it is.
    assert!(refused.info.contains("another account"), "{refused:?}");

    // 0024 A32: nor does registering the same public key make it the other account's,
    // which would let IssuerTwo replay what IssuerOne signed as its own.
    let token = alice.csrf().await;
    let (code, _) = sdk
        .register_signing_key(
            &incoming(&alice),
            "IssuerTwo",
            &signer.public_key(),
            None,
            &token,
        )
        .await
        .unwrap()
        .expect_err("a key another account holds");
    assert_eq!(code, "ts-signing-key-taken");
    let listed = sdk
        .signing_keys(&incoming(&alice), "IssuerTwo")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(listed["signing_keys"], json!([]), "{listed}");
    // 0129 §1; 22 §1.2 rule 13: the table itself holds a key to one account. A copy
    // written into the projection by hand is refused by its unique index, and the key
    // still signs for the account that registered it, and for no other.
    let two_actor: String = admin
        .query_one(
            "SELECT actor_key FROM view.actor WHERE name = 'IssuerTwo'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let copied = admin
        .execute(
            "INSERT INTO view.signing_key
               (tenant, actor_key, key_id, alg, public_key, valid_from, valid_until,
                revoked_at, registered, \"offset\")
             SELECT tenant, $1, key_id, alg, public_key, valid_from, valid_until, revoked_at,
                    registered + 1000, \"offset\" + 1000
             FROM view.signing_key WHERE tenant = $2 AND key_id = $3",
            &[&two_actor, &TENANT, &signer.key_id().as_str()],
        )
        .await
        .expect_err("a second owner of one key");
    assert_eq!(
        copied.code(),
        Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION),
        "{copied}"
    );
    let holders: Vec<String> = admin
        .query(
            "SELECT actor_key FROM view.signing_key WHERE tenant = $1 AND key_id = $2",
            &[&TENANT, &signer.key_id().as_str()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(holders.len(), 1, "{holders:?}");
    assert_ne!(holders[0], two_actor);
    let refused = sdk
        .edit_entity_signed(
            &incoming(&two),
            &item,
            &data2,
            None,
            &[signer.sign(&content2, None).unwrap()],
            &token_two,
        )
        .await
        .unwrap()
        .expect_err("a key another account registered first");
    assert_eq!(refused.code, "ts-bad-signature", "{refused:?}");
    assert!(refused.info.contains("another account"), "{refused:?}");

    // A signature is never required by default (07 §5.4): the unsigned write goes in.
    let r = two
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&token={}",
            enc(&data2.to_string()),
            enc(&token_two)
        ))
        .await;
    assert_eq!(r["success"], 1, "{r}");

    // `signing.require_for_bot`: a subsidiary's unsigned write is refused; a signed one
    // and a person's are not.
    let token = alice.csrf().await;
    let base = alice.rest("GET", "/settings", None).await.body["base"].clone();
    let r = alice
        .rest(
            "PATCH",
            "/settings",
            Some(json!({"set": {"signing.require_for_bot": true}, "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let data3 = json!({"descriptions": {"de": {"language": "de", "value": "unterschrieben"}}});
    let content3 = json!({"op": "add", "id": item, "descriptions": {"de": "unterschrieben"}});
    let r = two
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&token={}",
            enc(&data3.to_string()),
            enc(&token_two)
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-signature-required", "{r}");
    let token_one = one.csrf().await;
    let saved = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &data3,
            None,
            &[signer.sign(&content3, None).unwrap()],
            &token_one,
        )
        .await
        .unwrap()
        .expect("signed, under the requirement");
    assert_eq!(saved["success"], 1, "{saved}");
    let r = alice
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&token={}",
            enc(r#"{"aliases":{"en":[{"language":"en","value":"Prize"}]}}"#),
            enc(&token)
        ))
        .await;
    assert_eq!(r["success"], 1, "a person signs nothing: {r}");

    // 0122 §9, A18; 25 §4.3: an issuer's refusal of a credential request is its own
    // record. The issuer composes the event and signs it with the comment; the server
    // appends those bytes or refuses, and under `signing.require_for_bot` takes no
    // unsigned one from a subsidiary.
    let base = alice.rest("GET", "/settings", None).await.body["base"].clone();
    let r = alice
        .rest(
            "PATCH",
            "/settings",
            Some(json!({"set": {"credentials.registry": true}, "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let rights = alice.api("action=query&meta=tokens&type=userrights").await["query"]["tokens"]
        ["userrightstoken"]
        .as_str()
        .unwrap()
        .to_string();
    for (user, group) in [
        ("Alice", "credential-staff"),
        ("IssuerOne", "credential-issuer"),
    ] {
        let r = alice
            .api_post(&format!(
                "action=userrights&user={user}&add={group}&token={}",
                enc(&rights)
            ))
            .await;
        assert_eq!(r["error"], Value::Null, "{r}");
    }
    let r = alice
        .write(
            "POST",
            "/credential/requests",
            json!({"act": "award", "achievement": "Q12", "holder": "Nobody",
                "name": "No One", "name_source": "self"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let filed = r.body["request"].clone();
    let refusal_path = format!(
        "/credential/requests/{}/refusal",
        filed["id"].as_str().unwrap()
    );
    let r = one
        .write(
            "POST",
            &refusal_path,
            json!({"reason": "ts-credential-recipient"}),
        )
        .await;
    assert_eq!(r.body["code"], "ts-signature-required", "{}", r.body);
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros(),
    )
    .unwrap();
    let event = |reason: &str, time: u64| {
        json!({"type": "credential", "action": "refuse", "time": time,
            "target": {"kind": "record", "partition": filed["partition"], "offset": filed["offset"]},
            "params": {"reason": reason}})
    };
    let refuse = |reason: &str, time: u64, signed: &Value| {
        json!({"reason": reason, "comment": "No such holder", "time": time,
            "ts-signature": signer.sign(signed, Some("No such holder")).unwrap().to_json()})
    };
    // A signature over another reason than the one sent covers other bytes.
    let other = event("ts-credential-name", now);
    let r = one
        .write(
            "POST",
            &refusal_path,
            refuse("ts-credential-recipient", now, &other),
        )
        .await;
    assert_eq!(r.body["code"], "ts-bad-signature", "{}", r.body);
    // The time is the issuer's, and near the server's.
    let stale = now - 3_600_000_000;
    let r = one
        .write(
            "POST",
            &refusal_path,
            refuse(
                "ts-credential-recipient",
                stale,
                &event("ts-credential-recipient", stale),
            ),
        )
        .await;
    assert_eq!(
        r.body["code"], "ts-credential-request-invalid",
        "{}",
        r.body
    );
    let good = event("ts-credential-recipient", now);
    let r = one
        .write(
            "POST",
            &refusal_path,
            refuse("ts-credential-recipient", now, &good),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["refused"], true, "{}", r.body);
    let r = one
        .write(
            "POST",
            &refusal_path,
            refuse("ts-credential-recipient", now, &good),
        )
        .await;
    assert_eq!(r.body["refused"], false, "answered already: {}", r.body);
    // The refusal in the log carries the issuer's signature and the issuer's time.
    let rows = db
        .server
        .get()
        .await
        .unwrap()
        .query(
            "SELECT header, body FROM log.record WHERE key = $1 ORDER BY \"offset\"",
            &[&format!("credential:{}", filed["id"].as_str().unwrap())],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "the request and its refusal");
    {
        use ed25519_dalek::Verifier as _;
        let body = scatter_log::body::Body::decode(rows[1].get::<_, &[u8]>(1)).unwrap();
        let attestation = body.attestation().value().unwrap().unwrap();
        assert_eq!(
            attestation.get("actor").and_then(|a| a.as_text()),
            Some(bot_actor.as_str())
        );
        let stored = attestation.get("signature").expect("signed");
        assert_eq!(
            stored.get("key").and_then(|k| k.as_text()),
            Some(signer.key_id().as_str())
        );
        let preimage = scatter_log::hash::signature_preimage(
            body.content().bytes().unwrap(),
            body.comment().bytes().unwrap(),
        );
        ed25519_dalek::VerifyingKey::from_bytes(&signer.public_key())
            .unwrap()
            .verify(
                &preimage,
                &ed25519_dalek::Signature::from_slice(
                    stored.get("sig").and_then(|s| s.as_bytes()).unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
        let content = body.content().value().unwrap().unwrap().to_json().unwrap();
        assert_eq!(content, good, "the bytes appended are the issuer's");
    }

    // Rotation: a second key beside the first (`key/rotate`), then the first revoked
    // (`key/revoke`). The revoked key verifies nothing new and stays resolvable.
    let next = Signer::from_seed(&[8; 32]);
    let token = alice.csrf().await;
    sdk.register_signing_key(
        &incoming(&alice),
        "IssuerOne",
        &next.public_key(),
        Some(30),
        &token,
    )
    .await
    .unwrap()
    .expect("the second key");
    sdk.revoke_signing_key(
        &incoming(&alice),
        "IssuerOne",
        signer.key_id().as_str(),
        &token,
    )
    .await
    .unwrap()
    .expect("revoked");
    let (code, _) = sdk
        .revoke_signing_key(&incoming(&alice), "IssuerOne", "nosuchkey", &token)
        .await
        .unwrap()
        .expect_err("no such key");
    assert_eq!(code, "ts-no-signing-key");
    // 0129 §2; 22 §1.2 rule 14: a key ID nobody registered, and another spelling of the
    // one just revoked, are no key of the subsidiary's, as text that is no key ID is.
    for no_key in [
        scatter_zbase32::KeyId::of(&[9; 32]).to_string(),
        signer.key_id().as_str().to_uppercase(),
    ] {
        let (code, _) = sdk
            .revoke_signing_key(&incoming(&alice), "IssuerOne", &no_key, &token)
            .await
            .unwrap()
            .expect_err("no such key");
        assert_eq!(code, "ts-no-signing-key", "{no_key}");
    }
    let (code, _) = sdk
        .register_signing_key(
            &incoming(&alice),
            "IssuerOne",
            &signer.public_key(),
            None,
            &token,
        )
        .await
        .unwrap()
        .expect_err("a revoked key is not registered again");
    assert_eq!(code, "ts-signing-key-revoked");
    let listed = sdk
        .signing_keys(&incoming(&alice), "IssuerOne")
        .await
        .unwrap()
        .unwrap();
    let keys = listed["signing_keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2, "{listed}");
    assert_eq!(keys[0]["key_id"], signer.key_id().as_str());
    assert!(keys[0]["revoked"].is_u64(), "{listed}");
    assert_eq!(keys[0]["public_key"], b64(&signer.public_key()));
    assert!(
        keys[1]["revoked"].is_null() && keys[1]["valid_until"].is_u64(),
        "{listed}"
    );
    let log = alice
        .api("action=query&list=logevents&letype=key&ledir=newer&leprop=type")
        .await;
    let actions: Vec<&str> = log["query"]["logevents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert_eq!(actions, ["register", "rotate", "revoke"], "{log}");

    let data4 = json!({"descriptions": {"es": {"language": "es", "value": "firmado"}}});
    let content4 = json!({"op": "add", "id": item, "descriptions": {"es": "firmado"}});
    let token_one = one.csrf().await;
    let refused = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &data4,
            None,
            &[signer.sign(&content4, None).unwrap()],
            &token_one,
        )
        .await
        .unwrap()
        .expect_err("the revoked key");
    assert_eq!(refused.code, "ts-bad-signature", "{refused:?}");
    let saved = sdk
        .edit_entity_signed(
            &incoming(&one),
            &item,
            &data4,
            None,
            &[next.sign(&content4, None).unwrap()],
            &token_one,
        )
        .await
        .unwrap()
        .expect("the new key");
    assert_eq!(saved["success"], 1, "{saved}");
    assert!(WriteSignature::param(&[signature]).contains(signer.key_id().as_str()));

    // 07 §5.4; 0024 A33, A34: a signed create is made under an ID the client reserved.
    let r = one
        .write(
            "POST",
            "/entities/reserve",
            json!({"type": "item", "count": 51}),
        )
        .await;
    assert_eq!(r.body["code"], "ts-reservation-count", "{}", r.body);
    let r = one
        .rest("POST", "/entities/reserve", Some(json!({"type": "item"})))
        .await;
    assert_eq!(r.body["code"], "badtoken", "{}", r.body);
    let r = one
        .write(
            "POST",
            "/entities/reserve",
            json!({"type": "item", "count": 2}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["expires"].is_string(), "{}", r.body);
    let ids: Vec<String> = r.body["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2, "{}", r.body);
    let create = |id: &str, label: &str, signature: Option<&WriteSignature>, token: &str| {
        let data = json!({"labels": {"en": {"language": "en", "value": label}}});
        let mut form = format!(
            "action=wbeditentity&new=item&id={id}&data={}&token={}",
            enc(&data.to_string()),
            enc(token)
        );
        if let Some(s) = signature {
            form.push_str("&ts-signature=");
            form.push_str(&enc(&WriteSignature::param(std::slice::from_ref(s))));
        }
        form
    };
    // Another account does not create under it, nor does anyone under an ID nobody
    // reserved; an ID of another type is no ID for the create.
    let mut two = Client {
        router: api.clone(),
        cookie: None,
        bearer: None,
    };
    let answer = two.bot_login("IssuerTwo@issuer", &secrets[1]).await;
    assert_eq!(answer["result"], "Success", "{answer}");
    let token_two = two.csrf().await;
    let refused = two
        .api_post(&create(&ids[0], "Taken", None, &token_two))
        .await;
    assert_eq!(refused["error"]["code"], "ts-id-not-reserved", "{refused}");
    let token_one = one.csrf().await;
    let refused = one
        .api_post(&create("Q999999", "Free", None, &token_one))
        .await;
    assert_eq!(refused["error"]["code"], "ts-id-not-reserved", "{refused}");
    let refused = one
        .api_post(&create("P7", "Property", None, &token_one))
        .await;
    assert_eq!(refused["error"]["code"], "param-illegal", "{refused}");
    // The client states the whole record, its ID included, and signs it: a create's
    // content is the entity in whole, empty members and all. A signature
    // that does not verify leaves the reservation as it was.
    let content = json!({
        "op": "create",
        "id": ids[0],
        "entity": {
            "id": ids[0],
            "type": "item",
            "labels": {"en": {"language": "en", "value": "Signed award"}},
            "descriptions": {},
            "aliases": {},
            "claims": {},
            "sitelinks": {}
        }
    });
    let wrong = next.sign(&content, Some("not the summary")).unwrap();
    let refused = one
        .api_post(&create(&ids[0], "Signed award", Some(&wrong), &token_one))
        .await;
    assert_eq!(refused["error"]["code"], "ts-bad-signature", "{refused}");
    let expected = unb64(refused["error"]["expected"]["content"].as_str().unwrap());
    assert_eq!(
        expected,
        parts(&content, None).unwrap().0,
        "the server would append {}",
        scatter_log::cbor::decode(&expected)
            .unwrap()
            .to_json()
            .unwrap()
    );
    let valid = next.sign(&content, None).unwrap();
    let made = one
        .api_post(&create(&ids[0], "Signed award", Some(&valid), &token_one))
        .await;
    assert_eq!(made["success"], 1, "{made}");
    assert_eq!(made["entity"]["id"], ids[0].as_str(), "{made}");
    assert_eq!(revisions(&db, &ids[0]).await, 1);
    // Once: the reservation went with the create.
    let again = one
        .api_post(&create(&ids[0], "Signed award", Some(&valid), &token_one))
        .await;
    assert_eq!(again["error"]["code"], "ts-id-not-reserved", "{again}");
    assert_eq!(revisions(&db, &ids[0]).await, 1);
    // A reserved ID serves an unsigned create too, and the sequence goes on past both.
    // The subsidiary's own must be signed here, so its operator makes this one.
    let r = alice
        .write("POST", "/entities/reserve", json!({"type": "item"}))
        .await;
    let hers = r.body["ids"][0].as_str().expect("an ID").to_owned();
    let token_alice = alice.csrf().await;
    let made = alice
        .api_post(&create(&hers, "Unsigned", None, &token_alice))
        .await;
    assert_eq!(made["entity"]["id"], hers.as_str(), "{made}");
    let number = |id: &str| id[1..].parse::<u64>().unwrap();
    let minted = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Minted"}}}"#),
            enc(&token_alice)
        ))
        .await;
    assert!(
        number(minted["entity"]["id"].as_str().unwrap()) > number(&hers),
        "{minted}"
    );
    // A lapsed reservation is none.
    let r = one
        .write("POST", "/entities/reserve", json!({"type": "item"}))
        .await;
    let lapsed = r.body["ids"][0].as_str().unwrap().to_owned();
    db.server
        .get()
        .await
        .unwrap()
        .execute(
            "UPDATE ops.entity_reservation SET expires = now() - interval '1 second' WHERE entity_id = $1",
            &[&lapsed],
        )
        .await
        .unwrap();
    let refused = one
        .api_post(&create(&lapsed, "Late", None, &token_one))
        .await;
    assert_eq!(refused["error"]["code"], "ts-id-not-reserved", "{refused}");

    // 0024 A36; 0122 A17; 25 §4.3: a pending request to award holds its award's ID for
    // the registry's issuers. An issuer creates under it with no reservation of its own;
    // no one else does, and a refused request holds nothing.
    let ask = json!({"act": "award", "achievement": "Q12", "holder": "Nobody",
        "name": "No One", "name_source": "self"});
    let r = alice
        .write("POST", "/credential/requests", ask.clone())
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let award = r.body["request"]["award"].as_str().unwrap().to_owned();
    let refused = two
        .api_post(&create(&award, "Award", None, &token_two))
        .await;
    assert_eq!(
        refused["error"]["code"], "ts-id-not-reserved",
        "a subsidiary that is no issuer: {refused}"
    );
    let refused = alice
        .api_post(&create(&award, "Award", None, &token_alice))
        .await;
    assert_eq!(
        refused["error"]["code"], "ts-id-not-reserved",
        "staff file requests and write no awards: {refused}"
    );
    let entity = |id: &str| {
        json!({"op": "create", "id": id, "entity": {"id": id, "type": "item",
            "labels": {"en": {"language": "en", "value": "Award"}},
            "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": {}}})
    };
    let proof = next.sign(&entity(&award), None).unwrap();
    let made = one
        .api_post(&create(&award, "Award", Some(&proof), &token_one))
        .await;
    assert_eq!(made["success"], 1, "{made}");
    assert_eq!(made["entity"]["id"], award.as_str(), "{made}");
    // Once: the ID has a record now, and an issuer that comes second is told the
    // request is awarded (0122 A20).
    let again = one
        .api_post(&create(&award, "Award", Some(&proof), &token_one))
        .await;
    assert_eq!(again["error"]["code"], "ts-credential-awarded", "{again}");
    assert_eq!(again["error"]["id"], award.as_str(), "{again}");
    assert_eq!(revisions(&db, &award).await, 1);
    // 0122 §10, §12; 25 §5.2: the registry's issuer profile lists the key in force,
    // each key resolves as a Multikey, the revoked one included, and an achievement is
    // served from its item. Anyone reads them.
    let mut reader = Client {
        router: api.clone(),
        cookie: None,
        bearer: None,
    };
    let profile = reader.rest("GET", "/credential/issuer", None).await;
    assert_eq!(profile.status, StatusCode::OK, "{}", profile.text);
    // Every IRI a document carries is where its route is served.
    let base = format!("https://{HOST}{REST}");
    assert_eq!(
        profile.body["id"],
        format!("{base}/credential/issuer").as_str()
    );
    assert_eq!(profile.body["type"], json!(["Profile"]));
    let methods = profile.body["verificationMethod"].as_array().unwrap();
    assert_eq!(
        methods.len(),
        1,
        "the key in force, not the revoked one: {}",
        profile.body
    );
    let key_iri = format!("{base}/credential/key/{}", next.key_id());
    assert_eq!(methods[0]["id"], key_iri.as_str(), "{}", profile.body);
    assert_eq!(methods[0]["type"], "Multikey");
    assert_eq!(methods[0]["controller"], profile.body["id"]);
    let public = triplespace_credentials::multibase::public_key(
        methods[0]["publicKeyMultibase"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(public.to_bytes(), next.public_key());
    let r = reader
        .rest("GET", &format!("/credential/key/{}", next.key_id()), None)
        .await;
    assert_eq!(r.body, methods[0], "{}", r.text);
    let r = reader
        .rest("GET", &format!("/credential/key/{}", signer.key_id()), None)
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "a revoked key stays resolvable: {}",
        r.text
    );
    assert!(r.body["revoked"].is_string(), "{}", r.body);
    let r = reader.rest("GET", "/credential/key/nosuchkey", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    // 0129 §2; 22 §1.2 rule 14: another spelling of a key's ID is not that key, and a key
    // ID nobody registered is none.
    for no_key in [
        next.key_id().as_str().to_uppercase(),
        scatter_zbase32::KeyId::of(&[9; 32]).to_string(),
    ] {
        let r = reader
            .rest("GET", &format!("/credential/key/{no_key}"), None)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{no_key}: {}", r.text);
        assert_eq!(r.body["code"], "ts-no-credential", "{}", r.text);
    }
    let r = reader
        .rest("GET", &format!("/credential/achievement/{award}"), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.body["id"],
        format!("{base}/credential/achievement/{award}").as_str()
    );
    assert_eq!(r.body["type"], json!(["Achievement"]));
    assert_eq!(r.body["name"], "Award");
    let r = reader
        .rest("GET", "/credential/achievement/Q999999", None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);

    // A refused request's ID is nobody's.
    let r = alice.write("POST", "/credential/requests", ask).await;
    let filed = r.body["request"].clone();
    let lost = filed["award"].as_str().unwrap().to_owned();
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros(),
    )
    .unwrap();
    let event = json!({"type": "credential", "action": "refuse", "time": now,
        "target": {"kind": "record", "partition": filed["partition"], "offset": filed["offset"]},
        "params": {"reason": "ts-credential-recipient"}});
    let r = one
        .write(
            "POST",
            &format!(
                "/credential/requests/{}/refusal",
                filed["id"].as_str().unwrap()
            ),
            json!({"reason": "ts-credential-recipient", "time": now,
                "ts-signature": next.sign(&event, None).unwrap().to_json()}),
        )
        .await;
    assert_eq!(r.body["refused"], true, "{}", r.body);
    let proof = next.sign(&entity(&lost), None).unwrap();
    let refused = one
        .api_post(&create(&lost, "Award", Some(&proof), &token_one))
        .await;
    assert_eq!(refused["error"]["code"], "ts-id-not-reserved", "{refused}");

    // 0122 §9, A21; 25 §4.2, §4.3: the issuer command, a client of the API with the
    // subsidiary's password and its signing key, carries out what is pending: it
    // refuses what fails a check, awards what passes, with the signed credential
    // uploaded under the award's ID and one signed create, and revokes.
    let mut roles = serde_json::Map::new();
    for (role, datatype) in [
        ("achievement", "wikibase-item"),
        ("recipient", "url"),
        ("recipient-name", "string"),
        ("awarded", "time"),
        ("expires", "time"),
        ("revoked", "time"),
        ("request", "external-id"),
        ("credential", "localMedia"),
        ("criteria", "url"),
        ("name-source", "string"),
        ("revocation-reason", "string"),
    ] {
        let data =
            json!({"labels": {"en": {"language": "en", "value": role}}, "datatype": datatype});
        let made = alice
            .api_post(&format!(
                "action=wbeditentity&new=property&data={}&token={}",
                enc(&data.to_string()),
                enc(&token_alice)
            ))
            .await;
        let id = made["entity"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{role}: {made}"));
        roles.insert(format!("credentials.property.{role}"), json!(id));
    }
    roles.insert("credentials.require_link".into(), json!("none"));
    roles.insert("site.name".into(), json!("Test Registry"));
    let base_now = alice.rest("GET", "/settings", None).await.body["base"].clone();
    let r = alice
        .write(
            "PATCH",
            "/settings",
            json!({"set": roles, "base": base_now}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let data = json!({"labels": {"en": {"language": "en", "value": "API Readiness"}},
        "descriptions": {"en": {"language": "en", "value": "Can use the API"}}});
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={}",
            enc(&data.to_string()),
            enc(&token_alice)
        ))
        .await;
    let achievement = made["entity"]["id"]
        .as_str()
        .expect("an achievement")
        .to_owned();
    let r = alice
        .write(
            "PATCH",
            "/account/preferences",
            json!({"set": {"credentials.name": "Alice A. Lovelace"}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let alice_key: String = db
        .server
        .get()
        .await
        .unwrap()
        .query_one("SELECT actor_key FROM view.actor WHERE name = 'Alice'", &[])
        .await
        .unwrap()
        .get(0);
    let ask = |name: &str, achievement: &str| {
        json!({"act": "award", "achievement": achievement, "holder": alice_key,
            "name": name, "name_source": "self", "expires": "2030-01-01T00:00:00Z"})
    };
    let r = alice
        .write(
            "POST",
            "/credential/requests",
            ask("Alice A. Lovelace", &achievement),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let good = r.body["request"].clone();
    let granted = good["award"].as_str().unwrap().to_owned();
    let r = alice
        .write(
            "POST",
            "/credential/requests",
            ask("Someone Else", &achievement),
        )
        .await;
    let misnamed = r.body["request"]["id"].as_str().unwrap().to_owned();
    let r = alice
        .write(
            "POST",
            "/credential/requests",
            ask("Alice A. Lovelace", "Q999999"),
        )
        .await;
    let no_achievement = r.body["request"]["id"].as_str().unwrap().to_owned();

    let session = triplespace_cli::credential::Session::new(
        SiteClient::new(ServiceTransport::new(api.clone())),
        Some(HOST),
        &format!("https://{HOST}"),
        Some(SocketAddr::from(([203, 0, 113, 9], 50000))),
    );
    // An issuer's key carries the grants its writes need: entities, pages for the file
    // pages, and uploads, another issuer's status list among them (0024 A37).
    let r = alice
        .write(
            "POST",
            "/account/subsidiaries/IssuerOne/keys",
            json!({"label": "awards", "expires_days": 1,
                "grants": ["editentity", "createeditmovepage", "uploadeditmovefile"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let password = r.body["issued"]["secret"].as_str().unwrap().to_owned();
    let mut issuer = triplespace_cli::credential::Issuer::new(session, &[8; 32]);
    issuer
        .session
        .login("IssuerOne@awards", &password)
        .await
        .unwrap();
    let clock = || {
        u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_micros(),
        )
        .unwrap()
    };
    // A proof's `created` is to the second, and a key signs from when it was registered
    // (25 §6): this test registered its key within the second.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let report = issuer.pass(clock()).await.unwrap();
    assert_eq!(report.skipped, vec![], "{report:?}");
    assert_eq!(report.awarded, vec![granted.clone()], "{report:?}");
    assert!(
        report
            .refused
            .contains(&(misnamed.clone(), "ts-credential-name"))
            && report
                .refused
                .contains(&(no_achievement.clone(), "ts-credential-achievement")),
        "{report:?}"
    );
    let place = triplespace_credentials::status::Position::of_award(&granted).unwrap();
    assert_eq!(report.lists, vec![place.list], "{report:?}");

    // The award is the item the request named, with every statement, and the registry
    // serves its credential: it does so only for one an issuer's key signed (25 §6).
    let listed = alice.rest("GET", "/credential/requests", None).await;
    let state_of = |id: &Value| {
        listed.body["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| &r["id"] == id)
            .map(|r| r["state"].clone())
    };
    assert_eq!(
        state_of(&good["id"]),
        Some(json!("awarded")),
        "{}",
        listed.body
    );
    assert_eq!(state_of(&json!(misnamed)), Some(json!("refused")));
    let served = reader
        .rest("GET", &format!("/credential/{granted}"), None)
        .await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.text);
    assert_eq!(
        served.body["credentialSubject"]["identifier"][0]["identityHash"],
        "Alice A. Lovelace"
    );
    assert_eq!(
        served.body["credentialSubject"]["achievement"]["name"],
        "API Readiness"
    );
    assert_eq!(served.body["issuer"]["name"], "Test Registry");
    assert_eq!(
        served.body["issuer"]["url"],
        format!("https://{HOST}/").as_str()
    );
    // 0122 A19 (the check before serving): the credential names its own route.
    assert_eq!(
        served.body["id"],
        format!("https://{HOST}{REST}/credential/{granted}").as_str()
    );
    assert_eq!(served.body["validUntil"], "2030-01-01T00:00:00Z");
    assert_eq!(
        served.body["description"],
        "The name was provided by the holder."
    );
    assert_eq!(
        served.body["proof"]["verificationMethod"],
        format!("https://{HOST}{REST}/credential/key/{}", next.key_id()).as_str()
    );
    assert_eq!(revisions(&db, &granted).await, 1);
    let status = reader
        .rest("GET", &format!("/credential/status/{}", place.list), None)
        .await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.text);
    let bits = triplespace_credentials::status::StatusList::of_credential(&status.body).unwrap();
    assert_eq!(bits.get(place.index), Some(false));

    // Carrying out is idempotent: a second pass finds nothing to do and signs nothing.
    let again = issuer.pass(clock()).await.unwrap();
    assert_eq!(
        again,
        triplespace_cli::credential::Report::default(),
        "{again:?}"
    );

    // A revocation: the statement on the award, and the list signed again with its bit.
    let r = alice
        .write(
            "POST",
            "/credential/requests",
            json!({"act": "revoke", "award": granted, "revocation_reason": "Issued in error"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let r = alice
        .write(
            "POST",
            "/credential/requests",
            json!({"act": "revoke", "award": achievement, "revocation_reason": "No award"}),
        )
        .await;
    let not_an_award = r.body["request"]["id"].as_str().unwrap().to_owned();
    let report = issuer.pass(clock()).await.unwrap();
    assert_eq!(report.skipped, vec![], "{report:?}");
    assert_eq!(report.revoked, vec![granted.clone()], "{report:?}");
    assert_eq!(report.refused, vec![(not_an_award, "ts-credential-award")]);
    assert_eq!(report.lists, vec![place.list], "{report:?}");
    let served = reader
        .rest("GET", &format!("/credential/{granted}?status=1"), None)
        .await;
    assert_eq!(served.body["status"], "revoked", "{}", served.text);
    let status = reader
        .rest("GET", &format!("/credential/status/{}", place.list), None)
        .await;
    let bits = triplespace_credentials::status::StatusList::of_credential(&status.body).unwrap();
    assert_eq!(bits.get(place.index), Some(true));
    assert_eq!(revisions(&db, &granted).await, 2);
    let again = issuer.pass(clock()).await.unwrap();
    assert_eq!(
        again,
        triplespace_cli::credential::Report::default(),
        "{again:?}"
    );

    // 25 §5.1, 0122 A21: once a quarter of its validity has passed the list is signed
    // again, and the revocation an earlier pass carried out stays in it. A short validity
    // makes the quarter pass within the test.
    let base_now = alice.rest("GET", "/settings", None).await.body["base"].clone();
    let r = alice
        .write(
            "PATCH",
            "/settings",
            json!({"set": {"credentials.status_validity": "PT8S"}, "base": base_now}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    let later = issuer.pass(clock()).await.unwrap();
    assert_eq!(later.skipped, vec![], "{later:?}");
    assert_eq!(later.lists, vec![place.list], "{later:?}");
    let status = reader
        .rest("GET", &format!("/credential/status/{}", place.list), None)
        .await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.text);
    let bits = triplespace_credentials::status::StatusList::of_credential(&status.body).unwrap();
    assert_eq!(bits.get(place.index), Some(true), "{}", status.text);

    let key_file = dir.join("triplespace.key");
    bundles_prove_what_they_rest_on(&database, &key_file, &bot_actor, &signer, &next).await;

    // 07 §5.4; 0024 A38: a change to a key waits for a write that read it, and is dated
    // after it, so that nothing the log holds is dated past its key's revocation.
    let writer = triplespace_cli::common::connect(&database).await.unwrap();
    let actors = scatter_log_postgres::ids::partition_from_db(
        writer
            .query_one(
                "SELECT partition FROM log.partition WHERE tenant = $1 AND name = 'actors'",
                &[&TENANT],
            )
            .await
            .unwrap()
            .get(0),
    );
    let lock = format!("ts-signing-key\u{1f}{TENANT}\u{1f}{}", next.key_id());
    let patience = std::time::Duration::from_millis(500);
    // 01 §2.4; 0013 §2 (A136): a key is judged at the time its signature's record takes, which
    // the log puts after the key's own record. So one registered in this test is in force
    // for a server whose clock is an hour behind, as for one whose clock is ahead.
    let made = next.sign_parts(b"content", b"comment");
    let signature = scatter_ingest::write::ClientSignature {
        key: made.key.clone(),
        alg: "ed25519".into(),
        sig: made.sig.to_vec(),
    };
    let preimage = scatter_log::hash::signature_preimage(b"content", b"comment");
    for asked in [clock() - 3_600_000_000, clock(), clock() + 3_600_000_000] {
        writer.batch_execute("BEGIN").await.unwrap();
        triplespace_api_ingest::signing_keys::verify(
            &writer, TENANT, &bot_actor, &signature, &preimage, asked,
        )
        .await
        .expect("a key in force");
        writer.batch_execute("ROLLBACK").await.unwrap();
    }
    // A signed write waits for a change to its key under way.
    writer.batch_execute("BEGIN").await.unwrap();
    writer
        .execute(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&lock],
        )
        .await
        .unwrap();
    let data = json!({"descriptions": {"it": {"language": "it", "value": "firmato"}}});
    let content = json!({"op": "add", "id": item, "descriptions": {"it": "firmato"}});
    let by_next = [next.sign(&content, None).unwrap()];
    let token = one.csrf().await;
    let headers = incoming(&one);
    let mut writing =
        Box::pin(sdk.edit_entity_signed(&headers, &item, &data, None, &by_next, &token));
    let waited = tokio::time::timeout(patience, writing.as_mut()).await;
    assert!(waited.is_err(), "the write did not wait: {waited:?}");
    writer.batch_execute("COMMIT").await.unwrap();
    writing.await.unwrap().expect("written");
    // The log is dated an hour ahead of every clock from here on, as a restore may leave it
    // (03 §2.1): a key is still revoked after what it signed, and one is in force as soon as
    // it is registered (0013 §2, A137).
    let ahead = i64::try_from(clock() + 3_600_000_000).unwrap();
    writer
        .execute(
            "UPDATE log.partition SET newest_at = $1 WHERE partition = 0",
            &[&ahead],
        )
        .await
        .unwrap();
    let data = json!({"descriptions": {"nl": {"language": "nl", "value": "getekend"}}});
    let content = json!({"op": "add", "id": item, "descriptions": {"nl": "getekend"}});
    let by_next = [next.sign(&content, None).unwrap()];
    let token = one.csrf().await;
    let headers = incoming(&one);
    sdk.edit_entity_signed(&headers, &item, &data, None, &by_next, &token)
        .await
        .unwrap()
        .expect("written");
    let written = scatter_log_postgres::log::newest(&writer).await.unwrap();
    // And a change waits for a write under way.
    writer.batch_execute("BEGIN").await.unwrap();
    writer
        .execute(
            "SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))",
            &[&lock],
        )
        .await
        .unwrap();
    let token = alice.csrf().await;
    let headers = incoming(&alice);
    let mut revoking =
        Box::pin(sdk.revoke_signing_key(&headers, "IssuerOne", next.key_id().as_str(), &token));
    let waited = tokio::time::timeout(patience, revoking.as_mut()).await;
    assert!(waited.is_err(), "the revocation did not wait: {waited:?}");
    // It waits for the key with `actors` in hand, and never the other way round (03 §9.10):
    // a signed write waits for its key while it holds the partition it writes.
    let free = writer
        .query(
            "SELECT 1 FROM log.partition WHERE partition = $1 FOR UPDATE SKIP LOCKED",
            &[&scatter_log_postgres::ids::partition_to_db(actors)],
        )
        .await
        .unwrap();
    assert!(free.is_empty(), "the revocation holds the key alone");
    writer.batch_execute("COMMIT").await.unwrap();
    revoking.await.unwrap().expect("revoked");
    let records = scatter_log_postgres::log::read_by_key(&writer, actors, &bot_actor)
        .await
        .unwrap();
    let revocation = records.last().unwrap().1.header();
    assert_eq!(revocation.payload_type, "scatter:v0/key");
    assert!(
        revocation.appended_at > written,
        "{} <= {written}",
        revocation.appended_at
    );
    let third = Signer::from_seed(&[10; 32]);
    let token = alice.csrf().await;
    sdk.register_signing_key(
        &incoming(&alice),
        "IssuerOne",
        &third.public_key(),
        Some(30),
        &token,
    )
    .await
    .unwrap()
    .expect("the third key");
    let profile = reader.rest("GET", "/credential/issuer", None).await;
    let methods = profile.body["verificationMethod"].as_array().unwrap();
    assert_eq!(methods.len(), 1, "{}", profile.body);
    assert_eq!(
        methods[0]["id"],
        format!("{base}/credential/key/{}", third.key_id()).as_str()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Exports a bundle of the tenant's, or a backup of the whole instance for no tenant, and
/// verifies it: the reports by origin, and the bundle.
async fn bundled(
    database: &str,
    scope: triplespace_cli::log_bundle::Scope,
    tenant: Option<&str>,
    out: &std::path::Path,
) -> (
    std::collections::BTreeMap<String, scatter_integrity::Report>,
    scatter_integrity::Bundle,
) {
    use triplespace_cli::log_bundle;
    let _ = std::fs::remove_dir_all(out);
    log_bundle::export(&log_bundle::Export {
        database: database.into(),
        scope,
        tenant: tenant.map(str::to_string),
        out: out.to_path_buf(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let reports = log_bundle::verify(&log_bundle::Verify {
        bundle: out.to_path_buf(),
        level: log_bundle::VerifyLevel::Bodies,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    })
    .await
    .unwrap();
    let bundle = scatter_integrity::Bundle::open(out).unwrap();
    for r in bundle.verify_extract() {
        assert!(r.is_clean(), "{}: {:?}", r.origin, r.problems);
    }
    (
        reports.into_iter().map(|(p, r)| (p.origin, r)).collect(),
        bundle,
    )
}

/// 01 §2.4, §8.3, §8.5; 0006 §9.5; 0040 §8: `verify` checks each client signature against
/// the key its actor held when the record was appended, and each instance act against the
/// authority it cites, in a tenant's own bundles as in the whole instance's, whose partitions
/// hold both.
#[allow(clippy::too_many_lines)]
async fn bundles_prove_what_they_rest_on(
    database: &str,
    key_file: &std::path::Path,
    actor: &str,
    revoked: &triplespace_client::Signer,
    current: &triplespace_client::Signer,
) {
    use scatter_integrity::Problem;
    use scatter_integrity::records::Shown;
    use scatter_log::body::{ATTESTATION, COMMENT, CONTENT};
    use triplespace_cli::log_bundle::{Checkpoint, Scope, checkpoint};
    use triplespace_cli::settings::{Set, Settings, Where};

    // An operator's act on the tenant: a setting of its, citing the instance `log`.
    triplespace_cli::settings::run(Settings::Set(Set {
        at: Where {
            database: database.into(),
            tenant: Some(TENANT.into()),
            instance: false,
            key_file: key_file.to_path_buf(),
        },
        key: "blocks.max_per_page".into(),
        value: "60".into(),
        default: false,
        lock: false,
        tenancy: false,
        summary: Some("asked for by the wiki".into()),
    }))
    .await
    .unwrap();

    let out = key_file.with_file_name("bundle");
    let sum = |reports: &std::collections::BTreeMap<String, scatter_integrity::Report>,
               of: fn(&scatter_integrity::Report) -> u64| {
        reports.values().map(of).sum::<u64>()
    };
    let clean = |reports: &std::collections::BTreeMap<String, scatter_integrity::Report>| {
        for (origin, r) in reports {
            assert!(r.is_clean(), "{origin}: {:?}", r.problems);
        }
    };

    // Before any checkpoint nothing can be proved, which is said and is no problem.
    let (reports, bundle) = bundled(database, Scope::Export, Some(TENANT), &out).await;
    clean(&reports);
    assert!(
        bundle
            .extract()
            .iter()
            .all(|p| p.entries.is_empty() && !p.pending.is_empty())
    );
    assert!(sum(&reports, |r| r.not_included) > 0);
    assert!(sum(&reports, |r| r.unchecked) > 0);

    checkpoint(&Checkpoint {
        database: database.into(),
        key_file: key_file.to_path_buf(),
        tenant: None,
        take_over: false,
    })
    .await
    .unwrap();

    // A public export: everything checked, against what the extract carries.
    let (reports, bundle) = bundled(database, Scope::Export, Some(TENANT), &out).await;
    clean(&reports);
    let signed = sum(&reports, |r| r.signatures);
    let cited = sum(&reports, |r| r.authorities);
    assert!(
        signed > cited && cited > 1,
        "{signed} signed, {cited} citing"
    );
    assert_eq!(sum(&reports, |r| r.not_included), 0);
    assert_eq!(sum(&reports, |r| r.unchecked), 0);
    let extract = |name: &str| {
        let found: Vec<_> = bundle.extract().iter().filter(|p| p.name == name).collect();
        assert_eq!(found.len(), 1, "{name}");
        found[0]
    };
    // The act's authority is there and says nothing: the instance `log` is not public.
    for e in &extract("log").entries {
        let Shown::Record { withheld, .. } = &e.shown else {
            panic!("a leaf at {}", e.offset);
        };
        assert_eq!(withheld, &[CONTENT, COMMENT, ATTESTATION]);
    }
    // The key records are the signing keys', the revoked one's revocation included, and
    // say no more than the key.
    let mut ids = std::collections::BTreeSet::new();
    for e in &extract("actors").entries {
        let Shown::Record { record, withheld } = &e.shown else {
            panic!("a leaf at {}", e.offset);
        };
        assert_eq!(withheld, &[COMMENT, ATTESTATION]);
        let content = record.body().content().value().unwrap().unwrap();
        ids.insert(
            content
                .get("key_id")
                .and_then(|k| k.as_text())
                .unwrap()
                .to_owned(),
        );
        assert_eq!(record.header().key.as_deref(), Some(actor));
    }
    assert_eq!(
        ids,
        [revoked.key_id().to_string(), current.key_id().to_string()].into()
    );
    assert!(extract("actors").entries.len() >= 3);

    // A backup of the tenant holds its `actors`; the authority is shown but for who acted.
    let (reports, bundle) = bundled(database, Scope::Backup, Some(TENANT), &out).await;
    clean(&reports);
    assert_eq!(sum(&reports, |r| r.not_included), 0);
    assert_eq!(sum(&reports, |r| r.unchecked), 0);
    assert!(bundle.extract().iter().all(|p| p.name != "actors"));
    let acts = bundle.extract().iter().find(|p| p.name == "log").unwrap();
    for e in &acts.entries {
        let Shown::Record { record, withheld } = &e.shown else {
            panic!("a leaf at {}", e.offset);
        };
        assert_eq!(withheld, &[ATTESTATION]);
        assert!(record.body().content().value().unwrap().is_some());
    }

    // The whole instance's holds both already.
    let (reports, bundle) = bundled(database, Scope::Backup, None, &out).await;
    clean(&reports);
    assert!(bundle.extract().is_empty() && bundle.manifest().extract.is_none());
    assert_eq!(sum(&reports, |r| r.not_included), 0);
    assert_eq!(sum(&reports, |r| r.unchecked), 0);

    // A record signed with the revoked key and written past the service, here the one it
    // signed while it could, appended again: the signature is good, the key is not.
    let db = triplespace_cli::common::connect(database).await.unwrap();
    let row = db
        .query_one(
            "SELECT r.partition, r.body FROM log.record r
             JOIN log.partition p USING (partition)
             WHERE p.tenant = $1 AND p.name = 'local'
               AND position($2::bytea in r.body) > 0
             ORDER BY r.\"offset\" LIMIT 1",
            &[&TENANT, &revoked.key_id().as_str().as_bytes()],
        )
        .await
        .unwrap();
    let partition = scatter_log_postgres::ids::partition_from_db(row.get(0));
    let replayed = scatter_log::Draft {
        appended_at: triplespace_cli::common::now(),
        payload_type: "scatter:v0/changeset".into(),
        key: Some("Q1".into()),
        revid: None,
        logid: None,
        page_id: None,
        body: scatter_log::body::Body::decode(row.get::<_, &[u8]>(1)).unwrap(),
    };
    db.batch_execute("BEGIN").await.unwrap();
    let at = scatter_log_postgres::log::append(
        &db,
        partition,
        replayed,
        &*triplespace_projections::attestors::Rules::shared(),
    )
    .await
    .unwrap()
    .offset;
    db.batch_execute("COMMIT").await.unwrap();
    for (scope, tenant) in [
        (Scope::Export, Some(TENANT)),
        (Scope::Backup, Some(TENANT)),
        (Scope::Backup, None),
    ] {
        let (reports, _) = bundled(database, scope, tenant, &out).await;
        let found: Vec<_> = reports.values().flat_map(|r| &r.problems).collect();
        assert!(
            matches!(found[..], [Problem::SigningKey { offset, key, .. }]
                if *offset == at && key == revoked.key_id().as_str()),
            "{found:?}"
        );
    }
}
