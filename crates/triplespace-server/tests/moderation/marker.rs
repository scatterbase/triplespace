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

use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use scatter_log_postgres::sequences::Sequence;

type Dict = BTreeMap<&'static str, String>;

/// Tokens of the confidential fixtures: no reader outside the `board` group, and for the
/// hidden account outside `suppress`, is sent one.
const SEALED_TITLE: &str = "Sealedtitle8841";
const SEALED_BODY: &str = "sealedbody8842";
const SEALED_WORD: &str = "quokkasealed";
const SEALED_SUMMARY: &str = "sealedsummary8843";
const SUB_TITLE: &str = "Subleaf8844";
const SUB_BODY: &str = "subbody8845";
const ITEM_LABEL: &str = "itemlabel8846";
const ITEM_DESCRIPTION: &str = "itemdesc8847";
const ITEM_ALIAS: &str = "itemalias8848";
const ITEM_VALUE: &str = "itemvalue8849";
const THREAD_SUBJECT: &str = "Threadsubject8850";
const THREAD_TEXT: &str = "threadtext8851";
pub(super) const HIDDEN_USER: &str = "Hiddenuser8852";
const RESERVED_TITLE: &str = "Reservedtitle8853";
const SEALED_SECOND: &str = "sealedsecond8855";
const SEALED_CATEGORY: &str = "Sealedcat8856";
const MESSAGE_BODY: &str = "messagebody8857";
const SET_NAME: &str = "Setname8854";
const BLOCK_REASON: &str = "blockreason8858";
const SEALED_WANTED: &str = "Sealedwanted8863";
const GONE_TITLE: &str = "Sealedgone8864";
const GONE_BODY: &str = "sealedgonebody8865";
const REPLY_TEXT: &str = "replytext8866";
const GONE_SUMMARY: &str = "sealedgonesummary8867";
const FINAL_TITLE: &str = "Finalstop8868";
const SET_ITEM_LABEL: &str = "setitemlabel8869";
const LISTED_TITLE: &str = "Listedtitle8870";
const UNNAMED_LABEL: &str = "unnamedlabel8871";
const MAIN_TITLE: &str = "Sealedmain8872";
const LOADED_LABEL: &str = "loadedlabel8873";
/// The confidential item's identifier: what `GET /identifiers` is asked for. A request
/// carries it, so it is not looked for; the item's ID in the answer is.
const SEALED_KEY: &str = "sealedkey8874";
const SEALED: &[&str] = &[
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
    MAIN_TITLE,
    LOADED_LABEL,
];

/// Where the fixtures' items and pages are numbered from, and the confidential item of the
/// loaded source: numbers of eight digits, which nothing else in an answer is.
const ITEM_FLOOR: u64 = 71_000_000;
const PAGE_FLOOR: u64 = 72_000_000;
const LOADED: &str = "lb:Q73000001";
/// The source's other item, which every reader may read.
const LOADED_OPEN: &str = "lb:Q73000002";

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
    (
        "GET /file/{title}",
        "a file's versions, with who uploaded each and why (12 §5.3): no fixture uploads a file",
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

struct Got {
    status: u16,
    /// The headers and the body, in lower case.
    text: String,
}

/// One request, with no session kept from its answer. An event stream is read for a
/// moment and then left.
async fn ask(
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
            };
        }
        _ => {
            return Got {
                status: 0,
                text: String::new(),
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
    text.push_str(&String::from_utf8_lossy(&bytes));
    Got {
        status,
        text: text.to_lowercase(),
    }
}

/// What is looked for in an answer: the fixtures' tokens, found anywhere, and their IDs,
/// found whole.
struct Marks {
    tokens: Vec<&'static str>,
    ids: Vec<&'static str>,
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
fn holds_id(text: &str, id: &str) -> bool {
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
    fn leaked(&self, key: &str, request: &str, got: &Got) -> Vec<&'static str> {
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
struct Who {
    name: &'static str,
    password: Option<&'static str>,
    client: Client,
    csrf: String,
}

impl Who {
    async fn new(name: &'static str, password: Option<&'static str>, mut client: Client) -> Self {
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
struct Module {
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
async fn modules(alice: &mut Client) -> Vec<Module> {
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
    sealed: String,
    sealed_id: u64,
    sealed_revs: Vec<u64>,
    sub: String,
    sub_id: u64,
    talk_id: u64,
    thread_id: u64,
    post_rev: u64,
    entity: String,
    /// An `external-id` property, which the unnamed item holds [`SEALED_KEY`] for:
    /// `GET /identifiers` answers with the item's ID.
    catalog: String,
    /// An item that is confidential through the set it is in.
    set_entity: String,
    entity_page: u64,
    entity_revs: Vec<u64>,
    hidden_key: String,
    reserved: String,
    namespaces: BTreeSet<i64>,
    /// The log positions of the confidential targets' records.
    records: Vec<(u64, i64)>,
    reports: Vec<String>,
    /// A deleted page that was confidential to the group.
    gone: String,
    /// Export jobs of the insider's that name the sealed page: one finished, one waiting.
    jobs: Vec<u64>,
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
    ids: Vec<&'static str>,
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
        ];
        ids.extend(&self.open_threads);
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

/// The dictionaries the Action API's modules are filled from: one fixture, addressed one
/// way, in each.
fn bundles(f: &Fixtures) -> Vec<Dict> {
    let mut out = vec![Dict::new()];
    let titles = [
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
    ];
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
            // A file's title (12 §5.3): no fixture uploads one.
            "title" if path.starts_with("/file/") => vec!["Example.png".to_string()],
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
struct Probe {
    key: String,
    uri: String,
}

fn reads(f: &Fixtures, modules: &[Module]) -> Vec<Probe> {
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
                    if c.public() {
                        anonymous_public.insert(key.clone());
                    } else {
                        anonymous_private.insert(key.clone());
                        if !listed_private.contains(key) {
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

/// Builds the fixtures as Alice, who is in `board` and `suppress`.
#[allow(clippy::too_many_lines)]
pub(super) async fn fixtures(
    alice: &mut Client,
    colleague: &mut Client,
    db: &tokio_postgres::Client,
    app: &App,
) -> Fixtures {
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

    // A page confidential to a group, with two revisions, and a subpage it encloses.
    let sealed = format!("Project:{SEALED_TITLE}");
    let body = |extra: &str| {
        format!(
            "{SEALED_BODY} {SEALED_WORD} {extra} [[Project:Commons]] [[Project:{SEALED_WANTED}]] {{{{Project:Boilerplate}}}} [[Category:{SEALED_CATEGORY}]]"
        )
    };
    ok(&alice
        .api_post(&edit(&sealed, &body(""), SEALED_SUMMARY))
        .await);
    ok(&alice
        .api_post(&edit(&sealed, &body(SEALED_SECOND), SEALED_SUMMARY))
        .await);
    let r = alice
        .api_post(&format!(
            "action=protect&title={}&protections=read%3Dboard&token={t}",
            enc(&sealed)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let sub = format!("{sealed}/{SUB_TITLE}");
    ok(&alice.api_post(&edit(&sub, SUB_BODY, "ordinary")).await);

    // A main-namespace page confidential to the group: `GET /resolve` names a page by
    // its title there.
    ok(&alice.api_post(&edit(MAIN_TITLE, "Main.", "ordinary")).await);
    let r = alice
        .api_post(&format!(
            "action=protect&title={MAIN_TITLE}&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");

    // A page confidential to the group and then deleted: its group's sysops read its
    // deleted revisions, and a sysop outside the group does not (09 §5.2).
    let gone = format!("Project:{GONE_TITLE}");
    ok(&alice.api_post(&edit(&gone, GONE_BODY, GONE_SUMMARY)).await);
    for request in [
        format!(
            "action=protect&title={}&protections=read%3Dboard&token={t}",
            enc(&gone)
        ),
        format!(
            "action=delete&title={}&reason=ordinary&token={t}",
            enc(&gone)
        ),
    ] {
        let r = alice.api_post(&request).await;
        assert!(r.get("error").is_none(), "{r}");
    }

    // An open redirect to a confidential one: where the second leads is the confidential
    // page's content, which a report of double redirects must not carry.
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
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Midway&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");

    // A reserved title confidential to the group.
    let reserved = format!("Project:{RESERVED_TITLE}");
    let r = alice
        .api_post(&format!(
            "action=protect&title={}&protections=create%3Dsysop%7Cread%3Dboard&token={t}",
            enc(&reserved)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");

    // An item confidential to the group, with a statement, and an open item and page
    // that name it by its ID.
    let property = alice
        .api_post(&format!(
            "action=wbeditentity&new=property&data={}&token={t}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Notes"}},"datatype":"string"}"#)
        ))
        .await;
    let notes = property["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{property}"));
    let catalog = alice
        .api_post(&format!(
            "action=wbeditentity&new=property&data={}&token={t}",
            enc(
                r#"{"labels":{"en":{"language":"en","value":"Catalog"}},"datatype":"external-id"}"#
            )
        ))
        .await;
    let catalog = catalog["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{catalog}"))
        .to_string();
    let related = alice
        .api_post(&format!(
            "action=wbeditentity&new=property&data={}&token={t}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Related"}},"datatype":"wikibase-item"}"#)
        ))
        .await;
    let related = related["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{related}"))
        .to_string();
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            enc(&json!({"labels": {"en": {"language": "en", "value": ITEM_LABEL}}}).to_string())
        ))
        .await;
    let entity = made["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{made}"))
        .to_string();
    let first = made["entity"]["lastrevid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{made}"));
    let data = json!({
        "descriptions": {"en": {"language": "en", "value": ITEM_DESCRIPTION}},
        "aliases": {"en": [{"language": "en", "value": ITEM_ALIAS}]},
        "claims": [{"mainsnak": {"snaktype": "value", "property": notes,
            "datavalue": {"value": ITEM_VALUE, "type": "string"}},
            "type": "statement", "rank": "normal"}],
    });
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&id={entity}&data={}&token={t}",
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
    let open_entity = made["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{made}"))
        .to_string();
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
        }
        let made = alice
            .api_post(&format!(
                "action=wbeditentity&new=item&data={}&token={t}",
                enc(&data.to_string())
            ))
            .await;
        let id = made["entity"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{made}"))
            .to_string();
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
    // The loaded source's first item is confidential too (the mirror, and every read of
    // an entity that a load wrote).
    for id in [entity.as_str(), unnamed.as_str(), LOADED] {
        let r = alice
            .rest(
                "PUT",
                &format!("/acl/entity/{}", enc(id)),
                Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{id}: {}", r.body);
    }

    // A thread on a talk page confidential to the group; its subject stays open.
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
                "text": format!("{THREAD_TEXT} [[User:Carol]] [[User:Bob]]"), "token": at}),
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
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{talk_id}"),
            Some(json!({"restrictions": {"read": {"group": "board"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // A reply from another member of the group, once the thread is confidential: the
    // insider is notified of it, and the reader it mentions must not be.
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

    // An account whose name is hidden, and an edit it made to an open page.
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
    common::write_acl(
        db,
        TENANT,
        &format!("acl:actor:{hidden_key}"),
        "suppress",
        "moderation",
        None,
    )
    .await;

    let r = alice
        .api_post(&format!(
            "action=block&user={HIDDEN_USER}&reason={BLOCK_REASON}&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");

    let (open_threads, listed_id) = open_threads(alice, db, app, &hidden_key).await;

    // A message of the interface overridden on a page confidential to the group.
    ok(&alice
        .api_post(&edit("Interface:Ts-new", MESSAGE_BODY, "ordinary"))
        .await);
    let r = alice
        .api_post(&format!(
            "action=protect&title=Interface:Ts-new&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");

    let pages = alice
        .api(&format!(
            "action=query&prop=info%7Crevisions&rvprop=ids&titles={}",
            enc(&format!(
                "{sealed}|{sub}|Item:{entity}|{MAIN_TITLE}|Item:{unnamed}"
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
    let ids: Vec<String> = [sealed_id, sub_id, talk_id, thread_id]
        .iter()
        .map(u64::to_string)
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
            &[&TENANT, &ids, &entity, &hidden_key],
        )
        .await
        .unwrap();
    let mut sealed_revs = Vec::new();
    let mut namespaces: BTreeSet<i64> = [2, 4, 5, 14, 120].into();
    let mut records = Vec::new();
    for r in &rows {
        records.push((r.get::<_, i64>(0).cast_unsigned(), r.get::<_, i64>(1)));
        if let Some(ns) = r.get::<_, Option<i32>>(4) {
            namespaces.insert(i64::from(ns));
        }
    }
    let revs = alice
        .api(&format!(
            "action=query&prop=revisions&rvprop=ids&rvlimit=10&titles={}",
            enc(&sealed)
        ))
        .await;
    for r in revs["query"]["pages"][0]["revisions"].as_array().unwrap() {
        sealed_revs.push(r["revid"].as_u64().unwrap());
    }
    sealed_revs.sort_unstable();
    assert_eq!(sealed_revs.len(), 2, "{revs}");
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
    ] {
        assert!(id > PAGE_FLOOR, "numbered from the floor: {id}");
        marked.push(kept(id.to_string()));
    }
    // A set confidential to the group, which holds the sealed page.
    let r = alice
        .rest(
            "POST",
            "/acl/set",
            Some(json!({
                "name": SET_NAME,
                "restrictions": {"read": {"group": "board"}},
                "members": [{"kind": "page", "id": sealed_id},
                    {"kind": "entity", "id": set_entity}],
                "token": at,
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let reports = alice.rest("GET", "/reports", None).await;
    let mut names = Vec::new();
    collect_names(&reports.body, &mut names);
    assert!(!names.is_empty(), "no report is listed: {}", reports.body);
    Fixtures {
        sealed,
        sealed_id,
        sealed_revs,
        sub,
        sub_id,
        talk_id,
        thread_id,
        post_rev,
        entity,
        catalog,
        set_entity,
        entity_page,
        entity_revs,
        hidden_key,
        reserved,
        namespaces,
        records,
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
    }
}

/// Two threads on an open page, which every reader may read, and the page the first is
/// also listed on (the audit's R16): that page and its talk page are confidential to the
/// group, so the listing, which carries the talk page's title, is the group's; and the
/// second is imported, its first post signed upstream by the account whose name is hidden,
/// so the DiscussionTools name and ID made of that name are the suppression group's.
async fn open_threads(
    alice: &mut Client,
    db: &tokio_postgres::Client,
    app: &App,
    hidden_key: &str,
) -> (Vec<u64>, u64) {
    use scatter_threads::{ImportedFrom, Limits, Target, ThreadOp, Writer};
    use triplespace_api_ingest::threads::{ThreadWrite, write};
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
    let commons: i64 = db
        .query_one(
            "SELECT page_id FROM view.page WHERE tenant = $1 AND ns = 4 AND title = 'Commons'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let commons = commons.cast_unsigned();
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
    let r = alice
        .api_post(&format!(
            "action=protect&title={}&protections=read%3Dboard&tstalk=1&token={t}",
            enc(&listed)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");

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
                name: "Old plans".into(),
                target: Target::Page(commons),
                also: Vec::new(),
                status: None,
                pinned: false,
                media_type: Some(scatter_threads::WIKITEXT.to_string()),
                imported_from: Some(ImportedFrom {
                    name: Some(format!("c-{HIDDEN_USER}-{time}")),
                    id: Some(format!("c-{HIDDEN_USER}-{time}-Old_plans")),
                    legacy_id: Some(format!("c-{HIDDEN_USER}_-{time}-Old_plans")),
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
    (vec![thread, imported.thread], listed_id)
}

async fn set_setting(database: &str, key: &str, value: &str) {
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
async fn exports(alice: &mut Client, database: &str, app: &App, sealed: &str) -> Vec<u64> {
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
    use triplespace_cli::{source, sync};
    source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: source::At {
                key_file: super::key_file(database),
                database: database.to_string(),
                tenant: TENANT.into(),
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
    let item = |id: &str, label: &str| {
        json!({"type": "item", "id": id.trim_start_matches("lb:"),
            "labels": {"en": {"language": "en", "value": label}},
            "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": {}})
        .to_string()
    };
    let dump = std::env::temp_dir().join(format!("ts-marker-{}.json", std::process::id()));
    std::fs::write(
        &dump,
        format!(
            "[\n{},\n{}\n]\n",
            item(LOADED, LOADED_LABEL),
            item(LOADED_OPEN, "An open loaded item")
        ),
    )
    .unwrap();
    // A source's load runs as an account of its tenant (01 §1.4; 08 §8.1).
    let owner: String = triplespace_cli::common::connect(database)
        .await
        .unwrap()
        .query_one(
            "SELECT actor_key FROM view.membership WHERE tenant = $1 AND \"group\" = 'owner' ORDER BY actor_key LIMIT 1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    sync::run(sync::Sync {
        job_id: None,
        database: database.to_string(),
        provider: None,
        tenant: Some(TENANT.into()),
        source: Some("lb".into()),
        dump: Some(dump.clone()),
        version: Some("marker".into()),
        snapshot: false,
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
    let app = App::new(
        // Fewer connections than probes in flight ([`READS_AT_ONCE`]), so that a handler
        // that takes a second connection from a pool while holding one, rather than its
        // request's ([`triplespace_db::lease`]), deadlocks this test rather than a server.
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
    assert!(app.set_rate_limits(scatter_actors::ratelimit::RateLimitPolicy::default()));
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
    let mut f = fixtures(&mut alice, &mut dana, &db, &app).await;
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
        tokens: SEALED.to_vec(),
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
        tokens: SEALED.iter().chain(OPEN).copied().collect(),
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
