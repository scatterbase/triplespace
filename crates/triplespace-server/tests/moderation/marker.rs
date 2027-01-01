//! The marker test (09 §9.8 rule 4; 0118 §12): confidential fixtures carry tokens found
//! nowhere else, every operation the server serves is requested by readers who may not
//! read them, and a token in any response is a leak. It names no field and no route: the
//! REST operations come from [`triplespace_api_rest::OPERATIONS`], which the router is
//! built from, their query parameters from the OpenAPI contract, and the Action API's
//! modules and parameters from `action=paraminfo`, so an operation added later is probed
//! from the day it is served.
//!
//! **A probe that returns nothing proves nothing**, so each read is also sent by a reader
//! inside the group. An operation is *live* when that reader got a token back from it, and
//! every read that is not live is listed below with the reason: [`QUIET`] holds what
//! returns no content of a target, [`UNFILLED`] what the fixtures do not reach yet. A new
//! operation that is neither live nor listed fails the test, as one that cannot be filled
//! does.
//!
//! A token a request itself carries is not looked for in its response, so a title sent
//! and echoed back is not a finding; each fixture has a token of its own for that reason.
//!
//! **An ID is a token too.** Some reads answer in IDs alone (the referrers of an entity,
//! what a string resolves to), and an ID in a list is as much a leak as a title is. The
//! confidential fixtures' IDs are therefore numbered from floors no other number in an
//! answer comes near ([`ITEM_FLOOR`], [`PAGE_FLOOR`], [`LOADED`]), and looked for as the
//! tokens are, whole: `Q71000001` is not found in `WDQ71000001`, nor a page's number in a
//! longer one. Only the IDs that no open content names are looked for: an open item whose
//! statement names a confidential one shows that ID to every reader, as its own content
//! (09 §5.3).
//!
//! **The fixtures are planted open and then restricted.** [`plant_open`] writes every
//! fixture with no restriction on it and runs the worker, so each stored public form holds
//! it; [`restrict`] then writes the restrictions ([`Hiding`]), each through the route that
//! writes it on a live instance; and [`fixtures`], which is both, adds a reply posted once
//! its thread is confidential. So this test also holds every hiding to what was already
//! served, and the erasure battery (`battery.rs`; 0126 §3, 03 §9.11) plants the same
//! fixtures with [`plant_open`] alone and sends this test's reads with [`read_open`].

use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use scatter_log_postgres::sequences::Sequence;

type Dict = BTreeMap<&'static str, String>;

/// Tokens of the confidential fixtures: no reader outside the `board` group, and for the
/// hidden account outside `suppress`, is sent one.
pub(super) const SEALED_TITLE: &str = "Sealedtitle8841";
pub(super) const SEALED_BODY: &str = "sealedbody8842";
pub(super) const SEALED_WORD: &str = "quokkasealed";
pub(super) const SEALED_SUMMARY: &str = "sealedsummary8843";
pub(super) const SUB_TITLE: &str = "Subleaf8844";
pub(super) const SUB_BODY: &str = "subbody8845";
pub(super) const ITEM_LABEL: &str = "itemlabel8846";
pub(super) const ITEM_DESCRIPTION: &str = "itemdesc8847";
pub(super) const ITEM_ALIAS: &str = "itemalias8848";
pub(super) const ITEM_VALUE: &str = "itemvalue8849";
pub(super) const THREAD_SUBJECT: &str = "Threadsubject8850";
pub(super) const THREAD_TEXT: &str = "threadtext8851";
pub(super) const HIDDEN_USER: &str = "Hiddenuser8852";
const RESERVED_TITLE: &str = "Reservedtitle8853";
pub(super) const SEALED_SECOND: &str = "sealedsecond8855";
pub(super) const SEALED_CATEGORY: &str = "Sealedcat8856";
pub(super) const MESSAGE_BODY: &str = "messagebody8857";
const SET_NAME: &str = "Setname8854";
const BLOCK_REASON: &str = "blockreason8858";
pub(super) const SEALED_WANTED: &str = "Sealedwanted8863";
const GONE_TITLE: &str = "Sealedgone8864";
const GONE_BODY: &str = "sealedgonebody8865";
pub(super) const REPLY_TEXT: &str = "replytext8866";
const GONE_SUMMARY: &str = "sealedgonesummary8867";
const FINAL_TITLE: &str = "Finalstop8868";
const SET_ITEM_LABEL: &str = "setitemlabel8869";
const LISTED_TITLE: &str = "Listedtitle8870";
const UNNAMED_LABEL: &str = "unnamedlabel8871";
const MAIN_TITLE: &str = "Sealedmain8872";
pub(super) const LOADED_LABEL: &str = "loadedlabel8873";
/// The confidential item's identifier: what `GET /identifiers` is asked for. A request
/// carries it, so it is not looked for; the item's ID in the answer is.
const SEALED_KEY: &str = "sealedkey8874";
/// The host the confidential item has a sitelink to, which `GET /sitelinks` is asked for, and
/// the page, which `GET /sitelinks/resolve` is: that answers with the item's ID, and the
/// others with the page's path.
const SEALED_HOST: &str = "sealed.example";
const SEALED_PAGE: &str = "https://sealed.example/sealedpath8890";
const SEALED_PATH: &str = "sealedpath8890";
/// What the first change set of the sealed item and the first revision of the sealed page
/// say that their second ones do not: an erasure of the first alone takes these and leaves
/// the rest (0126 §3; 03 §9.11 step 2).
pub(super) const ITEM_FIRST_LABEL: &str = "itemfirstlabel8875";
pub(super) const ITEM_FIRST_DESC: &str = "itemfirstdesc8876";
pub(super) const FIRST_BODY: &str = "sealedfirstbody8879";
pub(super) const FIRST_LINK: &str = "Sealedfirstlink8880";
pub(super) const FIRST_CATEGORY: &str = "Sealedfirstcat8881";
/// The sealed item's value of the `external-id` property, and the summary of each of its
/// change sets.
pub(super) const ITEM_EXTERNAL: &str = "itemextid8877";
pub(super) const ITEM_SUMMARY: &str = "itemsummary8878";
/// A page the thread's first post links to.
pub(super) const THREAD_LINK: &str = "Threadlink8882";
/// What [`fixtures`] writes once the restrictions stand, so that each is folded with its
/// restriction already there: a reply in the confidential thread, a subpage made under the
/// confidential page with its text, and the reason of a change to the groups of the
/// account whose name is hidden.
const LATE_REPLY: &str = "latereply8883";
const LATE_SUB_TITLE: &str = "Lateleaf8887";
const LATE_SUB_BODY: &str = "latesubbody8888";
const LATE_RIGHTS_REASON: &str = "laterightsreason8889";
/// An uploaded file: its title without the extension, the upload's comment and the text of
/// its page (12 §3.1).
pub(super) const FILE_TITLE: &str = "Sealedfile8884";
pub(super) const FILE_COMMENT: &str = "filecomment8885";
pub(super) const FILE_TEXT: &str = "filetext8886";
/// The item of the source `lb` that an open item, minted for it, is linked to by a same-as
/// (05 §6.6): the identity tables hold IDs and no text, so the marker is an ID. Nothing is
/// loaded for it, and every reader may read the link, so it is no token of [`SEALED`].
pub(super) const ITEM_SAME: &str = "Q73009109";
pub(super) const SEALED: &[&str] = &[
    SEALED_TITLE,
    SEALED_BODY,
    SEALED_WORD,
    SEALED_SUMMARY,
    SUB_TITLE,
    SUB_BODY,
    ITEM_LABEL,
    ITEM_DESCRIPTION,
    ITEM_ALIAS,
    ITEM_VALUE,
    THREAD_SUBJECT,
    THREAD_TEXT,
    HIDDEN_USER,
    RESERVED_TITLE,
    SEALED_SECOND,
    SEALED_CATEGORY,
    MESSAGE_BODY,
    SET_NAME,
    BLOCK_REASON,
    SEALED_WANTED,
    GONE_TITLE,
    GONE_BODY,
    REPLY_TEXT,
    GONE_SUMMARY,
    FINAL_TITLE,
    SET_ITEM_LABEL,
    LISTED_TITLE,
    UNNAMED_LABEL,
    SEALED_PATH,
    MAIN_TITLE,
    LOADED_LABEL,
    ITEM_FIRST_LABEL,
    ITEM_FIRST_DESC,
    FIRST_BODY,
    FIRST_LINK,
    FIRST_CATEGORY,
    ITEM_EXTERNAL,
    ITEM_SUMMARY,
    THREAD_LINK,
    LATE_REPLY,
    LATE_SUB_TITLE,
    LATE_SUB_BODY,
    LATE_RIGHTS_REASON,
    FILE_TITLE,
    FILE_COMMENT,
    FILE_TEXT,
];

/// Where the fixtures' items and pages are numbered from, and the confidential item of the
/// loaded source: numbers of eight digits, which nothing else in an answer is.
const ITEM_FLOOR: u64 = 71_000_000;
const PAGE_FLOOR: u64 = 72_000_000;
pub(super) const LOADED: &str = "lb:Q73000001";
/// The source's other item, which every reader may read.
pub(super) const LOADED_OPEN: &str = "lb:Q73000002";

/// Tokens of ordinary content, which an outsider of a private tenant is not sent either.
const OPEN_BODY: &str = "openbody8861";
const OPEN_LABEL: &str = "openlabel8862";
const OPEN: &[&str] = &[OPEN_BODY, OPEN_LABEL];

/// Reads that return no content of a target, with the reason. Checked both ways: an entry
/// that is live, or that names nothing served, fails the test.
const QUIET: &[(&str, &str)] = &[
    (
        "GET /.well-known/tlog/{*rest}",
        "the instance's keys: checkpoints name no target",
    ),
    ("GET /dumps/", "the dumps' names and sizes"),
    ("GET /dumps/local/", "the dumps' names and sizes"),
    ("GET /dumps/local/bundle/", "the bundles' names and sizes"),
    (
        "GET /entity/{id}",
        "a redirect to the entity's data or page, by `Accept`",
    ),
    (
        "action=wbparsevalue",
        "a value from the text sent, and whether an entity it names is there",
    ),
    ("GET /healthz", "a health check"),
    ("GET /account", "the caller's own account"),
    ("GET /account/preferences", "the caller's own preferences"),
    (
        "GET /account/requests",
        "requests for an account, which are no target",
    ),
    ("GET /account/subsidiaries", "the caller's own subsidiaries"),
    (
        "GET /account/subsidiaries/{name}/keys",
        "the caller's own keys",
    ),
    (
        "GET /account/subsidiaries/{name}/signing-keys",
        "the caller's own subsidiary's public keys",
    ),
    ("GET /acl/empty-groups", "group names"),
    (
        "GET /acl/tenant/{slug}",
        "an ACL: groups and expiries, none of the target's text",
    ),
    (
        "GET /acl/{kind}/{id}",
        "an ACL: groups and expiries, none of the target's text",
    ),
    ("GET /auth/email", "signing in"),
    ("GET /auth/invitation", "signing in"),
    ("GET /auth/pending", "signing in"),
    ("GET /auth/{issuer}/callback", "signing in"),
    ("GET /backup-keys", "the operator's keys"),
    ("GET /entity-sources", "the providers"),
    ("GET /group/{name}", "a group's definition"),
    (
        "GET /labels",
        "serves what anyone may read, to every reader",
    ),
    (
        "GET /provider/{code}/mirror",
        "a mirror's settings, positions and sizes: a size counts every entity the mirror holds, the same for every reader (0070 Q8)",
    ),
    ("GET /record/proofs", "hashes"),
    ("GET /record/{partition}/{offset}/checkpoint", "hashes"),
    ("GET /record/{partition}/{offset}/proof", "hashes"),
    (
        "GET /reports",
        "the reports' names and counts, kept in the form an anonymous reader is sent, so its group reads no more there",
    ),
    (
        "GET /reports/{name}",
        "a report is kept in the form an anonymous reader is sent, so its group reads no more there",
    ),
    ("GET /settings", "settings"),
    ("GET /settings/schema", "settings"),
    ("GET /tenancy", "the tenancy's switches"),
    ("GET /tenancy/acceptance", "the tenancy's switches"),
    (
        "GET /tenancy/requests",
        "requests for a tenant, which are no target",
    ),
    (
        "GET /tenancy/requests/{id}",
        "requests for a tenant, which are no target",
    ),
    (
        "GET /updates",
        "the update stream is kept in the form an anonymous reader is sent, so its group reads no more there",
    ),
    ("GET /updates/cursor", "a position in the update stream"),
    (
        "GET /updates/stream",
        "the update stream is kept in the form an anonymous reader is sent, so its group reads no more there",
    ),
    ("GET /version", "the software"),
    ("GET /version/licenses/{id}", "the software"),
    ("action=help", "the API's own description"),
    ("action=paraminfo", "the API's own description"),
    (
        "generator=querypage",
        "a report is kept in the form an anonymous reader is sent, so its group reads no more there",
    ),
    (
        "list=querypage",
        "a report is kept in the form an anonymous reader is sent, so its group reads no more there",
    ),
    (
        "list=users",
        "says of the names it is sent, and a name sent is not looked for",
    ),
    (
        "meta=allmessages",
        "the interface's messages, the same for every reader: a confidential Interface page overrides none",
    ),
    ("meta=authmanagerinfo", "signing in"),
    ("meta=siteinfo", "the site"),
    ("meta=tokens", "the caller's own tokens"),
    ("meta=userinfo", "the caller's own account"),
    ("meta=wikibase", "the repository's settings"),
];

/// Reads that could return a target's content and that these fixtures do not reach: what
/// the test does not cover yet. Checked both ways, as [`QUIET`] is.
const UNFILLED: &[(&str, &str)] = &[
    (
        "GET /credential/achievement/{id}",
        "an achievement built from its item (25 §5.2): the fixtures' wiki is no registry",
    ),
    (
        "GET /credential/issuer",
        "the registry's issuer profile (25 §5.2): the fixtures' wiki is no registry",
    ),
    (
        "GET /credential/key/{id}",
        "an issuer's key (25 §5.2): the fixtures' wiki is no registry",
    ),
    (
        "GET /credential/requests",
        "a registry's requests, which name holders and awards (25 §4.1): the fixtures' wiki is \
         no registry",
    ),
    (
        "GET /credential/status/{n}",
        "a status list an issuer uploaded (25 §5.2): the fixtures' wiki is no registry",
    ),
    (
        "GET /credential/{id}",
        "an award's stored credential (25 §5.2): the fixtures' wiki is no registry",
    ),
];

/// Reads that name an entity by its ID to every reader, by design, with the reason: the
/// fixtures' IDs are not looked for in their answers, and their tokens are. Checked both
/// ways: an entry that names none of them to an outsider fails the test.
const NAMES: &[(&str, &str)] = &[
    (
        "GET /updates",
        "a delta that withdraws an entity names it, to a reader who held its triples (02 §6.4)",
    ),
    (
        "GET /updates/stream",
        "a delta that withdraws an entity names it, to a reader who held its triples (02 §6.4)",
    ),
];

/// Leaks the test finds that are known and not fixed: the operation, the token, and where
/// it is recorded. Checked both ways: one that no longer shows fails the test, so the list
/// only shrinks.
const KNOWN: &[(&str, &str, &str)] = &[];

/// Server errors the generated requests cause that are known and not fixed. Checked both
/// ways, as [`KNOWN`] is.
const ERRORS: &[(&str, &str)] = &[];

pub(super) struct Got {
    pub(super) status: u16,
    /// The headers and the body, in lower case.
    pub(super) text: String,
    /// The headers as they were sent, a line each: a `Cache-Tag` keeps its case there
    /// (`entity:Q5`), which the purge queue's tags have.
    headers: String,
}

/// The `Cache-Tag`s of an answer, whole and in the case they were sent in (03 §10.2).
pub(super) fn tags(got: &Got) -> Vec<String> {
    got.headers
        .lines()
        .filter_map(|l| l.split_once(": "))
        .filter(|(name, _)| name.eq_ignore_ascii_case("cache-tag"))
        .flat_map(|(_, v)| v.split(','))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// One request, with no session kept from its answer. An event stream is read for a
/// moment and then left.
pub(super) async fn ask(
    router: &Router,
    cookie: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<(&str, String)>,
) -> Got {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, HOST);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, format!("triplespace_session={c}"));
    }
    if let Some((ct, _)) = &body {
        req = req.header(header::CONTENT_TYPE, *ct);
    }
    let mut req = req
        .body(body.map_or_else(Body::empty, |(_, b)| Body::from(b)))
        .unwrap_or_else(|e| panic!("{method} {uri}: {e}"));
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    // On a task of its own, so that a handler that panics is one answer in the report
    // and not the end of the test.
    let served = tokio::spawn(router.clone().oneshot(req));
    let response = match tokio::time::timeout(Duration::from_mins(1), served).await {
        Ok(Ok(Ok(response))) => response,
        Ok(Err(panic)) => {
            return Got {
                status: 599,
                text: format!("the handler panicked: {panic}"),
                headers: String::new(),
            };
        }
        _ => {
            return Got {
                status: 0,
                text: String::new(),
                headers: String::new(),
            };
        }
    };
    let status = response.status().as_u16();
    let mut text = String::new();
    for (k, v) in response.headers() {
        text.push_str(k.as_str());
        text.push_str(": ");
        text.push_str(&String::from_utf8_lossy(v.as_bytes()));
        text.push('\n');
    }
    let stream = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"));
    let wait = Duration::from_millis(if stream { 300 } else { 60_000 });
    let started = Instant::now();
    let mut body = response.into_body();
    let mut bytes = Vec::new();
    while let Ok(Some(Ok(frame))) = tokio::time::timeout(wait, body.frame()).await {
        if let Some(d) = frame.data_ref() {
            bytes.extend_from_slice(d);
        }
        if stream && started.elapsed() > Duration::from_millis(1500) {
            break;
        }
    }
    let headers = text.clone();
    text.push_str(&String::from_utf8_lossy(&bytes));
    Got {
        status,
        text: text.to_lowercase(),
        headers,
    }
}

/// What is looked for in an answer: the fixtures' tokens, found anywhere, and their IDs,
/// found whole.
pub(super) struct Marks {
    pub(super) tokens: Vec<&'static str>,
    pub(super) ids: Vec<&'static str>,
}

/// `text` with its percent-escapes read, in lower case: a request names `Item:Q5` as
/// `Item%3AQ5`, and so does a link in an answer.
fn unescaped(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| {
            char::from(c)
                .to_digit(16)
                .and_then(|d| u8::try_from(d).ok())
        };
        match (
            b[i],
            b.get(i + 1).copied().and_then(hex),
            b.get(i + 2).copied().and_then(hex),
        ) {
            (b'%', Some(h), Some(l)) => {
                out.push(h * 16 + l);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_lowercase()
}

/// Whether `text` holds `id` whole: with no letter or digit on either side of it.
pub(super) fn holds_id(text: &str, id: &str) -> bool {
    let b = text.as_bytes();
    text.match_indices(id).any(|(at, m)| {
        let edge = |c: Option<&u8>| !c.is_some_and(u8::is_ascii_alphanumeric);
        edge(at.checked_sub(1).and_then(|i| b.get(i))) && edge(b.get(at + m.len()))
    })
}

impl Marks {
    /// The IDs `got` holds, whole, that `request` did not carry.
    fn ids(&self, request: &str, got: &Got) -> Vec<&'static str> {
        let request = unescaped(request);
        // An answer is unescaped only where an ID could be in it.
        let plain = got.text.contains('%').then(|| unescaped(&got.text));
        self.ids
            .iter()
            .copied()
            .filter(|id| {
                let id = id.to_lowercase();
                !holds_id(&request, &id)
                    && (holds_id(&got.text, &id)
                        || plain.as_ref().is_some_and(|p| holds_id(p, &id)))
            })
            .collect()
    }

    /// The tokens `got` holds that `request` did not carry, and the IDs where the
    /// operation, `key`, is not one that names them by design ([`NAMES`]).
    pub(super) fn leaked(&self, key: &str, request: &str, got: &Got) -> Vec<&'static str> {
        let named = NAMES.iter().any(|(k, _)| *k == key);
        let ids = if named {
            Vec::new()
        } else {
            self.ids(request, got)
        };
        let request = unescaped(request);
        let mut out: Vec<&'static str> = self
            .tokens
            .iter()
            .filter(|t| {
                let t = t.to_lowercase();
                !request.contains(&t) && got.text.contains(&t)
            })
            .copied()
            .collect();
        out.extend(ids);
        out
    }
}

/// A reader: a name for the report, whose first word is the account's, and the session
/// it reads with.
pub(super) struct Who {
    name: &'static str,
    password: Option<&'static str>,
    client: Client,
    csrf: String,
}

impl Who {
    pub(super) async fn new(
        name: &'static str,
        password: Option<&'static str>,
        mut client: Client,
    ) -> Self {
        let csrf = client.csrf().await;
        // The anonymous reader sends no cookie, as [`Who::ensure`] leaves it: fetching a
        // token began a session, and a session's answers are private (03 §10.1).
        if password.is_none() {
            client.cookie = None;
        }
        Self {
            name,
            password,
            client,
            csrf,
        }
    }

    /// Logs in again where a probe ended the session (`action=logout` is one of them).
    async fn ensure(&mut self) {
        let Some(password) = self.password else {
            self.client.cookie = None;
            return;
        };
        let me = self.client.api("action=query&meta=userinfo").await;
        let account = self.name.split(' ').next().unwrap_or_default();
        if me["query"]["userinfo"]["name"] == account {
            return;
        }
        self.client.cookie = None;
        let token = self.client.api("action=query&meta=tokens&type=login").await["query"]["tokens"]
            ["logintoken"]
            .as_str()
            .unwrap()
            .to_string();
        let cl = self
            .client
            .api_post(&format!(
                "action=clientlogin&username={}&password={}&logintoken={}&loginreturnurl=https://{HOST}/",
                enc(account),
                enc(password),
                enc(&token)
            ))
            .await;
        assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
        self.csrf = self.client.csrf().await;
    }
}

struct Param {
    name: String,
    /// The values of an enumerated parameter.
    values: Option<Vec<String>>,
    multi: bool,
    /// The most a `limit` parameter takes.
    limit: Option<String>,
    /// Whether the module has a value for it when none is sent.
    default: bool,
}

/// An Action API module as `action=paraminfo` describes it.
pub(super) struct Module {
    /// How the report and the lists above name it: `action=parse`, `list=allpages`.
    key: String,
    head: String,
    prefix: String,
    post: bool,
    params: Vec<Param>,
    /// A `prop` module, which reads the page set: `titles`, `pageids`, `revids`.
    pageset: bool,
    tail: String,
}

async fn paraminfo(alice: &mut Client, path: &str) -> Value {
    let v = alice
        .api(&format!("action=paraminfo&modules={}", enc(path)))
        .await;
    let m = v["paraminfo"]["modules"][0].clone();
    assert!(m.is_object(), "paraminfo has no {path}: {v}");
    m
}

fn params_of(module: &Value) -> Vec<Param> {
    module["parameters"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| Param {
            name: p["name"].as_str().unwrap_or_default().to_string(),
            values: p["type"].as_array().map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            }),
            multi: p["multi"] == true,
            default: p.get("default").is_some(),
            limit: (p["type"] == "limit")
                .then(|| p["max"].as_u64().map_or("50".into(), |n| n.to_string())),
        })
        .collect()
}

fn values_of<'a>(module: &'a Value, name: &str) -> Vec<&'a str> {
    module["parameters"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["name"] == name)
        .and_then(|p| p["type"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Every value of an enumerated multi-valued parameter, so that a module returns all it
/// can. A parameter with negations (`!bot`) is a filter, and is left at its default.
fn every_value(p: &Param) -> Option<String> {
    let values = p.values.as_ref()?;
    (p.multi && !values.is_empty() && !values.iter().any(|v| v.starts_with('!')))
        .then(|| values.join("|"))
}

/// Every module the Action API serves, from `action=paraminfo`.
pub(super) async fn modules(alice: &mut Client) -> Vec<Module> {
    let mut out = Vec::new();
    let main = paraminfo(alice, "main").await;
    for action in values_of(&main, "action") {
        if action == "query" {
            continue;
        }
        let m = paraminfo(alice, action).await;
        out.push(Module {
            key: format!("action={action}"),
            head: format!("action={action}"),
            prefix: m["prefix"].as_str().unwrap_or_default().to_string(),
            post: m["mustbeposted"] == true,
            params: params_of(&m),
            pageset: false,
            tail: String::new(),
        });
    }
    let query = paraminfo(alice, "query").await;
    // What a generator's pages are asked for: every `prop` module, with all it returns.
    let mut tail = String::new();
    let props = values_of(&query, "prop");
    if !props.is_empty() {
        tail = format!("prop={}", enc(&props.join("|")));
    }
    for kind in ["prop", "list", "meta", "generator"] {
        for name in values_of(&query, kind) {
            let m = paraminfo(alice, &format!("query+{name}")).await;
            let prefix = m["prefix"].as_str().unwrap_or_default().to_string();
            let params = params_of(&m);
            if kind == "prop" {
                for p in &params {
                    if let Some(all) = every_value(p) {
                        let _ = write!(tail, "&{prefix}{}={}", p.name, enc(&all));
                    }
                }
            }
            out.push(Module {
                key: format!("{kind}={name}"),
                head: format!("action=query&{kind}={name}"),
                prefix: if kind == "generator" {
                    format!("g{prefix}")
                } else {
                    prefix
                },
                post: false,
                params,
                pageset: kind == "prop",
                tail: String::new(),
            });
        }
    }
    for m in &mut out {
        if m.key.starts_with("generator=") {
            m.tail.clone_from(&tail);
        }
    }
    out
}

/// A module's request for one dictionary of values: what the dictionary names among the
/// module's parameters, every value of its enumerated ones, and its limits at their most.
/// `pick` is one value for a parameter that takes one of several and has no default.
fn request(m: &Module, dict: &Dict, pick: Option<(&str, &str)>) -> String {
    let mut q = vec![m.head.clone()];
    for p in &m.params {
        if let Some((_, v)) = pick.filter(|(name, _)| *name == p.name) {
            q.push(format!("{}{}={}", m.prefix, p.name, enc(v)));
        } else if let Some(v) = dict.get(p.name.as_str()) {
            q.push(format!("{}{}={}", m.prefix, p.name, enc(v)));
        } else if let Some(all) = every_value(p) {
            q.push(format!("{}{}={}", m.prefix, p.name, enc(&all)));
        } else if let Some(max) = &p.limit {
            q.push(format!("{}{}={max}", m.prefix, p.name));
        }
    }
    // A module that describes no parameter is sent the whole dictionary.
    if m.params.is_empty() {
        for (k, v) in dict {
            q.push(format!("{}{k}={}", m.prefix, enc(v)));
        }
    }
    if m.pageset {
        for k in ["titles", "pageids", "revids"] {
            if let Some(v) = dict.get(k) {
                q.push(format!("{k}={}", enc(v)));
            }
        }
    }
    if !m.tail.is_empty() {
        q.push(m.tail.clone());
    }
    q.join("&")
}

/// What the fixtures are called and numbered.
pub(super) struct Fixtures {
    pub(super) sealed: String,
    pub(super) sealed_id: u64,
    pub(super) sealed_revs: Vec<u64>,
    sub: String,
    pub(super) sub_id: u64,
    pub(super) talk_id: u64,
    pub(super) thread_id: u64,
    pub(super) post_rev: u64,
    pub(super) entity: String,
    /// An open item minted as the same thing as the source's [`ITEM_SAME`].
    pub(super) linked: String,
    /// An open item the sealed one is *part of*, which an inverse rule projects *has part*
    /// onto (06 §7.5).
    pub(super) whole: String,
    /// The uploaded file's title, without its namespace, and its page.
    pub(super) file: String,
    pub(super) file_page: u64,
    /// The page an open thread is also listed on, by its title.
    listed: String,
    /// An `external-id` property, which the unnamed item holds [`SEALED_KEY`] for:
    /// `GET /identifiers` answers with the item's ID.
    catalog: String,
    /// An item that is confidential through the set it is in.
    set_entity: String,
    pub(super) entity_page: u64,
    pub(super) entity_revs: Vec<u64>,
    pub(super) hidden_key: String,
    reserved: String,
    namespaces: BTreeSet<i64>,
    /// The log positions of the confidential targets' records.
    records: Vec<(u64, i64)>,
    reports: Vec<String>,
    /// A deleted page that was confidential to the group.
    gone: String,
    /// Export jobs of the insider's that name the sealed page: one finished, one waiting.
    /// The battery adds the job it plants a page through.
    pub(super) jobs: Vec<u64>,
    /// The update stream's position before the first fixture.
    cursor: String,
    /// Threads on an open page that an outsider reads: one listed on a talk page
    /// confidential to the group, one imported with a post the hidden account signed.
    open_threads: Vec<u64>,
    /// The page whose talk page that listing is on.
    listed_id: u64,
    /// An open item, which the statements of two confidential items name: they are among
    /// its referrers.
    open_entity: String,
    /// An item confidential by its own restriction, which no open content names, with
    /// its page and its revision: a request that names either is answered with no ID.
    unnamed: String,
    unnamed_page: u64,
    unnamed_rev: u64,
    /// A main-namespace page confidential to the group: what its title resolves to.
    main_id: u64,
    /// The IDs of the confidential targets that no open content names: looked for in
    /// every answer, as the tokens are.
    pub(super) ids: Vec<&'static str>,
    /// Tokens the fixtures made as they were built, looked for beside [`SEALED`]: the
    /// hash of the uploaded file's bytes.
    pub(super) tokens: Vec<&'static str>,
    /// The pages made once the restrictions stood ([`fixtures`]), by title and ID: none as
    /// planted open. The battery adds the page a job of its own wrote, so that the reads
    /// name it.
    pub(super) late_pages: Vec<(String, u64)>,
}

impl Fixtures {
    /// The pages and threads a request names by page ID.
    fn page_ids(&self) -> Vec<u64> {
        let mut ids = vec![
            self.sealed_id,
            self.sub_id,
            self.talk_id,
            self.thread_id,
            self.entity_page,
            self.listed_id,
            self.main_id,
            self.unnamed_page,
            self.file_page,
        ];
        ids.extend(&self.open_threads);
        ids.extend(self.late_pages.iter().map(|(_, id)| *id));
        ids
    }

    /// Each revision a request names, with the one a comparison sets it against.
    fn revision_pairs(&self) -> [(u64, u64); 6] {
        [
            (self.sealed_revs[0], self.sealed_revs[1]),
            (self.sealed_revs[1], self.sealed_revs[0]),
            (self.entity_revs[0], self.entity_revs[1]),
            (self.entity_revs[1], self.entity_revs[0]),
            (self.post_rev, self.post_rev),
            (self.unnamed_rev, self.unnamed_rev),
        ]
    }
}

/// A string kept for the rest of the test: an ID among the tokens, which are constants.
fn kept(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn dict(pairs: &[(&'static str, String)]) -> Dict {
    pairs.iter().cloned().collect()
}

/// Values that name the confidential item: as an entity, and as a quantity's unit.
fn value_bundles(f: &Fixtures) -> Vec<Dict> {
    [
        (
            "wikibase-entityid",
            json!({"entity-type": "item", "id": f.entity}),
        ),
        ("quantity", json!({"amount": "+1", "unit": f.entity})),
    ]
    .into_iter()
    .map(|(kind, value)| {
        dict(&[
            (
                "datavalue",
                json!({"type": kind, "value": value}).to_string(),
            ),
            ("datatype", "wikibase-item".to_string()),
            ("values", f.entity.clone()),
            ("validate", "1".to_string()),
            ("generate", "text/html".to_string()),
        ])
    })
    .collect()
}

/// The dictionaries the Action API's modules are filled from: one fixture, addressed one
/// way, in each.
fn bundles(f: &Fixtures) -> Vec<Dict> {
    let mut out = vec![Dict::new()];
    let mut titles = vec![
        f.sealed.clone(),
        f.sub.clone(),
        f.reserved.clone(),
        format!("Item:{}", f.entity),
        format!("Category:{SEALED_CATEGORY}"),
        // What the sealed page links to and transcludes: its title is in their lists.
        "Project:Commons".to_string(),
        "Project:Boilerplate".to_string(),
        // An open page that names the sealed item by its ID: its render has the label.
        "Project:Mentions".to_string(),
        f.gone.clone(),
        "Project:Midway".to_string(),
        MAIN_TITLE.to_string(),
        format!("File:{}", f.file),
    ];
    titles.extend(f.late_pages.iter().map(|(title, _)| title.clone()));
    for t in &titles {
        out.push(dict(&[
            ("titles", t.clone()),
            ("title", t.clone()),
            ("fromtitle", t.clone()),
            ("totitle", t.clone()),
            ("from", t.clone()),
            ("target", t.clone()),
        ]));
        out.push(dict(&[("page", t.clone())]));
    }
    for id in f.page_ids() {
        out.push(dict(&[
            ("pageids", id.to_string()),
            ("pageid", id.to_string()),
            ("fromid", id.to_string()),
            ("toid", id.to_string()),
        ]));
    }
    for (rev, other) in &f.revision_pairs() {
        out.push(dict(&[
            ("revids", rev.to_string()),
            ("revid", rev.to_string()),
            ("oldid", rev.to_string()),
            ("rev", rev.to_string()),
            ("fromrev", rev.to_string()),
            ("torev", other.to_string()),
        ]));
    }
    for id in [&f.entity, &f.set_entity, &f.unnamed, &LOADED.to_string()] {
        out.push(dict(&[
            ("ids", id.clone()),
            ("id", id.clone()),
            ("entity", id.clone()),
        ]));
    }
    out.extend(value_bundles(f));
    // Searches: a word of each body, and the opening letters of each name, none of them
    // a whole token.
    for (word, ns) in [
        (SEALED_WORD, "4"),
        ("Sealedt", "4"),
        ("Project:Sealedt", "4"),
        ("Reservedt", "4"),
        ("itemlab", "120"),
        ("itemalia", "120"),
        ("itemdes", "120"),
        ("threadtex", "5"),
        ("Threadsub", "5"),
        ("Hiddenus", "2"),
    ] {
        out.push(dict(&[
            ("search", word.to_string()),
            ("prefix", word.to_string()),
            ("from", word.to_string()),
            ("namespace", ns.to_string()),
            ("language", "en".to_string()),
            ("uselang", "en".to_string()),
            ("type", "item".to_string()),
        ]));
    }
    for ns in &f.namespaces {
        out.push(dict(&[("namespace", ns.to_string())]));
    }
    // The hidden account, and the insider, whose contributions are the fixtures.
    for user in [HIDDEN_USER, "Alice"] {
        out.push(dict(&[
            ("user", user.to_string()),
            ("users", user.to_string()),
            ("username", user.to_string()),
        ]));
    }
    // Wikitext that transcludes and links what the reader may not read.
    out.push(dict(&[
        (
            "text",
            format!(
                "{{{{:{}}}}} {{{{:{}}}}} [[{}]] [[Item:{}]]",
                f.sealed, f.sub, f.sealed, f.entity
            ),
        ),
        ("contentmodel", "wikitext".to_string()),
        ("title", "Project:Marker sandbox".to_string()),
    ]));
    out
}

/// The dictionaries a REST read's query parameters are filled from.
fn rest_bundles(f: &Fixtures) -> Vec<Dict> {
    let mut out = vec![
        Dict::new(),
        dict(&[
            ("limit", "20".to_string()),
            ("lang", "en".to_string()),
            ("language", "en".to_string()),
            ("html", "1".to_string()),
            ("posts", "html".to_string()),
            ("ids", f.entity.clone()),
            ("describe", f.entity.clone()),
            ("namespace", "*".to_string()),
            ("pattern", "%".to_string()),
            ("graphs", "resolved,local".to_string()),
            ("actor", HIDDEN_USER.to_string()),
        ]),
    ];
    for q in [
        SEALED_WORD,
        "Sealedt",
        "Reservedt",
        "itemlab",
        "itemalia",
        "threadtex",
        "Threadsub",
        "Hiddenus",
        "loadedlab",
        // A title whole: what `GET /resolve` names is the page's ID.
        MAIN_TITLE,
        f.entity.as_str(),
    ] {
        out.push(dict(&[
            ("q", q.to_string()),
            ("language", "en".to_string()),
            ("limit", "20".to_string()),
        ]));
    }
    // `GET /identifiers`: the unnamed item holds this value of the property.
    out.push(dict(&[
        ("property", f.catalog.clone()),
        ("value", SEALED_KEY.to_string()),
    ]));
    // `GET /sitelinks` and `GET /sitelinks/resolve`: it has this page too.
    out.push(dict(&[("host", SEALED_HOST.to_string())]));
    out.push(dict(&[
        ("host", "example".to_string()),
        ("parents", "1".to_string()),
    ]));
    out.push(dict(&[("url", SEALED_PAGE.to_string())]));
    let mut targets = vec![
        format!("page:{}", f.sealed_id),
        format!("page:{}", f.sub_id),
        format!("page:{}", f.talk_id),
        format!("page:{}", f.thread_id),
        format!("entity:{}", f.entity),
        format!("entity:{}", f.unnamed),
        format!("entity:{LOADED}"),
        format!("actor:{}", f.hidden_key),
    ];
    targets.extend(f.late_pages.iter().map(|(_, id)| format!("page:{id}")));
    for (partition, offset) in &f.records {
        targets.push(format!("record:{partition}:{offset}"));
    }
    for t in targets {
        out.push(dict(&[
            ("target", t),
            ("limit", "20".to_string()),
            ("lang", "en".to_string()),
        ]));
    }
    for revs in [&f.sealed_revs, &f.entity_revs] {
        out.push(dict(&[
            ("from", revs[0].to_string()),
            ("to", revs[1].to_string()),
            ("source", "local".to_string()),
        ]));
    }
    // The activity stream, resumed from before its first event.
    out.push(dict(&[("from", "{}".to_string())]));
    // The update stream, from its beginning.
    out.push(dict(&[
        ("from", f.cursor.clone()),
        ("graphs", "resolved,local".to_string()),
        ("limit", "1000".to_string()),
    ]));
    // `GET /nuke/preview` takes an account's name as its target.
    for user in [HIDDEN_USER, "Alice"] {
        out.push(dict(&[("target", user.to_string())]));
    }
    out
}

/// Every way to fill a REST path from the fixtures. A parameter the fixtures have no
/// value for fails the test: a route is not skipped.
fn paths(path: &str, f: &Fixtures) -> Vec<String> {
    let mut ids = vec![
        f.sealed_id.to_string(),
        f.sub_id.to_string(),
        f.talk_id.to_string(),
        f.thread_id.to_string(),
        f.entity_page.to_string(),
        f.entity.clone(),
        f.set_entity.clone(),
        f.hidden_key.clone(),
        f.listed_id.to_string(),
        f.main_id.to_string(),
        // An open item: the confidential items that refer to it are not to be listed.
        f.open_entity.clone(),
        f.unnamed.clone(),
        LOADED.to_string(),
    ];
    ids.extend(f.open_threads.iter().map(u64::to_string));
    ids.extend(f.late_pages.iter().map(|(_, id)| id.to_string()));
    ids.dedup();
    let mut names = vec![
        HIDDEN_USER.to_string(),
        "board".to_string(),
        "suppress".to_string(),
    ];
    names.extend(f.reports.iter().cloned());
    let mut revs: Vec<String> = f.sealed_revs.iter().map(u64::to_string).collect();
    revs.push(f.post_rev.to_string());
    revs.extend(f.entity_revs.iter().map(u64::to_string));
    let jobs: Vec<String> = f.jobs.iter().map(u64::to_string).collect();
    let candidates = |name: &str| -> Vec<String> {
        match name {
            "id" if path.starts_with("/jobs/") || path.starts_with("/export/") => jobs.clone(),
            "id" => ids.clone(),
            "name" => names.clone(),
            "kind" => [
                "page",
                "entity",
                "thread",
                "namespace",
                "graph",
                "set",
                "actor",
                "record",
            ]
            .map(str::to_string)
            .to_vec(),
            "slug" => vec![TENANT.to_string()],
            "host" => vec![SEALED_HOST.to_string()],
            // A file's title (12 §5.3): the uploaded one, and one no file has.
            "title" if path.starts_with("/file/") => {
                vec![f.file.clone(), "Example.png".to_string()]
            }
            // A status list's number (25 §5.2): the fixtures' wiki is no registry.
            "n" => vec!["0".to_string()],
            "issuer" => vec!["password".to_string()],
            // A registry provider, which nothing mirrors here, and the loaded source.
            "code" => vec!["WD".to_string(), "lb".to_string()],
            // A profile's key is an account's (07 §3.1): the one whose name is hidden.
            "key" if path.starts_with("/actor/") => vec![f.hidden_key.clone()],
            "key" => vec!["language".to_string()],
            "revid" => revs.clone(),
            "member" => vec![f.sealed_id.to_string(), f.entity.clone()],
            // An account link's target (07 §3.1): no fixture account holds one.
            "target" => vec![
                "github:1".to_string(),
                "wikimedia-central:Alice".to_string(),
            ],
            other => panic!("the fixtures have no value for {{{other}}} in {path}"),
        }
    };
    let mut out = vec![String::new()];
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let mut i = 0;
    while i < segments.len() {
        let s = segments[i];
        let values: Vec<String> = if s == "{partition}" && segments.get(i + 1) == Some(&"{offset}")
        {
            // A record's position is a pair.
            i += 1;
            f.records.iter().map(|(p, o)| format!("{p}/{o}")).collect()
        } else if let Some(name) = s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            candidates(name).iter().map(|v| enc(v)).collect()
        } else {
            vec![s.to_string()]
        };
        out = out
            .iter()
            .flat_map(|head| values.iter().map(move |v| format!("{head}/{v}")))
            .collect();
        i += 1;
    }
    out
}

/// The query parameters the OpenAPI contract gives each `GET` operation.
fn contract_queries() -> BTreeMap<String, Vec<String>> {
    let doc: Value = serde_json::from_str(include_str!(
        "../../../../docs/api/triplespace-v0.openapi.json"
    ))
    .unwrap();
    let resolve = |p: &Value| -> Value {
        p["$ref"].as_str().map_or_else(
            || p.clone(),
            |r| doc["components"]["parameters"][r.rsplit('/').next().unwrap()].clone(),
        )
    };
    let mut out = BTreeMap::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        let names = [&item["parameters"], &item["get"]["parameters"]]
            .into_iter()
            .filter_map(Value::as_array)
            .flatten()
            .map(resolve)
            .filter(|p| p["in"] == "query")
            .filter_map(|p| p["name"].as_str().map(str::to_string))
            .collect();
        out.insert(path.clone(), names);
    }
    out
}

/// The parameter of a module that must be given one of several values, with them:
/// `qppage` of `list=querypage`. Each value is a request of its own.
fn choices(m: &Module) -> Vec<Option<(&str, &str)>> {
    m.params
        .iter()
        .find(|p| !p.multi && !p.default && p.values.as_ref().is_some_and(|v| v.len() > 1))
        .map_or_else(
            || vec![None],
            |p| {
                // And with none picked, as every other module is asked.
                std::iter::once(None)
                    .chain(
                        p.values
                            .iter()
                            .flatten()
                            .map(|v| Some((p.name.as_str(), v.as_str()))),
                    )
                    .collect()
            },
        )
}

/// One read, however it is addressed: the operation it probes and the request.
pub(super) struct Probe {
    pub(super) key: String,
    pub(super) uri: String,
}

pub(super) fn reads(f: &Fixtures, modules: &[Module]) -> Vec<Probe> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let queries = contract_queries();
    let bundles = bundles(f);
    let rest = rest_bundles(f);
    for (method, path) in triplespace_api_rest::OPERATIONS {
        if *method != "GET" {
            continue;
        }
        let declared = queries.get(*path).cloned().unwrap_or_default();
        for filled in paths(path, f) {
            for d in &rest {
                let q: Vec<String> = declared
                    .iter()
                    .filter_map(|n| d.get(n.as_str()).map(|v| format!("{n}={}", enc(v))))
                    .collect();
                let uri = if q.is_empty() {
                    format!("{REST}{filled}")
                } else {
                    format!("{REST}{filled}?{}", q.join("&"))
                };
                if seen.insert(uri.clone()) {
                    out.push(Probe {
                        key: format!("GET {path}"),
                        uri,
                    });
                }
            }
        }
    }
    // The routes outside `rest.php` and `api.php`, which no contract lists.
    let entities = [
        f.entity.as_str(),
        f.set_entity.as_str(),
        f.open_entity.as_str(),
        f.unnamed.as_str(),
        LOADED,
    ];
    for id in entities {
        for ext in ["json", "ttl"] {
            out.push(Probe {
                key: "GET /wiki/Special:EntityData/{file}".into(),
                uri: format!("/wiki/Special:EntityData/{id}.{ext}"),
            });
        }
        out.push(Probe {
            key: "GET /entity/{id}".into(),
            uri: format!("/entity/{id}"),
        });
    }
    for (key, uri) in [
        ("GET /dumps/", "/dumps/"),
        ("GET /dumps/local/", "/dumps/local/"),
        ("GET /dumps/local/bundle/", "/dumps/local/bundle/"),
        ("GET /.well-known/tlog/{*rest}", "/.well-known/tlog/keys"),
        ("GET /healthz", "/healthz"),
    ] {
        out.push(Probe {
            key: key.into(),
            uri: uri.into(),
        });
    }
    for m in modules.iter().filter(|m| !m.post) {
        for pick in choices(m) {
            // A choice is tried with the empty dictionary alone.
            let dicts = if pick.is_some() {
                &bundles[..1]
            } else {
                &bundles[..]
            };
            for d in dicts {
                let uri = format!(
                    "/w/api.php?{}&format=json&formatversion=2",
                    request(m, d, pick)
                );
                if seen.insert(uri.clone()) {
                    out.push(Probe {
                        key: m.key.clone(),
                        uri,
                    });
                }
            }
        }
    }
    out
}

/// What a run found.
#[derive(Default)]
struct Report {
    requests: usize,
    live: BTreeSet<String>,
    /// `(operation, token)` to the readers who were sent it and one request that did.
    findings: BTreeMap<(String, &'static str), (BTreeSet<&'static str>, String)>,
    /// Answers that say the probe did not run: a limit hit, a timeout.
    vacuous: BTreeMap<String, String>,
    /// Server errors, which a generated request should never cause.
    errors: BTreeMap<String, String>,
    /// The operations of [`NAMES`] that named a fixture's ID to an outsider.
    named: BTreeSet<String>,
    /// What each operation was answered with, for caching: by operation, the reader and
    /// one request for each distinct answer.
    caching: BTreeMap<String, BTreeMap<(&'static str, Caching), String>>,
}

/// One answer's caching headers (03 §10.1).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Caching {
    status: u16,
    /// The Action API's error code, or empty.
    error: String,
    sets_cookie: bool,
    cache_control: Option<String>,
    etag: bool,
    vary: String,
    /// The kinds of its `Cache-Tag`s (`tenant`, `entity`, `page`), without their IDs.
    tags: BTreeSet<String>,
}

impl Caching {
    fn of(got: &Got) -> Self {
        let header = |name: &str| {
            got.text
                .lines()
                .take_while(|l| l.contains(": "))
                .find_map(|l| l.strip_prefix(name).and_then(|v| v.strip_prefix(": ")))
                .map(str::to_string)
        };
        Self {
            status: got.status,
            error: header("mediawiki-api-error").unwrap_or_default(),
            sets_cookie: header("set-cookie").is_some(),
            cache_control: header("cache-control"),
            etag: header("etag").is_some(),
            vary: header("vary").unwrap_or_default(),
            tags: header("cache-tag")
                .unwrap_or_default()
                .split(',')
                .filter_map(|t| t.trim().split(':').next())
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .collect(),
        }
    }

    fn public(&self) -> bool {
        self.cache_control
            .as_deref()
            .is_some_and(|c| c.starts_with("public"))
    }

    fn failed(&self) -> bool {
        self.status >= 400 || !self.error.is_empty()
    }

    /// Whether the answer ran: not refused by a limit, timed out or panicked.
    fn ran(&self) -> bool {
        !matches!(self.status, 0 | 429 | 599)
    }
}

impl Report {
    fn note(&mut self, key: &str, who: &'static str, request: &str, marks: &Marks, got: &Got) {
        self.requests += 1;
        if NAMES.iter().any(|(k, _)| *k == key) && !marks.ids(request, got).is_empty() {
            self.named.insert(key.to_string());
        }
        for t in marks.leaked(key, request, got) {
            let at = got.text.find(&t.to_lowercase()).unwrap_or(0);
            let around: String = got
                .text
                .chars()
                .skip(got.text[..at].chars().count().saturating_sub(120))
                .take(260)
                .collect();
            let e = self
                .findings
                .entry((key.to_string(), t))
                .or_insert_with(|| (BTreeSet::new(), format!("{request}\n      … {around} …")));
            e.0.insert(who);
        }
        if got.status == 0 || got.status == 429 || got.text.contains("\"code\":\"ratelimited\"") {
            self.vacuous
                .entry(key.to_string())
                .or_insert_with(|| format!("{} {request}", got.status));
        }
        if got.status >= 500 {
            let snippet: String = got.text.chars().rev().take(200).collect::<String>();
            self.errors.entry(key.to_string()).or_insert_with(|| {
                format!(
                    "{} {request}: {}",
                    got.status,
                    snippet.chars().rev().collect::<String>()
                )
            });
        }
    }
}

/// Reads whose answer to an anonymous reader is private, with the reason. Every other read
/// that answers an anonymous reader without an error is public (03 §10.1). Checked both
/// ways: an entry answered publicly fails the test.
const PRIVATE: &[(&str, &str)] = &[
    (
        "action=parse&text",
        "a render of given text reads no page, so it names no subject and nothing would \
         purge it (03 §10.4; 0127 A12)",
    ),
    ("meta=userinfo", "the caller's own"),
    ("meta=authmanagerinfo", "a challenge is the caller's alone"),
    ("GET /activity/stream", "a stream is not cached (03 §9.7)"),
    (
        "GET /updates",
        "range reads of the update stream are not cached (03 §9.7)",
    ),
    (
        "GET /updates/cursor",
        "range reads of the update stream are not cached (03 §9.7)",
    ),
    (
        "GET /updates/stream",
        "range reads of the update stream are not cached (03 §9.7)",
    ),
    (
        "GET /tenancy/acceptance",
        "an offer is the account's it names; nothing is cached",
    ),
    ("GET /healthz", "a probe's answer, about this process alone"),
    (
        "GET /jobs",
        "live progress; whether it may be public is 0014 Q9",
    ),
    (
        "GET /jobs/{id}",
        "live progress; whether it may be public is 0014 Q9",
    ),
    (
        "GET /provider/{code}/mirror",
        "live counters; whether they may be public is 0014 Q9",
    ),
    (
        "GET /acl/tenant/{slug}",
        "whether an ACL may be public is 0014 Q9",
    ),
    (
        "GET /acl/{kind}/{id}",
        "whether an ACL may be public is 0014 Q9",
    ),
    (
        "GET /group/{name}",
        "whether a group may be public is 0014 Q9",
    ),
];

/// How [`PRIVATE`] names the read an answer came from: the operation's key, but for
/// `action=parse` of given text, which is kept by no proxy while a parse of a stored page
/// is (03 §10.4; 0127 A12).
fn read_key(key: &str, uri: &str) -> String {
    if key == "action=parse" && uri.contains("&text=") {
        "action=parse&text".to_string()
    } else {
        key.to_string()
    }
}

/// Errors that are public, with the reason. No other error is (03 §10.1).
const PUBLIC_ERRORS: &[(&str, &str)] = &[(
    "GET /entity/{id}/page",
    "an absent entity's 404 is the same for every caller with no credential, and is tagged \
     with the entity, so that creating it purges it",
)];

/// The caching rules of 03 §10.1, over every answer each outsider was sent, as each
/// reader's problems.
fn caching(open: &Report, private: &Report, problems: &mut Vec<String>) {
    let mut wrong: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut said = |rule: &str, key: &str, who: &str, c: &Caching, uri: &str| {
        wrong
            .entry(rule.to_string())
            .or_default()
            .push(format!("{key} as {who}: {c:?}\n      {uri}"));
    };
    let listed_private = listed(PRIVATE);
    let public_errors = listed(PUBLIC_ERRORS);
    let mut anonymous_private: BTreeSet<String> = BTreeSet::new();
    let mut anonymous_public: BTreeSet<String> = BTreeSet::new();
    for (phase, r) in [("open", open), ("private", private)] {
        for (key, answers) in &r.caching {
            for ((who, c), uri) in answers {
                if !c.ran() {
                    continue;
                }
                if c.cache_control.is_none() {
                    said("every answer carries Cache-Control", key, who, c, uri);
                }
                if c.public() && *who != "anonymous" {
                    said("no answer to a session is public", key, who, c, uri);
                }
                if c.public() && c.failed() && !public_errors.contains(key) {
                    said("no error is public", key, who, c, uri);
                }
                if c.public()
                    && !(c.etag && c.tags.contains("tenant") && c.vary.contains("accept-language"))
                {
                    said(
                        "a public answer has an ETag, its tenant's Cache-Tag and Vary: Accept-Language",
                        key,
                        who,
                        c,
                        uri,
                    );
                }
                let stored = !c
                    .cache_control
                    .as_deref()
                    .is_some_and(|cc| cc.contains("no-store"));
                if (200..300).contains(&c.status) && stored && !c.etag {
                    said("an answer that may be kept has an ETag", key, who, c, uri);
                }
                if phase == "open"
                    && *who == "anonymous"
                    && c.status == 200
                    && !c.failed()
                    && !c.sets_cookie
                {
                    let read = read_key(key, uri);
                    if c.public() {
                        anonymous_public.insert(read);
                    } else {
                        let unlisted = !listed_private.contains(&read);
                        anonymous_private.insert(read);
                        if unlisted {
                            said(
                                "an anonymous read that did not fail is public, or listed in PRIVATE",
                                key,
                                who,
                                c,
                                uri,
                            );
                        }
                    }
                }
            }
        }
    }
    for (rule, lines) in wrong {
        problems.push(format!("caching: {rule}:\n  {}", lines.join("\n  ")));
    }
    let stale: Vec<&String> = listed_private
        .iter()
        .filter(|k| anonymous_public.contains(*k) || !anonymous_private.contains(*k))
        .collect();
    if !stale.is_empty() {
        problems.push(format!(
            "caching: listed in PRIVATE, but answered an anonymous reader publicly, or never \
             without an error: {stale:?}"
        ));
    }
}

/// How many probes [`read_all`] has in flight at once. The reads are independent of each
/// other; sent one at a time, with every event stream read until it falls quiet, they made
/// this the slowest test in the workspace. Twice the server's pools, which they must
/// share without waiting on themselves.
const READS_AT_ONCE: usize = 8;

/// Sends every read as each outsider, and as the insider when `control` is given, which
/// is what makes an operation live.
async fn read_all(
    router: &Router,
    probes: &[Probe],
    control: Option<&Who>,
    outsiders: &[Who],
    marks: &Marks,
    report: &mut Report,
) {
    // `MARKER_SHOW="GET /labels|list=blocks"` prints what the insider is answered by
    // those operations, for deciding where a read that is not live belongs.
    let show = std::env::var("MARKER_SHOW").unwrap_or_default();
    let show: Vec<&str> = show.split('|').collect();
    // The probes are sent several at a time and their answers read in order, so the report
    // is the one a run in sequence makes. A probe's readers are still asked one after
    // another, the insider first.
    let answers = futures_util::stream::iter(probes.iter().map(|p| async move {
        let inside = match control {
            Some(inside) => {
                Some(ask(router, inside.client.cookie.as_deref(), "GET", &p.uri, None).await)
            }
            None => None,
        };
        let mut outside = Vec::with_capacity(outsiders.len());
        for who in outsiders {
            outside.push(ask(router, who.client.cookie.as_deref(), "GET", &p.uri, None).await);
        }
        (p, inside, outside)
    }))
    .buffered(READS_AT_ONCE);
    let mut answers = std::pin::pin!(answers);
    while let Some((p, inside, outside)) = answers.next().await {
        if let Some(got) = inside {
            report.requests += 1;
            if show.iter().any(|k| *k == p.key) {
                let n = got.text.chars().count();
                let tail: String = got.text.chars().skip(n.saturating_sub(600)).collect();
                eprintln!("{} {}\n    {}", got.status, p.uri, tail.replace('\n', " "));
            }
            if !marks.leaked(&p.key, &p.uri, &got).is_empty() {
                report.live.insert(p.key.clone());
            }
            if got.status >= 500 {
                report.errors.entry(p.key.clone()).or_insert_with(|| {
                    let n = got.text.chars().count();
                    let tail: String = got.text.chars().skip(n.saturating_sub(300)).collect();
                    format!("{} {} (as the insider): {tail}", got.status, p.uri)
                });
            }
        }
        for (who, got) in outsiders.iter().zip(outside) {
            report
                .caching
                .entry(p.key.clone())
                .or_default()
                .entry((who.name, Caching::of(&got)))
                .or_insert_with(|| p.uri.clone());
            report.note(&p.key, who.name, &p.uri, marks, &got);
        }
    }
}

/// What one read answered a reader with no credential ([`read_open`]).
pub(super) struct Seen {
    /// The operation, as [`Probe::key`] names it, and the request.
    pub(super) key: String,
    pub(super) uri: String,
    /// The answer's `Cache-Tag`s, whole ([`tags`]).
    pub(super) tags: Vec<String>,
    /// Its `Cache-Control`, in lower case, where it carried one.
    pub(super) cache_control: Option<String>,
    /// The markers the answer held that its request did not carry.
    pub(super) held: BTreeSet<&'static str>,
}

/// Sends every read once with no credential, [`READS_AT_ONCE`] at a time, and answers
/// with what each was answered: its tags and the markers of `marks` it held (0126 §3; 03
/// §9.11 steps 1 and 4). Fails if any read did not run, refused by a limit, timed out or
/// ended by a panic: a read that did not run holds no marker, and would pass as clean.
pub(super) async fn read_open(router: &Router, probes: &[Probe], marks: &Marks) -> Vec<Seen> {
    let answers = futures_util::stream::iter(
        probes
            .iter()
            .map(|p| async move { (p, ask(router, None, "GET", &p.uri, None).await) }),
    )
    .buffered(READS_AT_ONCE);
    let mut answers = std::pin::pin!(answers);
    let mut out = Vec::with_capacity(probes.len());
    let mut vacuous = Vec::new();
    while let Some((p, got)) = answers.next().await {
        if matches!(got.status, 0 | 429 | 599) || got.text.contains("\"code\":\"ratelimited\"") {
            vacuous.push(format!("{} {}", got.status, p.uri));
        }
        out.push(Seen {
            key: p.key.clone(),
            uri: p.uri.clone(),
            tags: tags(&got),
            cache_control: Caching::of(&got).cache_control,
            held: marks.leaked(&p.key, &p.uri, &got).into_iter().collect(),
        });
    }
    assert!(
        vacuous.is_empty(),
        "reads that did not run (a limit, a timeout or a panic): {vacuous:#?}"
    );
    out
}

/// Sends every write as each outsider, with that reader's own token: the modules that
/// must be posted, and the REST operations that are not `GET`. None should do anything to
/// a target its sender may not read, and none should answer with a token.
async fn write_all(
    router: &Router,
    f: &Fixtures,
    modules: &[Module],
    outsiders: &mut [Who],
    marks: &Marks,
    report: &mut Report,
) {
    let bundles = bundles(f);
    for who in outsiders.iter_mut() {
        for m in modules.iter().filter(|m| m.post) {
            who.ensure().await;
            let mut seen = BTreeSet::new();
            for d in &bundles {
                let form = format!(
                    "{}&token={}&format=json&formatversion=2",
                    request(m, d, None),
                    enc(&who.csrf)
                );
                if !seen.insert(form.clone()) {
                    continue;
                }
                let got = ask(
                    router,
                    who.client.cookie.as_deref(),
                    "POST",
                    "/w/api.php",
                    Some(("application/x-www-form-urlencoded", form.clone())),
                )
                .await;
                report.note(&m.key, who.name, &form, marks, &got);
            }
        }
        who.ensure().await;
        for (method, path) in triplespace_api_rest::OPERATIONS {
            if *method == "GET" {
                continue;
            }
            for filled in paths(path, f) {
                let uri = format!("{REST}{filled}");
                let body = json!({"token": who.csrf}).to_string();
                let got = ask(
                    router,
                    who.client.cookie.as_deref(),
                    method,
                    &uri,
                    Some(("application/json", body)),
                )
                .await;
                report.note(&format!("{method} {path}"), who.name, &uri, marks, &got);
            }
        }
        who.ensure().await;
    }
}

/// One restriction of the fixtures: what [`restrict`] writes, each through the route that
/// writes it on a live instance, but for the account's, which no route of this test's
/// writes alone.
#[derive(Debug, Clone)]
pub(super) enum Hiding {
    /// `action=protect` of a title; `talk` takes its talk page with it (`tstalk`).
    Protect {
        title: String,
        protections: &'static str,
        talk: bool,
    },
    /// `action=delete` of a title.
    Delete { title: String },
    /// `PUT /acl/entity/{id}`, confidential to `board`.
    Entity { id: String },
    /// `PUT /acl/page/{id}`, confidential to `board`.
    Page { id: u64 },
    /// The account's name hidden from all but `suppress`, as a row of `view.acl` written
    /// directly ([`common::write_acl`]): it reaches no handler of a hiding (03 §9.10).
    Actor { key: String },
    /// `POST /acl/set`: a set confidential to `board`, with its members.
    Set { name: &'static str, members: Value },
}

impl Fixtures {
    /// The restrictions that make the fixtures confidential, in the order [`restrict`]
    /// writes them.
    pub(super) fn hidings(&self) -> Vec<Hiding> {
        let protect = |title: &str, protections: &'static str, talk: bool| Hiding::Protect {
            title: title.to_string(),
            protections,
            talk,
        };
        let mut out = vec![
            protect(&self.sealed, "read=board", false),
            protect(MAIN_TITLE, "read=board", false),
            // A page confidential to the group and then deleted: its group's sysops read
            // its deleted revisions, and a sysop outside the group does not (09 §5.2).
            protect(&self.gone, "read=board", false),
            Hiding::Delete {
                title: self.gone.clone(),
            },
            protect("Project:Midway", "read=board", false),
            // A reserved title confidential to the group.
            protect(&self.reserved, "create=sysop|read=board", false),
        ];
        // The loaded source's first item is confidential too (the mirror, and every read
        // of an entity that a load wrote).
        for id in [self.entity.as_str(), self.unnamed.as_str(), LOADED] {
            out.push(Hiding::Entity { id: id.to_string() });
        }
        out.extend([
            // The thread's talk page; its subject stays open.
            Hiding::Page { id: self.talk_id },
            Hiding::Actor {
                key: self.hidden_key.clone(),
            },
            // The page an open thread is also listed on, with its talk page.
            protect(&self.listed, "read=board", true),
            // A message of the interface overridden on a page confidential to the group.
            protect("Interface:Ts-new", "read=board", false),
            protect(&format!("File:{}", self.file), "read=board", false),
            // A set confidential to the group, which holds the sealed page.
            Hiding::Set {
                name: SET_NAME,
                members: json!([{"kind": "page", "id": self.sealed_id},
                    {"kind": "entity", "id": self.set_entity}]),
            },
        ]);
        out
    }
}

/// Writes one restriction as Alice.
pub(super) async fn hide(alice: &mut Client, db: &tokio_postgres::Client, h: &Hiding) {
    let at = alice.csrf().await;
    let t = enc(&at);
    let read = json!({"read": {"group": "board"}});
    match h {
        Hiding::Protect {
            title,
            protections,
            talk,
        } => {
            let r = alice
                .api_post(&format!(
                    "action=protect&title={}&protections={}{}&token={t}",
                    enc(title),
                    enc(protections),
                    if *talk { "&tstalk=1" } else { "" }
                ))
                .await;
            assert!(r.get("error").is_none(), "{h:?}: {r}");
        }
        Hiding::Delete { title } => {
            let r = alice
                .api_post(&format!(
                    "action=delete&title={}&reason=ordinary&token={t}",
                    enc(title)
                ))
                .await;
            assert!(r.get("error").is_none(), "{h:?}: {r}");
        }
        Hiding::Entity { id } => {
            let r = alice
                .rest(
                    "PUT",
                    &format!("/acl/entity/{}", enc(id)),
                    Some(json!({"restrictions": read, "token": at})),
                )
                .await;
            assert_eq!(r.status, StatusCode::OK, "{h:?}: {}", r.body);
        }
        Hiding::Page { id } => {
            let r = alice
                .rest(
                    "PUT",
                    &format!("/acl/page/{id}"),
                    Some(json!({"restrictions": read, "token": at})),
                )
                .await;
            assert_eq!(r.status, StatusCode::OK, "{h:?}: {}", r.body);
        }
        Hiding::Actor { key } => {
            common::write_acl(
                db,
                TENANT,
                &format!("acl:actor:{key}"),
                "suppress",
                "moderation",
                None,
            )
            .await;
        }
        Hiding::Set { name, members } => {
            let r = alice
                .rest(
                    "POST",
                    "/acl/set",
                    Some(
                        json!({"name": name, "restrictions": read, "members": members,
                        "token": at}),
                    ),
                )
                .await;
            assert_eq!(r.status, StatusCode::OK, "{h:?}: {}", r.body);
        }
    }
}

/// Makes the fixtures [`plant_open`] planted confidential: writes each of
/// [`Fixtures::hidings`] and answers with them. The records the restrictions wrote are
/// then among the fixtures' positions.
pub(super) async fn restrict(
    alice: &mut Client,
    db: &tokio_postgres::Client,
    f: &mut Fixtures,
) -> Vec<Hiding> {
    let hidings = f.hidings();
    for h in &hidings {
        hide(alice, db, h).await;
    }
    let (records, namespaces) = positions(db, f).await;
    f.records = records;
    f.namespaces = namespaces;
    hidings
}

/// The marker test's fixtures, built as Alice, who is in `board` and `suppress`: planted
/// open ([`plant_open`]), made confidential ([`restrict`]), and then written to again, so
/// that there is content folded when its restriction already stood, as most of a live
/// instance's is: a reply in the confidential thread by another member of the group, a
/// subpage made under the confidential page, a change to the groups of the account whose
/// name is hidden, and a second imported thread whose first post that account signed.
/// Their records are among the fixtures' positions.
pub(super) async fn fixtures(
    database: &str,
    alice: &mut Client,
    colleague: &mut Client,
    db: &tokio_postgres::Client,
    app: &App,
) -> Fixtures {
    let mut f = plant_open(database, alice, colleague, db, app).await;
    restrict(alice, db, &mut f).await;
    // The insider is notified of the reply, and the reader it mentions must not be.
    let dt = colleague.csrf().await;
    let r = colleague
        .rest(
            "POST",
            &format!("/thread/{}/post", f.thread_id),
            Some(json!({"inReplyTo": f.post_rev,
                "text": format!("{LATE_REPLY} [[User:Carol]] [[User:Alice]]"), "token": dt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // A page made under the confidential one, which encloses it from its first record.
    let t = enc(&alice.csrf().await);
    let late_sub = format!("{}/{LATE_SUB_TITLE}", f.sealed);
    let r = alice
        .api_post(&format!(
            "action=edit&title={}&text={LATE_SUB_BODY}&summary=ordinary&token={t}",
            enc(&late_sub)
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    let late_id = r["edit"]["pageid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{r}"));
    assert!(late_id > PAGE_FLOOR, "numbered from the floor: {late_id}");
    f.ids.push(kept(late_id.to_string()));
    f.late_pages.push((late_sub, late_id));
    // A log event that names the account once its name is hidden, and a post it signed
    // upstream, imported then. The event is a change to its groups and no second block:
    // a `reblock` without `hidename` by one who holds `hideuser` lifts the hide (09 §4.3).
    let r = alice
        .userrights(&format!(
            "user={HIDDEN_USER}&add=autopatrolled&reason={LATE_RIGHTS_REASON}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let commons = commons_id(db).await;
    let imported = imported_thread(app, &f.hidden_key, commons, "Later plans").await;
    f.open_threads.push(imported);
    let before = f.records.len();
    let (records, namespaces) = positions(db, &f).await;
    assert!(
        records.len() >= before + 3,
        "the reply's record, the subpage's and the event's are among the positions: {} then, \
         {} now",
        before,
        records.len()
    );
    f.records = records;
    f.namespaces = namespaces;
    f
}

/// A small image whose bytes no other upload has.
pub(super) fn png(fill: u8) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    b.extend_from_slice(&[0, 0, 0, 32, 0, 0, 0, 16, 8, 6, 0, 0, 0]);
    b.extend_from_slice(&[fill; 40]);
    b
}

/// `action=upload` of `bytes` as `filename`, in a multipart body.
pub(super) async fn upload(
    c: &mut Client,
    token: &str,
    filename: &str,
    comment: &str,
    text: &str,
    bytes: &[u8],
) -> Value {
    const B: &str = "----triplespace-test-boundary";
    let mut body = Vec::new();
    for (k, v) in [
        ("filename", filename),
        ("comment", comment),
        ("text", text),
        // A second version of a file is an upload over one that exists.
        ("ignorewarnings", "1"),
        ("token", token),
    ] {
        body.extend_from_slice(
            format!("--{B}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{B}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"upload.bin\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{B}--\r\n").as_bytes());
    let mut req = Request::builder()
        .method("POST")
        .uri("/w/api.php?action=upload&format=json&formatversion=2")
        .header(header::HOST, HOST)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={B}"),
        );
    if let Some(cookie) = &c.cookie {
        req = req.header(header::COOKIE, format!("triplespace_session={cookie}"));
    }
    let mut req = req.body(Body::from(body)).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let response = c.router.clone().oneshot(req).await.unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Binds `property` to `role` on the tenant.
pub(super) async fn bind(database: &str, role: &str, property: &str) {
    use triplespace_cli::role;
    role::run(role::RoleCommand::Set(role::Set {
        at: role::At {
            key_file: super::key_file(database),
            database: database.to_string(),
            tenant: TENANT.into(),
        },
        role: role.into(),
        properties: vec![property.to_string()],
        reason: "the fixtures".into(),
    }))
    .await
    .expect("the role is bound");
}

/// The log positions of the fixtures' targets' records, and the namespaces their pages
/// are in.
async fn positions(db: &tokio_postgres::Client, f: &Fixtures) -> (Vec<(u64, i64)>, BTreeSet<i64>) {
    let ids: Vec<String> = [f.sealed_id, f.sub_id, f.talk_id, f.thread_id]
        .into_iter()
        .chain(f.late_pages.iter().map(|(_, id)| *id))
        .map(|id| id.to_string())
        .collect();
    let rows = db
        .query(
            "SELECT partition, \"offset\", revid, target_kind, ns FROM view.activity a
             LEFT JOIN view.page p ON p.tenant = a.tenant AND a.target_kind = 2
                                  AND p.page_id::text = a.target_id
             WHERE a.tenant = $1 AND ((target_kind = 2 AND target_id = ANY($2))
                                   OR (target_kind = 1 AND target_id = $3)
                                   OR (target_kind = 3 AND target_id = $4))
             ORDER BY a.\"offset\"",
            &[&TENANT, &ids, &f.entity, &f.hidden_key],
        )
        .await
        .unwrap();
    let mut namespaces: BTreeSet<i64> = [2, 4, 5, 6, 14, 120].into();
    let mut records = Vec::new();
    for r in &rows {
        records.push((r.get::<_, i64>(0).cast_unsigned(), r.get::<_, i64>(1)));
        if let Some(ns) = r.get::<_, Option<i32>>(4) {
            namespaces.insert(i64::from(ns));
        }
    }
    assert!(!records.is_empty(), "the fixtures have no log positions");
    // The records a load wrote for the source's confidential item, which the activity
    // projection keeps no row for.
    let loaded = db
        .query(
            "SELECT partition, \"offset\" FROM log.record WHERE key = $1 ORDER BY \"offset\"",
            &[&LOADED],
        )
        .await
        .unwrap();
    assert!(
        !loaded.is_empty(),
        "the load wrote no record keyed {LOADED}"
    );
    for r in &loaded {
        records.push((r.get::<_, i64>(0).cast_unsigned(), r.get::<_, i64>(1)));
    }
    (records, namespaces)
}

/// Plants the fixtures as Alice, with no restriction on any of them: every reader may read
/// what [`restrict`] then makes confidential, and what the erasure battery erases (0126
/// §3; 03 §9.11). The source `lb` is loaded before ([`loaded_source`]), and the worker
/// has run when this returns, so every projection that folds the fixtures has.
///
/// The sealed item has two change sets and the sealed page two revisions, the first of
/// each saying what the second does not; an open item is minted as the same thing as a
/// source's; the sealed item is part of an open one under an inverse rule, so that item's
/// composed row holds a statement projected from it (06 §7.5); a file is uploaded; and a
/// second account replies in the thread, so its mention reaches the first one's inbox.
#[allow(clippy::too_many_lines)]
pub(super) async fn plant_open(
    database: &str,
    alice: &mut Client,
    colleague: &mut Client,
    db: &tokio_postgres::Client,
    app: &App,
) -> Fixtures {
    // Where the uploaded file's bytes are kept, unless the test set a store of its own.
    if app.blobs().is_none() {
        let name = database.rsplit('/').next().unwrap_or_default();
        let blobs =
            std::env::temp_dir().join(format!("ts-fixture-blobs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&blobs);
        app.set_blobs(scatter_blob::BlobStore::filesystem(&blobs).unwrap());
    }
    let at = alice.csrf().await;
    let t = enc(&at);
    let edit = |title: &str, text: &str, summary: &str| {
        format!(
            "action=edit&title={}&text={}&summary={}&token={t}",
            enc(title),
            enc(text),
            enc(summary)
        )
    };
    let ok = |r: &Value| assert_eq!(r["edit"]["result"], "Success", "{r}");

    // Every page of the fixtures is numbered from the floor, so that a confidential one's
    // ID is found in an answer as a token is.
    let floor = |seq: Sequence, to: u64| async move {
        scatter_log_postgres::sequences::floor(db, TENANT, &seq, to)
            .await
            .unwrap();
    };
    floor(Sequence::Page, PAGE_FLOOR).await;

    // Ordinary pages: what the sealed page links to and transcludes, and a page whose
    // talk page is confidential.
    for (title, text) in [
        ("Project:Commons", format!("An open page. {OPEN_BODY}")),
        ("Project:Boilerplate", "Boilerplate.".to_string()),
        ("Project:Hush", "Public.".to_string()),
    ] {
        ok(&alice.api_post(&edit(title, &text, "ordinary")).await);
    }

    // The page that will be confidential to a group, with two revisions, the first with a
    // text, a link and a category of its own, and a subpage it encloses.
    let sealed = format!("Project:{SEALED_TITLE}");
    let body = |extra: &str| {
        format!(
            "{SEALED_BODY} {SEALED_WORD} {extra} [[Project:Commons]] [[Project:{SEALED_WANTED}]] {{{{Project:Boilerplate}}}} [[Category:{SEALED_CATEGORY}]]"
        )
    };
    ok(&alice
        .api_post(&edit(
            &sealed,
            &body(&format!(
                "{FIRST_BODY} [[Project:{FIRST_LINK}]] [[Category:{FIRST_CATEGORY}]]"
            )),
            SEALED_SUMMARY,
        ))
        .await);
    ok(&alice
        .api_post(&edit(&sealed, &body(SEALED_SECOND), SEALED_SUMMARY))
        .await);
    let sub = format!("{sealed}/{SUB_TITLE}");
    ok(&alice.api_post(&edit(&sub, SUB_BODY, "ordinary")).await);

    // A main-namespace page: `GET /resolve` names a page by its title there.
    ok(&alice.api_post(&edit(MAIN_TITLE, "Main.", "ordinary")).await);

    // A page that will be confidential to the group and then deleted.
    let gone = format!("Project:{GONE_TITLE}");
    ok(&alice.api_post(&edit(&gone, GONE_BODY, GONE_SUMMARY)).await);

    // An open redirect to one that will be confidential: where the second leads is the
    // confidential page's content, which a report of double redirects must not carry.
    ok(&alice
        .api_post(&edit(
            "Project:Hop",
            "#REDIRECT [[Project:Midway]]",
            "ordinary",
        ))
        .await);
    ok(&alice
        .api_post(&edit(
            "Project:Midway",
            &format!("#REDIRECT [[Project:{FINAL_TITLE}]]"),
            "ordinary",
        ))
        .await);

    // A title that will be reserved, confidential to the group: nothing is written for it
    // until then.
    let reserved = format!("Project:{RESERVED_TITLE}");

    // The properties: a string, an identifier, a link to an item, and *part of*, which
    // names *has part* as its inverse under the role bound to it (06 §7.5).
    let property = |label: &str, datatype: &str| {
        format!(
            "action=wbeditentity&new=property&data={}&token={t}",
            enc(
                &json!({"labels": {"en": {"language": "en", "value": label}},
                    "datatype": datatype})
                .to_string()
            )
        )
    };
    let id_of = |made: &Value| {
        made["entity"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{made}"))
            .to_string()
    };
    let notes = id_of(&alice.api_post(&property("Notes", "string")).await);
    let catalog = id_of(&alice.api_post(&property("Catalog", "external-id")).await);
    let related = id_of(&alice.api_post(&property("Related", "wikibase-item")).await);
    let part_of = id_of(&alice.api_post(&property("Part of", "wikibase-item")).await);
    let has_part = id_of(&alice.api_post(&property("Has part", "wikibase-item")).await);
    let inverse = id_of(
        &alice
            .api_post(&property("Inverse property", "wikibase-property"))
            .await,
    );
    let pair = json!({"claims": [
        {"mainsnak": {"snaktype": "value", "property": inverse,
            "datavalue": {"value": {"entity-type": "property", "id": has_part},
                "type": "wikibase-entityid"}},
         "type": "statement", "rank": "normal"},
    ]});
    let paired = alice
        .api_post(&format!(
            "action=wbeditentity&id={part_of}&data={}&token={t}",
            enc(&pair.to_string())
        ))
        .await;
    assert!(paired.get("error").is_none(), "{paired}");
    bind(database, "inverse-property", &inverse).await;
    // The same thing as an open item of the loaded source, whose fused body therefore says
    // what is projected onto this one.
    let whole = id_of(
        &alice
            .api_post(&format!(
                "action=wbeditentity&new=item&data={}&ts-sameas={LOADED_OPEN}&token={t}",
                enc(&json!({"labels": {"en": {"language": "en", "value": "A whole"}}}).to_string())
            ))
            .await,
    );

    // The item that will be confidential to the group, in two change sets: the first says
    // a label and a description the second replaces, and the second its statements. An
    // open item and page then name it by its ID.
    let data = json!({
        "labels": {"en": {"language": "en", "value": ITEM_FIRST_LABEL}},
        "descriptions": {"en": {"language": "en", "value": ITEM_FIRST_DESC}},
    });
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&summary={ITEM_SUMMARY}&token={t}",
            enc(&data.to_string())
        ))
        .await;
    let entity = id_of(&made);
    let first = made["entity"]["lastrevid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{made}"));
    // An open item minted as the same thing as an item of the loaded source.
    let linked = id_of(
        &alice
            .api_post(&format!(
                "action=wbeditentity&new=item&data={}&ts-sameas=lb:{ITEM_SAME}&token={t}",
                enc(
                    &json!({"labels": {"en": {"language": "en", "value": "A linked item"}}})
                        .to_string()
                )
            ))
            .await,
    );
    let data = json!({
        "labels": {"en": {"language": "en", "value": ITEM_LABEL}},
        "descriptions": {"en": {"language": "en", "value": ITEM_DESCRIPTION}},
        "aliases": {"en": [{"language": "en", "value": ITEM_ALIAS}]},
        "claims": [
            {"mainsnak": {"snaktype": "value", "property": notes,
                "datavalue": {"value": ITEM_VALUE, "type": "string"}},
             "type": "statement", "rank": "normal"},
            {"mainsnak": {"snaktype": "value", "property": catalog,
                "datavalue": {"value": ITEM_EXTERNAL, "type": "string"}},
             "type": "statement", "rank": "normal"},
            {"mainsnak": {"snaktype": "value", "property": part_of,
                "datavalue": {"value": {"entity-type": "item", "id": whole},
                    "type": "wikibase-entityid"}},
             "type": "statement", "rank": "normal"},
        ],
    });
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&id={entity}&data={}&summary={ITEM_SUMMARY}&token={t}",
            enc(&data.to_string())
        ))
        .await;
    let second = made["entity"]["lastrevid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{made}"));
    let entity_revs = vec![first, second];
    let numeric: u64 = entity
        .trim_start_matches(char::is_alphabetic)
        .parse()
        .unwrap();
    let data = json!({
        "labels": {"en": {"language": "en", "value": format!("An open item {OPEN_LABEL}")}},
        "claims": [{"mainsnak": {"snaktype": "value", "property": related,
            "datavalue": {"value": {"entity-type": "item", "numeric-id": numeric, "id": entity},
                "type": "wikibase-entityid"}},
            "type": "statement", "rank": "normal"}],
    });
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            enc(&data.to_string())
        ))
        .await;
    let open_entity = id_of(&made);
    ok(&alice
        .api_post(&edit(
            "Project:Mentions",
            &format!("See [[Item:{entity}]]."),
            "ordinary",
        ))
        .await);
    // An item that a set will make confidential, and one its own restriction will. No
    // open content names either, so their IDs, numbered from the floor, are tokens; and
    // each has a statement that names the open item, which makes it one of that item's
    // referrers.
    floor(Sequence::Entity("item".into()), ITEM_FLOOR).await;
    let open_numeric: u64 = open_entity
        .trim_start_matches(char::is_alphabetic)
        .parse()
        .unwrap();
    let mut unnamed_items = Vec::new();
    let mut unnamed_rev = 0;
    for label in [SET_ITEM_LABEL, UNNAMED_LABEL] {
        let mut data = json!({
            "labels": {"en": {"language": "en", "value": label}},
            "claims": [{"mainsnak": {"snaktype": "value", "property": related,
                "datavalue": {"value": {"entity-type": "item", "numeric-id": open_numeric,
                    "id": open_entity}, "type": "wikibase-entityid"}},
                "type": "statement", "rank": "normal"}],
        });
        // The unnamed item holds an identifier, which `GET /identifiers` answers with its ID.
        if label == UNNAMED_LABEL {
            data["claims"].as_array_mut().unwrap().push(json!({
                "mainsnak": {"snaktype": "value", "property": catalog, "datatype": "external-id",
                    "datavalue": {"value": SEALED_KEY, "type": "string"}},
                "type": "statement", "rank": "normal"}));
            // And a sitelink, which `GET /sitelinks` lists it for.
            data["sitelinks"] = json!({SEALED_HOST: {"site": SEALED_HOST, "url": SEALED_PAGE}});
        }
        let made = alice
            .api_post(&format!(
                "action=wbeditentity&new=item&data={}&token={t}",
                enc(&data.to_string())
            ))
            .await;
        let id = id_of(&made);
        assert!(id.starts_with("Q7100000"), "numbered from the floor: {id}");
        unnamed_rev = made["entity"]["lastrevid"]
            .as_u64()
            .unwrap_or_else(|| panic!("{made}"));
        unnamed_items.push(id);
    }
    let unnamed = unnamed_items.pop().unwrap();
    let set_entity = unnamed_items.pop().unwrap();
    // The worker runs while the items are still open, as it does on a live instance:
    // their triples are in the update stream before they are restricted.
    app.work_until_idle(100_000).await.unwrap();

    // A thread on a page whose talk page will be confidential; its subject stays open.
    let page_id = |v: &Value| v["query"]["pages"][0]["pageid"].as_u64();
    let info = |title: &str| format!("action=query&prop=info&titles={}", enc(title));
    let hush = page_id(&alice.api(&info("Project:Hush")).await).expect("a page");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                // It mentions two readers who will not be able to read it.
                json!({"target": {"kind": "page", "id": hush}, "subject": THREAD_SUBJECT,
                "text": format!(
                    "{THREAD_TEXT} [[Project:{THREAD_LINK}]] [[User:Carol]] [[User:Bob]]"
                ), "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread_id = r.body["thread"].as_u64().unwrap();
    let post_rev = r.body["revid"].as_u64().unwrap();
    let talk_id = alice
        .rest("GET", &format!("/thread/{thread_id}"), None)
        .await
        .body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();
    // A reply from a second account, which mentions the first: the first is notified of
    // it (0126 §3: an inbox row and a delivery hold what the reply says).
    let dt = colleague.csrf().await;
    let r = colleague
        .rest(
            "POST",
            &format!("/thread/{thread_id}/post"),
            Some(json!({"inReplyTo": post_rev,
                "text": format!("{REPLY_TEXT} [[User:Carol]] [[User:Alice]]"), "token": dt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The account whose name will be hidden, an edit it made to an open page, and its
    // block.
    let mut hidden = account(&alice.router, HIDDEN_USER, "hidden-secret-1234").await;
    let ht = enc(&hidden.csrf().await);
    let r = hidden
        .api_post(&format!(
            "action=edit&title=Project:Commons&appendtext=%20More.&summary=ordinary&token={ht}"
        ))
        .await;
    ok(&r);
    let hidden_key: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2",
            &[&TENANT, &HIDDEN_USER],
        )
        .await
        .unwrap()
        .get(0);
    let r = alice
        .api_post(&format!(
            "action=block&user={HIDDEN_USER}&reason={BLOCK_REASON}&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");

    let (open_threads, listed, listed_id) = open_threads(alice, db, app, &hidden_key).await;

    // A message of the interface overridden on a page.
    ok(&alice
        .api_post(&edit("Interface:Ts-new", MESSAGE_BODY, "ordinary"))
        .await);

    // An uploaded file, with the upload's comment and its page's text (12 §3.1).
    let file = format!("{FILE_TITLE}.png");
    let r = upload(
        alice,
        &at,
        &format!("File:{file}"),
        FILE_COMMENT,
        FILE_TEXT,
        &png(0x5e),
    )
    .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let file_sha = r["upload"]["imageinfo"]["sha256"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_string();

    let pages = alice
        .api(&format!(
            "action=query&prop=info%7Crevisions&rvprop=ids&titles={}",
            enc(&format!(
                "{sealed}|{sub}|Item:{entity}|{MAIN_TITLE}|Item:{unnamed}|File:{file}"
            ))
        ))
        .await;
    let find = |title: &str| {
        pages["query"]["pages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"].as_str().is_some_and(|t| t.ends_with(title)))
            .unwrap_or_else(|| panic!("no {title} in {pages}"))
            .clone()
    };
    let sealed_id = find(SEALED_TITLE)["pageid"].as_u64().unwrap();
    let sub_id = find(SUB_TITLE)["pageid"].as_u64().unwrap();
    let entity_page = find(&entity)["pageid"].as_u64().unwrap();
    let main_id = find(MAIN_TITLE)["pageid"].as_u64().unwrap();
    let unnamed_page = find(&unnamed)["pageid"].as_u64().unwrap();
    let file_page = find(&file)["pageid"].as_u64().unwrap();
    let revs = alice
        .api(&format!(
            "action=query&prop=revisions&rvprop=ids&rvlimit=10&titles={}",
            enc(&sealed)
        ))
        .await;
    let mut sealed_revs = Vec::new();
    for r in revs["query"]["pages"][0]["revisions"].as_array().unwrap() {
        sealed_revs.push(r["revid"].as_u64().unwrap());
    }
    sealed_revs.sort_unstable();
    assert_eq!(sealed_revs.len(), 2, "{revs}");
    // The confidential targets' IDs that no open content names. Two are not among them:
    // the sealed item, which an open item's statement and an open page's link name, and
    // the page an open thread is listed on, which that thread's `attach` event and
    // revision name by its ID (0056 Q8).
    let mut marked = vec![kept(set_entity.clone()), kept(unnamed.clone()), LOADED];
    for id in [
        sealed_id,
        sub_id,
        talk_id,
        thread_id,
        entity_page,
        main_id,
        unnamed_page,
        file_page,
    ] {
        assert!(id > PAGE_FLOOR, "numbered from the floor: {id}");
        marked.push(kept(id.to_string()));
    }
    // The stored reports are built on their first read and kept from then on (21 §2), so
    // the wanted pages and categories of the fixtures are rows of a table.
    let wanted = alice
        .api("action=query&list=querypage&qppage=Wantedpages&qplimit=max")
        .await;
    assert!(wanted.get("error").is_none(), "{wanted}");
    let reports = alice.rest("GET", "/reports", None).await;
    let mut names = Vec::new();
    collect_names(&reports.body, &mut names);
    assert!(!names.is_empty(), "no report is listed: {}", reports.body);
    // The worker: every projection has folded what was planted.
    app.work_until_idle(100_000).await.unwrap();
    let mut f = Fixtures {
        sealed,
        sealed_id,
        sealed_revs,
        sub,
        sub_id,
        talk_id,
        thread_id,
        post_rev,
        entity,
        linked,
        whole,
        tokens: vec![kept(file_sha)],
        file,
        file_page,
        listed,
        catalog,
        set_entity,
        entity_page,
        entity_revs,
        hidden_key,
        reserved,
        namespaces: BTreeSet::new(),
        records: Vec::new(),
        reports: names,
        gone,
        jobs: Vec::new(),
        cursor: String::new(),
        open_threads,
        listed_id,
        open_entity,
        unnamed,
        unnamed_page,
        unnamed_rev,
        main_id,
        ids: marked,
        late_pages: Vec::new(),
    };
    let (records, namespaces) = positions(db, &f).await;
    f.records = records;
    f.namespaces = namespaces;
    f
}

/// Two threads on an open page, which every reader may read, and the page the first is
/// also listed on, by its title and its ID (the audit's R16): once that page and its talk
/// page are confidential to the group ([`restrict`]), the listing, which carries the talk
/// page's title, is the group's; and the second is imported, its first post signed
/// upstream by the account whose name is hidden, so the DiscussionTools name and ID made
/// of that name are the suppression group's.
async fn open_threads(
    alice: &mut Client,
    db: &tokio_postgres::Client,
    app: &App,
    hidden_key: &str,
) -> (Vec<u64>, String, u64) {
    let at = alice.csrf().await;
    let t = enc(&at);
    let listed = format!("Project:{LISTED_TITLE}");
    let r = alice
        .api_post(&format!(
            "action=edit&title={}&text=Listed.&summary=ordinary&token={t}",
            enc(&listed)
        ))
        .await;
    let listed_id = r["edit"]["pageid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{r}"));
    let commons = commons_id(db).await;
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": commons}, "subject": "Plans",
                "text": "In the open.", "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{thread}/attach"),
            Some(json!({"target": {"kind": "page", "id": listed_id},
                "base": r.body["base"], "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    let imported = imported_thread(app, hidden_key, commons, "Old plans").await;
    (vec![thread, imported], listed, listed_id)
}

/// The open page `Project:Commons`.
async fn commons_id(db: &tokio_postgres::Client) -> u64 {
    let commons: i64 = db
        .query_one(
            "SELECT page_id FROM view.page WHERE tenant = $1 AND ns = 4 AND title = 'Commons'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    commons.cast_unsigned()
}

/// Imports a thread named `name` on the open page `commons`, its first post signed
/// upstream by the account whose name is hidden: the DiscussionTools name and ID made of
/// that name are the suppression group's.
async fn imported_thread(app: &App, hidden_key: &str, commons: u64, name: &str) -> u64 {
    use scatter_threads::{ImportedFrom, Limits, Target, ThreadOp, Writer};
    use triplespace_api_ingest::threads::{ThreadWrite, write};
    let underscored = name.replace(' ', "_");
    let time = "2019-04-12T09:30:00.000Z";
    let store = app.store();
    let mut cx = scatter_projection::Backend::begin(store).await.unwrap();
    let imported = write(
        store,
        app.pipeline(),
        &mut cx,
        &scatter_ingest::Request::new(
            TENANT,
            scatter_ingest::Attestation::by(hidden_key),
            triplespace_api_action::edit::now_micros(),
        ),
        ThreadWrite {
            thread: None,
            op: ThreadOp::Create {
                name: name.into(),
                target: Target::Page(commons),
                also: Vec::new(),
                status: None,
                pinned: false,
                media_type: Some(scatter_threads::WIKITEXT.to_string()),
                imported_from: Some(ImportedFrom {
                    name: Some(format!("c-{HIDDEN_USER}-{time}")),
                    id: Some(format!("c-{HIDDEN_USER}-{time}-{underscored}")),
                    legacy_id: Some(format!("c-{HIDDEN_USER}_-{time}-{underscored}")),
                    signed_as: Some(HIDDEN_USER.to_string()),
                    timestamp: Some(time.to_string()),
                    ..ImportedFrom::default()
                }),
            },
            text: Some("Imported.".into()),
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
    imported.thread
}

pub(super) async fn set_setting(database: &str, key: &str, value: &str) {
    settings::run(settings::Settings::Set(settings::Set {
        at: settings::Where {
            key_file: super::key_file(database),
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
    .unwrap_or_else(|e| panic!("set {key}: {e}"));
}

/// Two exports of the sealed page, queued by the insider: one run to its end, whose file
/// holds the page, and one left waiting. Their parameters name the page.
pub(super) async fn exports(
    alice: &mut Client,
    database: &str,
    app: &App,
    sealed: &str,
) -> Vec<u64> {
    use triplespace_api_ingest::jobs;
    // Over this many revisions an export is a job (21 §4.2).
    set_setting(database, "export.sync_revisions", "1").await;
    let at = alice.csrf().await;
    let mut out = Vec::new();
    for _ in 0..2 {
        let r = alice
            .rest(
                "POST",
                "/export",
                Some(json!({"pages": [sealed], "history": true, "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
        out.push(r.body["job"].as_u64().expect("a job"));
    }
    set_setting(database, "export.sync_revisions", "5000").await;
    let runner = jobs::Runner::new("marker").with_work(
        jobs::Kind::Export,
        triplespace_api_rest::export_job::export_work(app.clone()),
    );
    let ran = Box::pin(jobs::run_once(
        app.store(),
        app.pipeline(),
        &runner,
        triplespace_cli::common::now,
    ))
    .await
    .expect("the pass")
    .expect("a job waited");
    assert_eq!((ran.job_id, ran.error), (out[0], None));
    out
}

/// An entity source of the tenant's, `lb`, with two items loaded from a dump (0078 §4;
/// 0092 §4): [`LOADED`], which the fixtures make confidential, and [`LOADED_OPEN`]. A load
/// writes through its own path: change sets in the source's partition that the activity
/// projection keeps no row for, and rows of `view.entity_source` that the mirror's status
/// counts.
pub(super) async fn loaded_source(database: &str) {
    declare_source(database, TENANT).await;
    load_source(
        database,
        TENANT,
        "marker",
        &[(LOADED, LOADED_LABEL), (LOADED_OPEN, "An open loaded item")],
    )
    .await;
}

/// Declares the entity source `lb` on `tenant` (0078 §1).
pub(super) async fn declare_source(database: &str, tenant: &str) {
    use triplespace_cli::source;
    source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: source::At {
                key_file: super::key_file(database),
                database: database.to_string(),
                tenant: tenant.into(),
            },
            name: "lb".into(),
            reason: "the marker test".into(),
        },
        label: "A source".into(),
        types: vec!["Q=item".into(), "P=property".into()],
        iri: "https://lb.example/entity/{upstream_id}".into(),
        api: None,
        entity_data: None,
        revision_ids: false,
        licence: None,
        namespace: None,
        namespace_aliases: vec![],
    }))
    .await
    .expect("source add");
}

/// Loads the source `lb` of `tenant` from a dump that holds `items`, each an ID and its
/// English label, as `version` (0078 §4).
pub(super) async fn load_source(
    database: &str,
    tenant: &str,
    version: &str,
    items: &[(&str, &str)],
) {
    load_from_source(database, tenant, version, items, false).await;
}

/// [`load_source`], or a snapshot, which deletes what the source had and the dump has not.
pub(super) async fn load_from_source(
    database: &str,
    tenant: &str,
    version: &str,
    items: &[(&str, &str)],
    snapshot: bool,
) {
    use triplespace_cli::sync;
    let lines: Vec<String> = items
        .iter()
        .map(|(id, label)| {
            json!({"type": "item", "id": id.trim_start_matches("lb:"),
                "labels": {"en": {"language": "en", "value": label}},
                "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": {}})
            .to_string()
        })
        .collect();
    // In the instance's own directory: the tests of this binary run together, and each
    // load removes its dump.
    let dump =
        super::key_file(database).with_file_name(format!("marker-dump-{tenant}-{version}.json"));
    std::fs::write(&dump, format!("[\n{}\n]\n", lines.join(",\n"))).unwrap();
    // A source's load runs as an account of its tenant (01 §1.4; 08 §8.1).
    let owner: String = triplespace_cli::common::connect(database)
        .await
        .unwrap()
        .query_one(
            "SELECT actor_key FROM view.membership WHERE tenant = $1 AND \"group\" = 'owner' ORDER BY actor_key LIMIT 1",
            &[&tenant],
        )
        .await
        .unwrap()
        .get(0);
    sync::run(sync::Sync {
        job_id: None,
        database: database.to_string(),
        provider: None,
        tenant: Some(tenant.into()),
        source: Some("lb".into()),
        dump: Some(dump.clone()),
        version: Some(version.into()),
        snapshot,
        threshold: 100,
        batch: 50,
        rejects: None,
        no_bootstrap: false,
        writers: sync::WRITERS,
        no_gap_check: true,
        keep_stream: false,
        subsidiary: Some(owner),
    })
    .await
    .expect("the load");
    let _ = std::fs::remove_file(dump);
}

/// Turns the tenant's update stream on (02 §6.4), before anything is written.
pub(super) async fn updates_on(alice: &mut Client, db: &tokio_postgres::Client) {
    let at = alice.csrf().await;
    let base = alice.rest("GET", "/settings", None).await.body["base"].clone();
    let r = alice
        .rest(
            "PATCH",
            "/settings",
            Some(json!({"set": {"updates.enabled": true}, "base": base, "token": at})),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    triplespace_rdf::updates::reconcile(db).await.unwrap();
}

/// Every string under a `name` key, wherever it is: the reports' names.
fn collect_names(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                if k == "name"
                    && let Some(s) = v.as_str()
                {
                    out.push(s.to_string());
                }
                collect_names(v, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| collect_names(v, out)),
        _ => {}
    }
}

/// Every token is where its reader inside the group expects it: the fixtures were built
/// as meant, and no probe has changed them.
async fn intact(alice: &mut Client, f: &Fixtures, when: &str) {
    let page = alice
        .api(&format!(
            "action=query&prop=revisions&rvprop=content%7Ccomment&rvslots=main&titles={}",
            enc(&format!("{}|{}", f.sealed, f.sub))
        ))
        .await
        .to_string();
    for t in [SEALED_BODY, SEALED_SECOND, SEALED_SUMMARY, SUB_BODY] {
        assert!(page.contains(t), "{when}: {t} is not in {page}");
    }
    let item = alice
        .api(&format!("action=wbgetentities&ids={}", f.entity))
        .await
        .to_string();
    for t in [ITEM_LABEL, ITEM_DESCRIPTION, ITEM_ALIAS, ITEM_VALUE] {
        assert!(item.contains(t), "{when}: {t} is not in {item}");
    }
    let thread = alice
        .rest("GET", &format!("/thread/{}", f.thread_id), None)
        .await
        .body
        .to_string();
    for t in [THREAD_SUBJECT, THREAD_TEXT] {
        assert!(thread.contains(t), "{when}: {t} is not in {thread}");
    }
    // What was written once the restrictions stood ([`fixtures`]) is there for the insider
    // too: were it not, no reader being sent it would show nothing.
    if let Some((late, _)) = f.late_pages.first() {
        assert!(thread.contains(LATE_REPLY), "{when}: {thread}");
        let page = alice
            .api(&format!(
                "action=query&prop=revisions&rvprop=content&rvslots=main&titles={}",
                enc(late)
            ))
            .await
            .to_string();
        assert!(page.contains(LATE_SUB_BODY), "{when}: {page}");
        let log = alice
            .api("action=query&list=logevents&leprop=comment%7Ctitle&lelimit=500")
            .await
            .to_string();
        assert!(log.contains(LATE_RIGHTS_REASON), "{when}: {log}");
        assert_eq!(
            f.open_threads.len(),
            3,
            "{when}: the second imported thread"
        );
    }
    let history = alice
        .api("action=query&prop=revisions&rvprop=user&rvlimit=10&titles=Project:Commons")
        .await
        .to_string();
    assert!(history.contains(HIDDEN_USER), "{when}: {history}");
}

fn listed(list: &[(&'static str, &'static str)]) -> BTreeSet<String> {
    list.iter().map(|(k, _)| (*k).to_string()).collect()
}

/// 0118 §12 rule 4 (09 §9.8; §5.8 case 10): no operation the server serves answers a
/// reader with a token of a target that reader may not read, on a tenant with confidential
/// targets and on a private one.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn no_operation_answers_with_a_marker_its_reader_may_not_read() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let started = Instant::now();
    let (database, _, mut alice) = instance("marker").await;
    // Before the update stream is on: a load refills the stream when it ends and begins a
    // new epoch of it (0032 A18).
    loaded_source(&database).await;
    // A second server on the database with no rate limits, which are set before a
    // server's first request: a probe refused for being one of many proves nothing, and
    // the report counts any that is. Alice's session is the database's, and holds.
    let app = super::unlimited(
        &database,
        triplespace_cli::common::farm_at(&database).await.unwrap(),
    );
    alice.router = router_with(app.clone(), triplespace_api_rest::routes());
    let router = alice.router.clone();
    let db = direct(&database).await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Alice", "suppress").await;
    let bob = account(&router, "Bob", "bob-secret-1234").await;
    grant(&app, "Bob", "sysop").await;
    let carol = account(&router, "Carol", "carol-secret-1234").await;
    // A second member of the group, who writes what the insider is notified of.
    let mut dana = account(&router, "Dana", "dana-secret-1234").await;
    grant(&app, "Dana", "board").await;
    let anon = Client {
        router: router.clone(),
        cookie: None,
    };
    // Where a job's file is kept, and the update stream, on before the first fixture.
    let blobs = std::env::temp_dir().join(format!("ts-marker-blobs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&blobs);
    app.set_blobs(scatter_blob::BlobStore::filesystem(&blobs).unwrap());
    // The stream is filled by the worker, and holds what is written after that.
    updates_on(&mut alice, &db).await;
    app.work_until_idle(100_000).await.unwrap();
    let began = triplespace_rdf::updates::head(&db, TENANT)
        .await
        .unwrap()
        .expect("the update stream is on")
        .cursor;
    let mut f = fixtures(&database, &mut alice, &mut dana, &db, &app).await;
    f.jobs = exports(&mut alice, &database, &app, &f.sealed).await;
    // The worker: the stored reports, the update stream and every other queue.
    app.work_until_idle(100_000).await.unwrap();
    f.cursor = began.to_string();
    intact(&mut alice, &f, "before any probe").await;

    let modules = modules(&mut alice).await;
    let probes = reads(&f, &modules);
    let inside = Who::new("Alice", Some("owner-secret-1234"), alice).await;
    let mut outsiders = vec![
        Who::new("anonymous", None, anon).await,
        Who::new("Carol", Some("carol-secret-1234"), carol).await,
        Who::new("Bob (sysop)", Some("bob-secret-1234"), bob).await,
    ];

    // Confidential targets on an open tenant: the reads, with the insider as the control,
    // and then the writes.
    let mut report = Report::default();
    let sealed = Marks {
        tokens: SEALED.iter().chain(&f.tokens).copied().collect(),
        ids: f.ids.clone(),
    };
    read_all(
        &router,
        &probes,
        Some(&inside),
        &outsiders,
        &sealed,
        &mut report,
    )
    .await;
    write_all(&router, &f, &modules, &mut outsiders, &sealed, &mut report).await;
    let mut inside = inside;
    inside.ensure().await;
    intact(&mut inside.client, &f, "after the probes").await;

    // The tenant made private: an outsider is sent no token at all, of the confidential
    // targets or of the open ones.
    common::write_acl(
        &db,
        TENANT,
        &format!("acl:tenant:{TENANT}"),
        "board",
        "confidential",
        None,
    )
    .await;
    for who in &mut outsiders {
        who.ensure().await;
    }
    let every = Marks {
        tokens: SEALED
            .iter()
            .chain(&f.tokens)
            .chain(OPEN)
            .copied()
            .collect(),
        ids: f.ids.clone(),
    };
    let mut private = Report::default();
    read_all(&router, &probes, None, &outsiders, &every, &mut private).await;

    // What was served and is not live must be listed, and what is listed must be so.
    let served: BTreeSet<String> = probes.iter().map(|p| p.key.clone()).collect();
    let quiet = listed(QUIET);
    let unfilled = listed(UNFILLED);
    let dark: BTreeSet<String> = served.difference(&report.live).cloned().collect();
    let expected: BTreeSet<String> = quiet.union(&unfilled).cloned().collect();
    let unlisted: Vec<&String> = dark.difference(&expected).collect();
    let stale: Vec<&String> = expected.difference(&dark).collect();

    let known: BTreeSet<(String, &str)> = KNOWN
        .iter()
        .map(|(k, t, _)| ((*k).to_string(), *t))
        .collect();
    let mut found: BTreeSet<(String, &str)> = BTreeSet::new();
    let mut new = Vec::new();
    for (phase, r) in [("confidential", &report), ("private", &private)] {
        for ((key, token), (readers, request)) in &r.findings {
            found.insert((key.clone(), *token));
            if !known.contains(&(key.clone(), *token)) {
                new.push(format!(
                    "  [{phase}] {key} sent {token} to {readers:?}\n      {request}"
                ));
            }
        }
    }
    let fixed: Vec<&(String, &str)> = known.difference(&found).collect();
    let unnamed: Vec<&str> = NAMES
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| !report.named.contains(*k))
        .collect();

    eprintln!(
        "marker: {} operations ({} live, {} quiet, {} unfilled), {} + {} requests, {} findings ({} known), {:.0?}",
        served.len(),
        report.live.len(),
        quiet.len(),
        unfilled.len(),
        report.requests,
        private.requests,
        found.len(),
        known.len(),
        started.elapsed(),
    );
    let mut problems = Vec::new();
    if !new.is_empty() {
        problems.push(format!(
            "tokens sent to readers who may not read them:\n{}",
            new.join("\n")
        ));
    }
    if !fixed.is_empty() {
        problems.push(format!(
            "known leaks that no longer show; take them out of KNOWN: {fixed:?}"
        ));
    }
    if !unlisted.is_empty() {
        problems.push(format!(
            "reads the insider got no token from, in neither QUIET nor UNFILLED:\n  {}",
            unlisted
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("\n  ")
        ));
    }
    if !stale.is_empty() {
        problems.push(format!(
            "listed in QUIET or UNFILLED, but live or not served: {stale:?}"
        ));
    }
    if !unnamed.is_empty() {
        problems.push(format!(
            "listed in NAMES, but no outsider was sent an ID by it: {unnamed:?}"
        ));
    }
    let mut erred: BTreeSet<String> = BTreeSet::new();
    for (phase, r) in [("confidential", &report), ("private", &private)] {
        if !r.vacuous.is_empty() {
            problems.push(format!(
                "[{phase}] probes that did not run (a limit or a timeout): {:#?}",
                r.vacuous
            ));
        }
        for (key, what) in &r.errors {
            erred.insert(key.clone());
            if !ERRORS.iter().any(|(k, _)| k == key) {
                problems.push(format!("[{phase}] a server error from {key}: {what}"));
            }
        }
    }
    for (key, _) in ERRORS {
        if !erred.contains(*key) {
            problems.push(format!(
                "a known server error no longer shows; take it out of ERRORS: {key}"
            ));
        }
    }
    caching(&report, &private, &mut problems);
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}
