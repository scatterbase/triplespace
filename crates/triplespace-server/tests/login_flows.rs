//! External-login flows in Valkey and in `private` (0088 §5, §6; 03 §4.16, §9.8; 0119
//! §2): a flow begun with a Valkey that answers is kept there and nowhere else; one begun
//! while it does not answer is kept in `private` and finished from there once it answers;
//! a session's pending identity is found through its pointer, and keeping a new one drops
//! the one before. Needs `TRIPLESPACE_TEST_DATABASE_URL` and `TRIPLESPACE_TEST_VALKEY_URL`;
//! vacuous without them.

use scatter_actors::issuer::{OAuthEndpoints, SubjectKind};
use tokio_postgres::{Config, NoTls};
use triplespace_accounts::Secret;
use triplespace_accounts::oauth::{Client, Door, NewFlow, Outcome, Purpose};
use triplespace_api_action::{App, Config as ServerConfig, Mode, flows};
use triplespace_cache::L1;
use triplespace_cache::settings::{Checked, DEFAULT_TIMEOUT};
use triplespace_cache::state;
use triplespace_cli::instance;

const DB: &str = "tsloginflows_test";
const HOST: &str = "librarybase.org";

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

async fn connect(database: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(database, NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

async fn app_at(database: &str, l1: L1) -> App {
    let app = App::new(
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    assert!(app.set_l1(l1));
    app
}

fn valkey(url: &str) -> L1 {
    L1::new(&Checked {
        url: url.into(),
        password: None,
        ca: None,
        timeout: DEFAULT_TIMEOUT,
        failures: vec![],
    })
    .unwrap()
}

fn endpoints() -> OAuthEndpoints {
    OAuthEndpoints {
        authorize: "https://provider.example/authorize".into(),
        token: "https://provider.example/token".into(),
        profile: "https://provider.example/profile".into(),
        subject: SubjectKind::Central,
        subject_field: "sub".into(),
        username_field: "username".into(),
        name_field: "name".into(),
        scope: None,
        register: None,
        label: "Provider".into(),
        page: None,
    }
}

fn credential() -> Client {
    Client {
        client_id: "client".into(),
        secret: "secret".into(),
        redirect_uri: format!("https://{HOST}/auth/provider/callback"),
    }
}

/// Begins a login flow in `session` and returns its `state`.
async fn begin(app: &App, db: &tokio_postgres::Client, tenant: &str, session: &str) -> String {
    let (state, url) = flows::begin(
        app,
        db,
        NewFlow {
            tenant,
            session,
            issuer: "provider",
            purpose: Purpose::Login,
            door: Door::Site,
            name: None,
            returnto: None,
        },
        &endpoints(),
        &credential(),
    )
    .await
    .unwrap();
    assert!(url.contains("code_challenge="), "{url}");
    state
}

/// Finds a flow by `state`, gives it an identity, and keeps it as the session's pending
/// identity.
async fn identify(
    app: &App,
    db: &tokio_postgres::Client,
    tenant: &str,
    state: &str,
    session: &str,
) {
    let mut flow = flows::find(app, db, tenant, state).await.unwrap().unwrap();
    flow.outcome = Some(Outcome::Identity {
        subject: "5001".into(),
        username: "Bob".into(),
        name: None,
    });
    flows::set_outcome(app, db, &flow).await.unwrap();
    let flow = flows::find(app, db, tenant, state).await.unwrap().unwrap();
    assert!(
        flow.outcome.is_some(),
        "the outcome is kept where the flow is"
    );
    flows::keep_pending(app, db, &flow, session).await.unwrap();
}

async fn private_flows(db: &tokio_postgres::Client) -> i64 {
    db.query_one("SELECT count(*) FROM private.oauth_flow", &[])
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn login_flows_follow_valkey() {
    let (Some(_), Ok(url)) = (admin_config(), std::env::var("TRIPLESPACE_TEST_VALKEY_URL")) else {
        eprintln!(
            "TRIPLESPACE_TEST_DATABASE_URL or TRIPLESPACE_TEST_VALKEY_URL is not set; skipping"
        );
        return;
    };
    // A tenant of this run's own, since a flow's keys carry no epoch.
    let tenant = format!("lf{}", std::process::id());
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tsloginflows-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: tenant.clone(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec![],
        adopt: None,
        owner: Some(7),
        owner_name: "Alice".into(),
        owner_password_file: None,
    })
    .await
    .expect("instance create");
    let db = connect(&database).await;
    let l1 = valkey(&url);
    assert!(l1.probe().await, "the test Valkey answers");
    let up = app_at(&database, l1.clone()).await;
    let down = app_at(&database, valkey("redis://127.0.0.1:1/0")).await;

    // 03 §4.16: with a Valkey that answers, a flow is kept there for ten minutes, and
    // nothing is written to `private`; another tenant does not find it.
    let state = begin(&up, &db, &tenant, "s1").await;
    let key = state::login_flow(&triplespace_accounts::oauth::state_hash(&state));
    let left = l1.left(&key).await.unwrap().expect("a TTL");
    assert!(left.as_secs() > 590 && left.as_secs() <= 600, "{left:?}");
    assert_eq!(private_flows(&db).await, 0);
    assert!(
        flows::find(&up, &db, "other", &state)
            .await
            .unwrap()
            .is_none()
    );

    // 0088 §6: an identity kept as the session's pending identity is found through the
    // session's pointer, and the flow's TTL is kept.
    identify(&up, &db, &tenant, &state, "s1").await;
    let pending = flows::pending(&up, &db, &tenant, "s1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        pending.state_hash,
        triplespace_accounts::oauth::state_hash(&state)
    );
    assert!(l1.left(&key).await.unwrap().unwrap() <= left);
    assert!(
        flows::pending(&up, &db, &tenant, "s2")
            .await
            .unwrap()
            .is_none()
    );
    // Keeping another drops the one before.
    let second = begin(&up, &db, &tenant, "s1").await;
    identify(&up, &db, &tenant, &second, "s1").await;
    assert!(
        flows::find(&up, &db, &tenant, &state)
            .await
            .unwrap()
            .is_none()
    );
    let pending = flows::pending(&up, &db, &tenant, "s1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        pending.state_hash,
        triplespace_accounts::oauth::state_hash(&second)
    );
    // Finished, it is gone.
    flows::finish(&up, &db, &pending.state_hash).await.unwrap();
    assert!(
        flows::find(&up, &db, &tenant, &second)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        flows::pending(&up, &db, &tenant, "s1")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(private_flows(&db).await, 0);

    // 03 §9.8: a flow begun while Valkey does not answer is kept in `private`, and a
    // server whose Valkey answers finishes it from there.
    let during = begin(&down, &db, &tenant, "s3").await;
    assert_eq!(private_flows(&db).await, 1);
    identify(&up, &db, &tenant, &during, "s3").await;
    let pending = flows::pending(&up, &db, &tenant, "s3")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        pending.state_hash,
        triplespace_accounts::oauth::state_hash(&during)
    );
    assert!(
        l1.left(&state::login_flow(&pending.state_hash))
            .await
            .unwrap()
            .is_none(),
        "it stayed in private"
    );
    flows::finish(&up, &db, &pending.state_hash).await.unwrap();
    assert_eq!(private_flows(&db).await, 0);
}
