//! The Protect form, `Special:UserRights`, `Special:ProtectedPages`, `Special:Block` and
//! the Visibility section, without JavaScript, against a fake API that answers as the real
//! one does for an owner (`alice`), a sysop in no confidential group (`bob`), and a
//! reader: what each is offered, what each form sends, and how a refusal comes back.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use triplespace_client::transport::BoxFuture;
use triplespace_client::{ApiRequest, ApiResponse, Client, ClientError, Transport};

/// A write the site sent: its path and form fields.
type Write = (String, BTreeMap<String, String>);

#[derive(Clone, Default)]
struct FakeApi {
    /// Every write the site sent.
    writes: Arc<Mutex<Vec<Write>>>,
}

fn session(h: &HeaderMap) -> Option<String> {
    h.get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|c| c.trim().strip_prefix("triplespace_session="))
        .map(str::to_string)
}

fn form(body: &[u8]) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

/// The title a query is of (`titles=` or `letitle=`), or nothing.
fn named_title(q: &str) -> String {
    let query = q.split_once('?').map_or("", |(_, query)| query);
    let fields = form(query.as_bytes());
    ["titles", "letitle"]
        .iter()
        .find_map(|k| fields.get(*k).cloned())
        .unwrap_or_default()
}

fn siteinfo() -> Value {
    json!({"query": {
        "general": {"sitename": "librarybase", "server": "https://librarybase.org", "lang": "en", "mainpage": "Project:Home"},
        // A wiki that fixed `Project` as its name for the namespace, with the site's
        // name an alias (10 §3.5; 0008 A61), as Librarybase does.
        "triplespace": {"api_version": 1, "tenant": "librarybase", "at_farm": true,
            "namespace_names": [
                {"id": 4, "name": "Project", "aliases": ["librarybase"]},
                {"id": 5, "name": "Project talk", "aliases": ["librarybase talk"]}],
            "capabilities": ["wbgetentities", "clientlogin", "pages", "parse", "edit", "history", "recentchanges", "activity", "protect", "userrights", "renameuser", "block", "delete", "move", "rollback", "nuke", "settings"]},
        "usergroups": [
            {"name": "*", "rights": ["read"], "implicit": ""},
            {"name": "user", "rights": ["read", "edit"], "implicit": ""},
            {"name": "sysop", "rights": ["protect", "delete", "block"]},
            {"name": "board", "rights": []},
            {"name": "suppress", "rights": ["hideuser"]},
            {"name": "owner", "rights": ["*"]},
        ]
    }})
}

fn userinfo(s: Option<&str>) -> Value {
    match s {
        Some("alice") => json!({"query": {"userinfo": {"id": 7, "name": "Alice",
            "rights": ["read", "edit", "protect", "delete", "undelete", "userrights", "renameuser", "block", "hideuser", "ts-config", "move", "suppressredirect", "move-subpages", "rollback", "nuke"],
            "groups": ["*", "user", "owner", "board"],
            "changeablegroups": {"add": ["sysop", "board", "suppress"], "remove": ["sysop", "board", "suppress"], "add-self": ["sysop", "board", "suppress"], "remove-self": ["board"]}}}}),
        Some("bob") => json!({"query": {"userinfo": {"id": 8, "name": "Bob",
            "rights": ["read", "edit", "protect", "delete", "block", "move"], "groups": ["*", "user", "sysop"],
            "changeablegroups": {"add": [], "remove": [], "add-self": [], "remove-self": []}}}}),
        _ => json!({"query": {"userinfo": {"id": 0, "name": "127.0.0.1", "anon": true}}}),
    }
}

impl FakeApi {
    #[allow(clippy::too_many_lines)]
    fn answer(&self, r: &ApiRequest) -> (StatusCode, Value) {
        let q = &r.path_and_query;
        let s = session(&r.headers);
        if q.contains("meta=siteinfo") {
            return (StatusCode::OK, siteinfo());
        }
        if q.contains("meta=userinfo") {
            return (StatusCode::OK, userinfo(s.as_deref()));
        }
        if q.contains("meta=tokens") {
            let kind = if q.contains("type=userrights") {
                "userrights"
            } else if q.contains("type=rollback") {
                "rollback"
            } else {
                "csrf"
            };
            return (
                StatusCode::OK,
                json!({"query": {"tokens": {format!("{kind}token"): format!("{kind}-{}+\\", s.clone().unwrap_or_default())}}}),
            );
        }
        if q.contains("prop=info") && q.contains("inprop=protection") {
            // Project:Secret is confidential to board: Alice sees it, Bob does not.
            let secret = q.contains("Project%3ASecret") || q.contains("Project:Secret");
            if secret && s.as_deref() != Some("alice") {
                return (
                    StatusCode::OK,
                    json!({"query": {"pages": [{"ns": 4, "title": "Project:Secret", "missing": true,
                        "protection": [], "restrictiontypes": ["edit", "move", "read", "create"]}]}}),
                );
            }
            let protection = if secret {
                json!([{"type": "read", "level": "board", "expiry": "infinity", "ts-talk": true},
                       {"type": "edit", "level": "sysop", "expiry": "infinity", "source": "acl:namespace:4"}])
            } else {
                json!([])
            };
            return (
                StatusCode::OK,
                json!({"query": {"pages": [{"pageid": 5, "ns": 4, "title": if secret { "Project:Secret" } else { "Project:Open" },
                    "protection": protection, "restrictiontypes": ["edit", "move", "read", "create"]}]}}),
            );
        }
        if q.contains("prop=revisions")
            && q.contains("rvlimit=1&")
            && q.contains("titles=Project:Open")
        {
            // Project:Open was last edited by Mallory.
            return (
                StatusCode::OK,
                json!({"query": {"pages": [{"pageid": 5, "ns": 4, "title": "Project:Open", "revisions": [
                    {"revid": 31, "parentid": 30, "user": "Mallory", "timestamp": "2026-11-01T10:00:00Z", "comment": "lol"}]}]}}),
            );
        }
        // A thread of each of these talk pages was deleted by itself, which their logs say.
        let named = named_title(q);
        let thread = json!({"logid": 8, "action": "delete", "type": "delete", "user": "Bob",
            "timestamp": "2026-10-23T20:00:00Z", "comment": "/* delete/delete */ spam", "ns": 214,
            "pageid": 21, "title": "Thread:21", "params": {"talk": false}});
        if q.contains("list=logevents")
            && matches!(named.as_str(), "Project talk:Heard" | "Project talk:Back")
        {
            return (StatusCode::OK, json!({"query": {"logevents": [thread]}}));
        }
        // Project:Heard and Item:Q7 were deleted with their talk pages, and Project:Back with
        // one that was undeleted since; Project talk:Alone was deleted by itself.
        if q.contains("list=logevents")
            && let Some((title, talk)) = match named.as_str() {
                "Project:Heard" | "Project:Back" | "Item:Q7" => Some((named.as_str(), true)),
                "Project talk:Alone" => Some((named.as_str(), false)),
                _ => None,
            }
        {
            let own = json!({"logid": 9, "action": "delete", "type": "delete", "user": "Alice",
                "timestamp": "2026-10-24T20:00:00Z", "comment": "/* delete/delete */ loud", "ns": 4, "pageid": 8,
                "title": title, "params": {"talk": talk}});
            let events = if talk { vec![own] } else { vec![thread, own] };
            return (StatusCode::OK, json!({"query": {"logevents": events}}));
        }
        if q.contains("prop=info")
            && matches!(
                named.as_str(),
                "Project:Heard" | "Project talk:Heard" | "Project talk:Alone"
            )
        {
            return (
                StatusCode::OK,
                json!({"query": {"pages": [{"ns": 5, "title": named, "missing": true}]}}),
            );
        }
        if q.contains("prop=deletedrevisions") && named == "Item:Q7" {
            return (
                StatusCode::OK,
                json!({"query": {"pages": [{"ns": 120, "title": named, "missing": true}]}}),
            );
        }
        if q.contains("list=logevents") {
            // Project:Gone was deleted by Alice; Project:Open was not.
            if q.contains("Project%3AGone") || q.contains("Project:Gone") {
                return (
                    StatusCode::OK,
                    json!({"query": {"logevents": [{"logid": 9, "action": "delete", "type": "delete", "user": "Alice",
                        "timestamp": "2026-10-24T20:00:00Z", "comment": "/* delete/delete */ spam", "ns": 4, "pageid": 8,
                        "title": "Project:Gone", "params": {"talk": false}}]}}),
                );
            }
            return (StatusCode::OK, json!({"query": {"logevents": []}}));
        }
        if q.contains("prop=deletedrevisions") && q.contains("drvlimit=500") {
            // The list the Undelete form draws: Project:Gone has three, others one.
            let all = [
                (77, "Alice", ""),
                (76, "Mallory", "spam link"),
                (75, "Alice", "start"),
            ];
            let n = if q.contains("Gone") { 3 } else { 1 };
            let revs: Vec<Value> = all[..n]
                .iter()
                .map(|(id, user, comment)| json!({"revid": id, "user": user, "timestamp": format!("2026-10-24T19:00:{id}Z"), "comment": comment}))
                .collect();
            return if s.as_deref() == Some("alice") {
                (
                    StatusCode::OK,
                    json!({"query": {"pages": [{"pageid": 8, "ns": 4, "title": "Project:Gone", "deletedrevisions": revs}]}}),
                )
            } else {
                (
                    StatusCode::OK,
                    json!({"error": {"code": "permissiondenied", "info": "no"}}),
                )
            };
        }
        if q.contains("prop=deletedrevisions") {
            return if s.as_deref() == Some("alice") {
                (
                    StatusCode::OK,
                    json!({"query": {"pages": [{"pageid": 8, "ns": 4, "title": "Project:Gone", "deletedrevisions": [
                        {"revid": 77, "user": "Alice", "timestamp": "2026-10-24T19:00:00Z", "comment": "", "slots": {"main": {"content": "the old text"}}}]}]}}),
                )
            } else {
                (
                    StatusCode::OK,
                    json!({"error": {"code": "permissiondenied", "info": "no"}}),
                )
            };
        }
        if q.contains("list=globalblocks") {
            // A farm-wide block that also holds for accounts; its address for alice.
            let row = if s.as_deref() == Some("alice") {
                json!({"id": 51, "address": "203.0.113.0/24", "by": "Alice", "timestamp": "2026-10-24T23:00:00Z", "expiry": "infinite", "reason": "botnet"})
            } else {
                json!({"id": 51, "ts-address-withheld": true, "by": "Alice", "timestamp": "2026-10-24T23:00:00Z", "expiry": "infinite", "reason": "botnet"})
            };
            return (StatusCode::OK, json!({"query": {"globalblocks": [row]}}));
        }
        if q.contains("list=blocks") {
            let row = if s.as_deref() == Some("alice") {
                json!({"id": 11, "user": "Mallory", "userid": 9, "ts-hidden": true, "by": "Alice", "timestamp": "2026-10-24T20:00:00Z", "expiry": "infinite", "reason": "spam", "ts-removes": ["edit", "createpage"]})
            } else {
                json!({"id": 11, "userhidden": true, "userid": 9, "by": "Alice", "timestamp": "2026-10-24T20:00:00Z", "expiry": "infinite", "reason": "spam", "ts-removes": "all-but-read"})
            };
            // An autoblock: no name and no address; who it follows only for alice.
            let auto = if s.as_deref() == Some("alice") {
                json!({"id": 31, "automatic": true, "ts-parent": "Mallory", "timestamp": "2026-10-24T21:00:00Z", "expiry": "2026-10-25T21:00:00Z"})
            } else {
                json!({"id": 31, "automatic": true, "timestamp": "2026-10-24T21:00:00Z", "expiry": "2026-10-25T21:00:00Z"})
            };
            // A block on a range: its address only for alice, who may block.
            let range = if s.as_deref() == Some("alice") {
                json!({"id": 41, "ts-address": true, "anononly": true, "user": "198.51.100.0/24", "by": "Alice", "timestamp": "2026-10-24T22:00:00Z", "expiry": "infinite", "reason": "open proxy", "ts-removes": ["edit", "createpage"]})
            } else {
                json!({"id": 41, "ts-address": true, "anononly": true, "ts-address-withheld": true, "by": "Alice", "timestamp": "2026-10-24T22:00:00Z", "expiry": "infinite", "reason": "open proxy", "ts-removes": ["edit", "createpage"]})
            };
            // A block whose event has its reason and its user hidden (09 §6.3): the group
            // the hiding leaves them to is given both, and told so.
            let event = if s.as_deref() == Some("alice") {
                json!({"id": 61, "user": "Trent", "userid": 12, "by": "Walter", "byhidden": true, "timestamp": "2026-10-24T23:00:00Z", "expiry": "infinite", "reason": "libel", "ts-reason-hidden": true, "ts-removes": ["edit"]})
            } else {
                json!({"id": 61, "user": "Trent", "userid": 12, "byhidden": true, "timestamp": "2026-10-24T23:00:00Z", "expiry": "infinite", "reason": "", "ts-reason-hidden": true, "ts-removes": ["edit"]})
            };
            return (
                StatusCode::OK,
                json!({"query": {"blocks": [row, auto, range, event]}}),
            );
        }
        if q.contains("/activity") {
            let row = json!({"kind": "log", "time": "2026-10-24T20:00:00Z", "source": "log",
                "record": {"partition": 1, "offset": 4}, "logid": 9,
                "target": {"kind": "page", "id": "8", "ns": 4, "title": "Project:Gone"},
                "actor": {"name": "Alice", "key": "x:7", "kind": "registered"},
                "summary": {"op": "delete/delete", "text": "spam"}, "comment": "spam", "tags": [],
                "flags": {"bot": false, "minor": false, "new": false}, "patrolled": true,
                "log": {"type": "delete", "action": "delete"}});
            let rows = if q.contains("log_type=rights") {
                json!([])
            } else {
                json!([row])
            };
            return (StatusCode::OK, json!({"rows": rows}));
        }
        if q.contains("prop=info") {
            return (
                StatusCode::OK,
                json!({"query": {"pages": [{"pageid": 5, "ns": 4, "title": "Project:Open", "contentmodel": "wikitext"}]}}),
            );
        }
        if q.contains("action=parse")
            && [
                "Project%3AGone",
                "Project:Gone",
                "Project%3ANever",
                "Project:Never",
            ]
            .iter()
            .any(|t| q.contains(t))
        {
            return (
                StatusCode::OK,
                json!({"error": {"code": "missingtitle", "info": "no"}}),
            );
        }
        if q.contains("action=parse") {
            return (
                StatusCode::OK,
                json!({"parse": {"title": "Project:Open", "pageid": 5, "revid": 3, "text": "<p>open</p>", "categories": [], "links": []}}),
            );
        }
        if q.contains("list=users") {
            if q.contains("Nobody") {
                return (
                    StatusCode::OK,
                    json!({"query": {"users": [{"name": "Nobody", "missing": true}]}}),
                );
            }
            let name = if q.contains("ususers=Alice") {
                "Alice"
            } else {
                "Carol"
            };
            return (
                StatusCode::OK,
                json!({"query": {"users": [{"userid": 9, "name": name,
                    "groupmemberships": [{"group": "board", "expiry": "2027-01-01T00:00:00Z"}],
                    "blockexpiry": "infinite"}]}}),
            );
        }
        if q.contains("list=protectedpages") {
            return (
                StatusCode::OK,
                json!({"query": {
                    "protectedpages": [{"pageid": 5, "ns": 4, "title": "Project:Secret", "type": "read", "level": "board", "expiry": "infinity"}],
                    "protectedtitles": [{"ns": 4, "title": "Project:Reserved", "level": "sysop", "expiry": "infinity"}]}}),
            );
        }
        if q.contains("list=protectedsets") {
            return (
                StatusCode::OK,
                json!({"query": {"protectedsets": [{"id": 3, "name": "Board docs",
                    "protection": [{"type": "read", "level": "board", "expiry": "infinity"}],
                    "members": [{"pageid": 5, "ns": 4, "title": "Project:Secret"}]}]}}),
            );
        }
        if q.contains("/acl/empty-groups") {
            return if s.as_deref() == Some("alice") {
                (
                    StatusCode::OK,
                    json!({"groups": [{"group": "vault", "restrictions": 2}]}),
                )
            } else {
                (
                    StatusCode::FORBIDDEN,
                    json!({"code": "permissiondenied", "message": "no"}),
                )
            };
        }
        if q.contains("/acl/tenant/") && r.method == axum::http::Method::GET {
            return (
                StatusCode::OK,
                json!({"target": "acl:tenant:librarybase", "acl": null, "visibility": {"public": true, "groups": []}}),
            );
        }
        if q.contains("/settings/schema") {
            return (
                StatusCode::OK,
                json!({"scope": "tenant", "groups": [{"id": "site", "label": "ts-settings-group-site"}],
                    "settings": [{"key": "site.name", "group": "site", "type": "line", "label": "ts-setting-site-name", "help": "ts-setting-site-name-help"}],
                    "template": "none"}),
            );
        }
        if q.contains("/settings") {
            return (
                StatusCode::OK,
                json!({"scope": "tenant", "base": 1, "settings": {"site.name": {"value": "librarybase", "origin": "tenant", "can_change": true}}}),
            );
        }
        if r.method == axum::http::Method::POST && q.ends_with("/w/api.php") {
            let f = form(&r.body);
            if f.get("action").map(String::as_str) == Some("parse") {
                return (
                    StatusCode::OK,
                    json!({"parse": {"title": "Project:Gone", "text": "<p>the old text</p>", "categories": [], "templates": []}}),
                );
            }
            self.writes.lock().unwrap().push((q.clone(), f.clone()));
            let action = f.get("action").cloned().unwrap_or_default();
            // Bob is outside board: a read restriction to it locks him out.
            if action == "protect"
                && s.as_deref() == Some("bob")
                && f.get("protections")
                    .is_some_and(|p| p.contains("read=board"))
            {
                return (
                    StatusCode::OK,
                    json!({"error": {"code": "ts-locked-out", "info": "locked out"}}),
                );
            }
            if action == "userrights" && f.get("add").is_some_and(|a| a.contains("owner")) {
                return (
                    StatusCode::OK,
                    json!({"error": {"code": "permissiondenied", "info": "You may not add owner."}}),
                );
            }
            if action == "block"
                && f.contains_key("hidename")
                && f.get("expiry").is_some_and(|e| e != "infinite")
            {
                return (
                    StatusCode::OK,
                    json!({"error": {"code": "ipb_expiry_temp", "info": "indefinite only"}}),
                );
            }
            if action == "move" && f.get("to").is_some_and(|t| t == "Project:Taken") {
                return (
                    StatusCode::OK,
                    json!({"error": {"code": "articleexists", "info": "taken"}}),
                );
            }
            if action == "renameuser" && f.get("newuser").is_some_and(|n| n == "Dave") {
                return (
                    StatusCode::OK,
                    json!({"error": {"code": "ts-name-reserved", "info": "reserved"}}),
                );
            }
            if action == "renameuser" {
                return (
                    StatusCode::OK,
                    json!({"renameuser": {"from": f["user"], "to": f["newuser"], "userid": 9}}),
                );
            }
            if action == "move" {
                return (
                    StatusCode::OK,
                    json!({"move": {"from": f["from"], "to": f["to"], "redirectcreated": true}}),
                );
            }
            if action == "purge" {
                let row = if f["titles"] == "Project:Nowhere" {
                    json!({"ns": 4, "title": f["titles"], "missing": true})
                } else {
                    json!({"ns": 4, "title": f["titles"], "purged": true})
                };
                return (
                    StatusCode::OK,
                    json!({"batchcomplete": true, "purge": [row]}),
                );
            }
            return (StatusCode::OK, json!({(action): {"result": "ok"}}));
        }
        if q.contains("/nuke/preview") {
            if q.contains("target=Nobody") {
                return (
                    StatusCode::NOT_FOUND,
                    json!({"code": "nosuchuser", "message": "no such user"}),
                );
            }
            let threshold = if q.contains("pattern=big") { 2 } else { 500 };
            return (
                StatusCode::OK,
                json!({"named": "Mallory", "confirm_threshold": threshold, "actionable": 3,
                "candidates": [
                    {"id": "page:1", "group": "created-page", "title": "Project:Spam", "records": 1},
                    {"id": "page:3", "group": "edited-page", "title": "Project:Mixed", "records": 1,
                     "left": "edited since by someone else"},
                    {"id": "entity:Q9", "group": "edited-entity", "title": "Q9", "records": 2},
                    {"id": "post:5:8", "group": "post", "title": "Welcome", "records": 1},
                ]}),
            );
        }
        if q.ends_with("/nuke") {
            let sent: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
            let fields: BTreeMap<String, String> = sent
                .as_object()
                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.to_string())).collect())
                .unwrap_or_default();
            self.writes.lock().unwrap().push((q.clone(), fields));
            if sent["pattern"] == "big" && sent["confirm"] != "Mallory" {
                return (
                    StatusCode::CONFLICT,
                    json!({"code": "nuke-confirm", "message": "repeat the name"}),
                );
            }
            return (StatusCode::OK, json!({"job": 12, "status": "queued"}));
        }
        if q.contains("/acl/") {
            let f: BTreeMap<String, String> = serde_json::from_slice::<Value>(&r.body)
                .ok()
                .and_then(|v| {
                    v.as_object()
                        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.to_string())).collect())
                })
                .unwrap_or_default();
            self.writes.lock().unwrap().push((q.clone(), f));
            return (StatusCode::OK, json!({"id": 4, "target": "acl:set:4"}));
        }
        (
            StatusCode::OK,
            json!({"error": {"code": "unknown", "info": q}}),
        )
    }
}

impl Transport for FakeApi {
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>> {
        Box::pin(async move {
            let (status, body) = self.answer(&request);
            let mut headers = HeaderMap::new();
            headers.insert(header::CACHE_CONTROL, "private, no-cache".parse().unwrap());
            Ok(ApiResponse {
                status,
                headers,
                body: serde_json::to_vec(&body).unwrap(),
            })
        })
    }

    fn embedded(&self) -> bool {
        false
    }
}

async fn send(api: &FakeApi, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let r = common::site_router(Client::new(api.clone()))
        .oneshot(req)
        .await
        .unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let body = r.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(body.to_vec()).unwrap())
}

async fn get(api: &FakeApi, uri: &str, who: Option<&str>) -> (StatusCode, String) {
    let mut req = Request::get(uri).header(header::HOST, "librarybase.org");
    if let Some(w) = who {
        req = req.header(header::COOKIE, format!("triplespace_session={w}"));
    }
    let (s, _, b) = send(api, req.body(Body::empty()).unwrap()).await;
    (s, b)
}

async fn post(
    api: &FakeApi,
    uri: &str,
    who: &str,
    fields: &[(&str, &str)],
) -> (StatusCode, HeaderMap, String) {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    let req = Request::post(uri)
        .header(header::HOST, "librarybase.org")
        .header(header::COOKIE, format!("triplespace_session={who}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    send(api, req).await
}

fn last_write(api: &FakeApi) -> Write {
    api.writes.lock().unwrap().last().cloned().expect("a write")
}

#[tokio::test]
async fn the_protect_form_shows_the_rows_and_the_enclosing_restrictions() {
    let api = FakeApi::default();
    let (status, body) = get(
        &api,
        "/w/index.php?title=Project:Secret&action=protect",
        Some("alice"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Protect Project:Secret"), "{body}");
    for row in ["level-edit", "level-move", "level-read"] {
        assert!(body.contains(&format!("name=\"{row}\"")), "{row}: {body}");
    }
    // The page exists: nothing to create.
    assert!(!body.contains("name=\"level-create\""), "{body}");
    // The read row shows board selected, the talk checkbox on, and the viewer's groups.
    assert!(body.contains("<option value=\"board\" selected>"), "{body}");
    assert!(body.contains("name=\"talk\" value=\"1\" checked"), "{body}");
    assert!(
        body.contains("Your groups: *, user, owner, board"),
        "{body}"
    );
    // The namespace's edit restriction is listed, not editable.
    assert!(body.contains("acl:namespace:4"), "{body}");
    // Implicit groups are not offered.
    assert!(!body.contains("<option value=\"user\">"), "{body}");
}

#[tokio::test]
async fn the_protect_form_posts_and_shows_a_refusal() {
    let api = FakeApi::default();
    let (status, headers, _) = post(
        &api,
        "/w/index.php?title=Project:Open&action=protect",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("level-edit", "sysop"),
            ("level-read", ""),
            ("talk", "1"),
            ("expiry", "1 week"),
            ("reason", "why"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers[header::LOCATION]
            .to_str()
            .unwrap()
            .contains("action=protect&done=1")
    );
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "protect");
    assert_eq!(f["title"], "Project:Open");
    assert_eq!(f["protections"], "edit=sysop|read=all");
    assert_eq!(f["expiry"], "1 week");
    assert_eq!(f["tstalk"], "1");
    assert_eq!(f["token"], "csrf-alice+\\");
    // Bob, outside board, is locked out, and the form comes back with his choice kept.
    let (status, _, body) = post(
        &api,
        "/w/index.php?title=Project:Open&action=protect",
        "bob",
        &[
            ("token", "csrf-bob+\\"),
            ("level-read", "board"),
            ("expiry", "infinite"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("You must be a member of the group you restrict reading to"),
        "{body}"
    );
    assert!(body.contains("<option value=\"board\" selected>"), "{body}");
}

#[tokio::test]
async fn protect_is_offered_to_its_holders_only() {
    let api = FakeApi::default();
    let (_, body) = get(&api, "/wiki/Project:Open", Some("alice")).await;
    assert!(body.contains("action=protect"), "{body}");
    let (_, body) = get(&api, "/wiki/Project:Open", None).await;
    assert!(!body.contains("action=protect"), "{body}");
    let (status, body) = get(&api, "/w/index.php?title=Project:Open&action=protect", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Log in to protect pages."), "{body}");
}

#[tokio::test]
async fn userrights_lists_groups_as_checkboxes_the_viewer_may_change() {
    let api = FakeApi::default();
    let (status, body) = get(&api, "/wiki/Special:UserRights/Carol", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("User rights of Carol"), "{body}");
    // A member of board, until its expiry; changeable by Alice.
    assert!(
        body.contains("name=\"group-board\" value=\"1\" checked>"),
        "{body}"
    );
    assert!(body.contains("until 2027-01-01T00:00:00Z"), "{body}");
    // Alice may not change owner, which is disabled, not hidden.
    assert!(
        body.contains("name=\"group-owner\" value=\"1\" disabled>"),
        "{body}"
    );
    assert!(body.contains("Carol is blocked"), "{body}");
    assert!(
        body.contains("name=\"expiry\" type=\"text\" value=\"infinite\""),
        "{body}"
    );
    // Her own page proposes a short expiry.
    let (_, body) = get(&api, "/wiki/Special:UserRights/Alice", Some("alice")).await;
    assert!(body.contains("value=\"1 day\""), "{body}");
    // A sysop without userrights sees every checkbox disabled.
    let (_, body) = get(&api, "/wiki/Special:UserRights/Carol", Some("bob")).await;
    assert!(
        body.contains("You may not change any of these groups."),
        "{body}"
    );
    let (_, body) = get(&api, "/wiki/Special:UserRights/Nobody", Some("alice")).await;
    assert!(body.contains("There is no account by that name."), "{body}");
}

#[tokio::test]
async fn userrights_sends_the_difference() {
    let api = FakeApi::default();
    let (status, headers, _) = post(
        &api,
        "/wiki/Special:UserRights/Carol",
        "alice",
        &[
            ("token", "userrights-alice+\\"),
            ("was-board", "1"),
            ("was-sysop", "0"),
            ("group-sysop", "1"),
            ("expiry", "1 week"),
            ("reason", "r"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers[header::LOCATION]
            .to_str()
            .unwrap()
            .ends_with("Special:UserRights/Carol?done=1")
    );
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "userrights");
    assert_eq!(f["user"], "Carol");
    assert_eq!(f["add"], "sysop");
    assert_eq!(f["remove"], "board");
    assert_eq!(f["expiry"], "1 week");
    let (status, _, body) = post(
        &api,
        "/wiki/Special:UserRights/Carol",
        "alice",
        &[
            ("token", "userrights-alice+\\"),
            ("was-owner", "0"),
            ("group-owner", "1"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("You may not make that change: You may not add owner."),
        "{body}"
    );
}

#[tokio::test]
async fn protectedpages_lists_and_manages_sets() {
    let api = FakeApi::default();
    let (status, body) = get(&api, "/wiki/Special:ProtectedPages", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("title=Project:Secret&amp;action=protect"),
        "{body}"
    );
    assert!(body.contains("Project:Reserved"), "{body}");
    assert!(body.contains("Board docs"), "{body}");
    assert!(body.contains("vault: named by 2 restrictions"), "{body}");
    assert!(body.contains("name=\"do\" value=\"create\""), "{body}");
    // Bob holds protect but not userrights: forms, no empty-group report.
    let (_, body) = get(&api, "/wiki/Special:ProtectedPages", Some("bob")).await;
    assert!(body.contains("name=\"do\" value=\"create\""), "{body}");
    assert!(!body.contains("id=\"empty-groups\""), "{body}");
    // A reader: no forms.
    let (_, body) = get(&api, "/wiki/Special:ProtectedPages", None).await;
    assert!(!body.contains("name=\"do\""), "{body}");
    let (status, _, _) = post(
        &api,
        "/wiki/Special:ProtectedPages",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("do", "add-member"),
            ("set", "3"),
            ("member", "Project:Open"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (path, f) = last_write(&api);
    assert!(path.ends_with("/acl/set/3/members"), "{path}");
    assert_eq!(f["id"], "5");
    assert_eq!(f["kind"], "\"page\"");
}

#[tokio::test]
async fn block_offers_hiding_to_its_holders_and_relays_refusals() {
    let api = FakeApi::default();
    let (_, body) = get(&api, "/wiki/Special:Block/Carol", Some("alice")).await;
    assert!(body.contains("value=\"Carol\""), "{body}");
    assert!(body.contains("name=\"hidename\""), "{body}");
    let (_, body) = get(&api, "/wiki/Special:Block", Some("bob")).await;
    assert!(!body.contains("name=\"hidename\""), "{body}");
    let (_, body) = get(&api, "/wiki/Special:Unblock", Some("bob")).await;
    assert!(body.contains("it stays hidden"), "{body}");
    let (status, _, body) = post(
        &api,
        "/wiki/Special:Block",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("user", "Carol"),
            ("expiry", "1 week"),
            ("hidename", "1"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("only with an indefinite block"), "{body}");
    let (status, headers, _) = post(
        &api,
        "/wiki/Special:Block",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("user", "Carol"),
            ("expiry", "infinite"),
            ("nocreate", "1"),
            ("reason", "spam"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers[header::LOCATION]
            .to_str()
            .unwrap()
            .contains("done=1")
    );
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "block");
    assert_eq!(f["nocreate"], "1");
    assert!(!f.contains_key("hidename"));
    let (status, _, _) = post(
        &api,
        "/wiki/Special:Unblock",
        "alice",
        &[("token", "csrf-alice+\\"), ("user", "Carol")],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(last_write(&api).1["action"], "unblock");
}

#[tokio::test]
async fn the_visibility_section_sets_the_tenant_acl() {
    let api = FakeApi::default();
    let (status, body) = get(&api, "/wiki/Special:WikiSettings", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"visibility\""), "{body}");
    // Each setting links to its history in the log (0085 §4; 19 §2.8).
    assert!(
        body.contains(
            r#"<a class="ts-setting__history" href="/w/index.php?title=Special:Log&amp;type=settings&amp;setting=site%2Ename""#
        ),
        "{body}"
    );
    assert!(
        body.contains("Who may read this wiki now: Anyone"),
        "{body}"
    );
    let (status, headers, _) = post(
        &api,
        "/wiki/Special:WikiSettings",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("section", "visibility"),
            ("visibility", "group"),
            ("group", "board"),
            ("reason", "r"),
        ],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SEE_OTHER,
        "{}",
        headers[header::LOCATION].to_str().unwrap()
    );
    let (path, f) = last_write(&api);
    assert!(path.ends_with("/acl/tenant/librarybase"), "{path}");
    assert_eq!(f["restrictions"], "{\"read\":{\"group\":\"board\"}}");
    let (status, _, body) = post(
        &api,
        "/wiki/Special:WikiSettings",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("section", "visibility"),
            ("visibility", "group"),
            ("group", ""),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("Choose a group."), "{body}");
}

#[tokio::test]
async fn a_deleted_page_shows_its_deletion_and_the_way_back() {
    let api = FakeApi::default();
    // Everyone sees the deletion; only the group reads the content and may undelete.
    let (status, body) = get(&api, "/wiki/Project:Gone", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        body.contains("This page was deleted by Alice on 2026-10-24T20:00:00Z: spam"),
        "{body}"
    );
    assert!(!body.contains("the old text"), "{body}");
    assert!(!body.contains("class=\"ts-undelete\""), "{body}");
    let (status, body) = get(&api, "/wiki/Project:Gone", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("the old text"), "{body}");
    assert!(body.contains("action=undelete"), "{body}");
    // A page with no deletion is the ordinary missing page.
    let (status, body) = get(&api, "/wiki/Project:Never", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!body.contains("was deleted"), "{body}");
    let (status, _, _) = post(
        &api,
        "/w/index.php?title=Project:Gone&action=undelete",
        "alice",
        &[("token", "csrf-alice+\\"), ("reason", "back")],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "undelete");
    assert_eq!(f["title"], "Project:Gone");
    assert_eq!(f["reason"], "back");
    assert!(!f.contains_key("revisions"), "{f:?}");
}

/// 19 §6.3 (0023 A36; 09 §6.2): a deleted talk page shows its deletion, its own or that of
/// its subject, which took it, and offers the way back, whole: there are no revisions to
/// choose among. One that was undeleted since, or whose subject was deleted without it, is
/// not said to be deleted.
#[tokio::test]
async fn a_deleted_talk_page_shows_its_deletion_and_the_way_back() {
    let api = FakeApi::default();
    for (title, log) in [
        ("Project_talk:Heard", "Project:Heard"),
        ("Project_talk:Alone", "Project_talk:Alone"),
    ] {
        let (status, body) = get(&api, &format!("/wiki/{title}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{title}: {body}");
        assert!(
            body.contains("This page was deleted by Alice on 2026-10-24T20:00:00Z: loud"),
            "{title}: {body}"
        );
        assert!(
            body.contains(&format!("type=delete&amp;page={log}\"")),
            "{title}: {body}"
        );
        assert!(!body.contains("the old text"), "{title}: {body}");
        assert!(!body.contains("class=\"ts-undelete\""), "{title}: {body}");
        for uri in [
            format!("/wiki/{title}"),
            format!("/wiki/Special:Undelete/{title}"),
        ] {
            let (status, body) = get(&api, &uri, Some("alice")).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            assert!(body.contains("the old text"), "{uri}: {body}");
            assert!(body.contains("class=\"ts-undelete\""), "{uri}: {body}");
            assert!(!body.contains("name=\"revs\""), "{uri}: {body}");
        }
        let (status, headers, _) = post(
            &api,
            &format!("/w/index.php?title={title}&action=undelete"),
            "alice",
            &[("token", "csrf-alice+\\"), ("reason", "back")],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(
            headers[header::LOCATION]
                .to_str()
                .unwrap()
                .ends_with(&format!("/wiki/{title}"))
        );
        let (_, f) = last_write(&api);
        assert_eq!(f["action"], "undelete");
        assert_eq!(f["title"], title.replace('_', " "));
        assert!(!f.contains_key("revisions"), "{f:?}");
    }
    for title in ["Project_talk:Back", "Project_talk:Gone"] {
        let uri = format!("/wiki/Special:Undelete/{title}");
        let (status, body) = get(&api, &uri, Some("alice")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{title}: {body}");
        assert!(!body.contains("was deleted by"), "{title}: {body}");
    }
}

/// 19 §6.3 (0023 A35): an entity's Delete form offers its talk page as a page's does, a talk
/// page's does not, and a deleted entity has the Undelete form, whose content
/// `deletedrevisions` does not give.
#[tokio::test]
async fn the_forms_of_an_entity_and_of_a_talk_page_say_what_they_do() {
    let api = FakeApi::default();
    for (title, offered) in [("Item:Q5", true), ("Project_talk:Open", false)] {
        let uri = format!("/w/index.php?title={title}&action=delete");
        let (status, body) = get(&api, &uri, Some("alice")).await;
        assert_eq!(status, StatusCode::OK, "{title}: {body}");
        assert!(body.contains("class=\"ts-delete\""), "{title}: {body}");
        assert_eq!(body.contains("name=\"talk\""), offered, "{title}: {body}");
    }
    let (_, body) = get(&api, "/wiki/Special:Undelete/Item:Q7", Some("alice")).await;
    assert!(body.contains("This page was deleted by Alice"), "{body}");
    assert!(body.contains("class=\"ts-undelete\""), "{body}");
    let (_, body) = get(&api, "/wiki/Special:Undelete/Item:Q7", None).await;
    assert!(body.contains("This page was deleted by Alice"), "{body}");
    assert!(!body.contains("class=\"ts-undelete\""), "{body}");
}

/// 19 §6.3 (0023 §9; 09 §4.3): the Undelete form lists a deleted page's revisions with a
/// checkbox each where there are several; unticking some restores the rest alone.
#[tokio::test]
async fn the_undelete_form_restores_the_ticked_revisions() {
    let api = FakeApi::default();
    let (status, body) = get(&api, "/wiki/Special:Undelete/Project:Gone", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Revisions to restore."), "{body}");
    assert!(body.contains("name=\"revs\" value=\"3\""), "{body}");
    for id in [77, 76, 75] {
        assert!(
            body.contains(&format!("name=\"r:{id}\" value=\"1\" checked")),
            "{body}"
        );
    }
    assert!(body.contains("Mallory: spam link"), "{body}");
    // A page with one deleted revision has nothing to choose.
    let (_, body) = get(&api, "/wiki/Special:Undelete/Project:Single", Some("alice")).await;
    assert!(!body.contains("name=\"revs\""), "{body}");

    let uri = "/w/index.php?title=Project:Gone&action=undelete";
    // All ticked: the whole page.
    let (status, _, _) = post(
        &api,
        uri,
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("revs", "3"),
            ("r:77", "1"),
            ("r:76", "1"),
            ("r:75", "1"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, f) = last_write(&api);
    assert!(!f.contains_key("revisions"), "{f:?}");
    // One unticked: the others alone.
    let (status, _, _) = post(
        &api,
        uri,
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("revs", "3"),
            ("r:77", "1"),
            ("r:75", "1"),
            ("reason", "without the spam"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "undelete");
    assert_eq!(f["revisions"], "75|77");
    assert_eq!(f["reason"], "without the spam");
    // None ticked: nothing is sent, and the form says so.
    let before = api.writes.lock().unwrap().len();
    let (status, _, body) = post(
        &api,
        uri,
        "alice",
        &[("token", "csrf-alice+\\"), ("revs", "3"), ("reason", "why")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.writes.lock().unwrap().len(), before);
    assert!(
        body.contains("Tick at least one revision to restore."),
        "{body}"
    );
    assert!(
        !body.contains("name=\"r:77\" value=\"1\" checked"),
        "{body}"
    );
    assert!(body.contains("value=\"why\""), "{body}");
}

#[tokio::test]
async fn the_delete_form_posts_with_the_talk_page() {
    let api = FakeApi::default();
    let (_, body) = get(&api, "/wiki/Project:Open", Some("alice")).await;
    assert!(body.contains("action=delete"), "{body}");
    let (_, body) = get(&api, "/wiki/Project:Open", Some("bob")).await;
    assert!(
        body.contains("action=delete"),
        "a sysop holds delete: {body}"
    );
    let (status, body) = get(
        &api,
        "/w/index.php?title=Project:Open&action=delete",
        Some("alice"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Delete Project:Open"), "{body}");
    assert!(body.contains("name=\"talk\" value=\"1\" checked"), "{body}");
    let (status, headers, _) = post(
        &api,
        "/w/index.php?title=Project:Open&action=delete",
        "alice",
        &[("token", "csrf-alice+\\"), ("reason", "why"), ("talk", "1")],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers[header::LOCATION]
            .to_str()
            .unwrap()
            .ends_with("/wiki/Project:Open")
    );
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "delete");
    assert_eq!(f["deletetalk"], "1");
    assert_eq!(f["reason"], "why");
    let (status, body) = get(&api, "/w/index.php?title=Project:Open&action=delete", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Log in to do this."), "{body}");
}

/// 0117 §5 (19 §6.3): the Rollback form names whose edits go and takes a summary; a link
/// drawn for someone whose edit is no longer the latest gets no button; the submission
/// rolls back through the API with a `rollback` token and lands on the history.
#[tokio::test]
async fn the_rollback_form_confirms_and_then_rolls_back() {
    let api = FakeApi::default();
    // The page's overflow menu offers it to a holder of the right, and to nobody else.
    let (_, body) = get(&api, "/wiki/Project:Open", Some("alice")).await;
    assert!(
        body.contains("/wiki/Project:Open?action=rollback"),
        "{body}"
    );
    let (_, body) = get(&api, "/wiki/Project:Open", Some("bob")).await;
    assert!(!body.contains("action=rollback"), "{body}");
    let (status, _) = get(
        &api,
        "/w/index.php?title=Project:Open&action=rollback",
        Some("bob"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, body) = get(
        &api,
        "/w/index.php?title=Project:Open&action=rollback",
        None,
    )
    .await;
    assert!(body.contains("Log in to do this."), "{body}");

    // The form: who, a summary, and the token of its own type.
    for path in [
        "/w/index.php?title=Project:Open&action=rollback",
        "/w/index.php?title=Project:Open&action=rollback&from=Mallory",
    ] {
        let (status, body) = get(&api, path, Some("alice")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Roll back Project:Open"), "{body}");
        assert!(
            body.contains("undoes every edit Mallory made to Project:Open"),
            "{body}"
        );
        assert!(body.contains("name=\"user\" value=\"Mallory\""), "{body}");
        assert!(body.contains("value=\"rollback-alice+\\\""), "{body}");
        assert!(body.contains("name=\"summary\""), "{body}");
    }
    // Someone else has edited since the link was drawn: no form to submit.
    let (status, body) = get(
        &api,
        "/w/index.php?title=Project:Open&action=rollback&from=Eve",
        Some("alice"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("The latest edit is by Mallory, not Eve"),
        "{body}"
    );
    assert!(!body.contains("class=\"ts-rollback\""), "{body}");

    let (status, headers, _) = post(
        &api,
        "/w/index.php?title=Project:Open&action=rollback",
        "alice",
        &[
            ("token", "rollback-alice+\\"),
            ("user", "Mallory"),
            ("summary", "Vandalism"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers[header::LOCATION]
            .to_str()
            .unwrap()
            .ends_with("/wiki/Project:Open?action=history")
    );
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "rollback");
    assert_eq!(f["title"], "Project:Open");
    assert_eq!(f["user"], "Mallory");
    assert_eq!(f["summary"], "Vandalism");
    assert_eq!(f["token"], "rollback-alice+\\");
}

/// 11 §4.6; 0057 §14 (A11): `action=purge` on a page's URL asks first, of any reader and
/// with no token, and its submission purges through the API and returns to the page.
#[tokio::test]
async fn the_purge_form_asks_and_then_purges() {
    let api = FakeApi::default();
    let (status, body) = get(&api, "/w/index.php?title=Project:Open&action=purge", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Purge Project:Open"), "{body}");
    assert!(
        body.contains("action=\"/w/index.php?title=Project:Open&amp;action=purge\"")
            || body.contains("action=\"/w/index.php?title=Project:Open&action=purge\""),
        "{body}"
    );
    let form = body.split("class=\"ts-purge\"").nth(1).expect("the form");
    let form = form.split("</form>").next().unwrap();
    assert!(!form.contains("name=\"token\""), "no token: {form}");
    let (status, headers, _) = post(
        &api,
        "/w/index.php?title=Project:Open&action=purge",
        "alice",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers[header::LOCATION]
            .to_str()
            .unwrap()
            .ends_with("/wiki/Project:Open")
    );
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "purge");
    assert_eq!(f["titles"], "Project:Open");
    assert!(!f.contains_key("token"), "{f:?}");
    // A title that names nothing the viewer may read comes back to the form, saying so.
    let (status, _, body) = post(
        &api,
        "/w/index.php?title=Project:Nowhere&action=purge",
        "alice",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("ts-purge"), "{body}");
    assert!(body.contains("cdx-message--error"), "{body}");
}

/// 19 §6.3 (09 §3.5; 0028 §11): a block on an address may also hold for logged-in
/// users, and the farm's blocks on addresses have their own three pages.
#[tokio::test]
async fn address_blocks_hard_and_farm_wide() {
    let api = FakeApi::default();
    // Without the checkbox a block on an address is for anonymous visitors only.
    let (_, body) = get(&api, "/wiki/Special:Block", Some("alice")).await;
    assert!(body.contains("name=\"hard\""), "{body}");
    for hard in [false, true] {
        let mut fields = vec![("token", "csrf-alice+\\"), ("user", "198.51.100.7")];
        if hard {
            fields.push(("hard", "1"));
        }
        let (status, _, _) = post(&api, "/wiki/Special:Block", "alice", &fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let (_, f) = last_write(&api);
        assert_eq!(f["action"], "block");
        assert_eq!(f.contains_key("anononly"), !hard, "{f:?}");
    }

    let (status, body) = get(&api, "/wiki/Special:GlobalBlockList", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("Address block #51 (everyone from the address)"),
        "{body}"
    );
    assert!(!body.contains("203.0.113"), "{body}");
    let (_, body) = get(&api, "/wiki/Special:GlobalBlockList", Some("alice")).await;
    assert!(
        body.contains("203.0.113.0/24 (everyone from this address)"),
        "{body}"
    );
    assert!(
        body.contains("/wiki/Special:RemoveGlobalBlock/203.0.113.0/24"),
        "{body}"
    );
    assert!(body.contains("edit, createpage, createaccount"), "{body}");

    let (status, body) = get(&api, "/wiki/Special:GlobalBlock", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("IP address or range"), "{body}");
    assert!(!body.contains("name=\"autoblock\""), "{body}");
    let (status, _, _) = post(
        &api,
        "/wiki/Special:GlobalBlock",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("user", "203.0.113.0/24"),
            ("expiry", "1 week"),
            ("reason", "botnet"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "globalblock");
    assert_eq!(f["target"], "203.0.113.0/24");
    assert_eq!(f["expiry"], "1 week");
    assert_eq!(f["anononly"], "1");
    let (status, _, _) = post(
        &api,
        "/wiki/Special:RemoveGlobalBlock",
        "alice",
        &[("token", "csrf-alice+\\"), ("user", "203.0.113.0/24")],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "globalblock");
    assert_eq!(f["unblock"], "1");
    assert!(!f.contains_key("expiry"), "{f:?}");
}

/// 09 §6.3; 19 §6.3 (0126 A73): the list says that a block's reason or who set it is
/// hidden, in the place of what is withheld and, for the group it is left to, beside it.
#[tokio::test]
async fn blocklist_says_what_is_hidden_of_a_block() {
    let row = |body: &str| {
        let at = body.find(">Trent<").unwrap_or_else(|| panic!("{body}"));
        body[at..]
            .split("</tr>")
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let hidden = |text: &str| format!("<span class=\"ts-blocklist__hidden\">{text}</span>");
    let api = FakeApi::default();
    let (_, body) = get(&api, "/wiki/Special:BlockList", None).await;
    let told = row(&body);
    for cell in [hidden("(username hidden)"), hidden("(reason hidden)")] {
        assert!(told.contains(&format!("<td>{cell}</td>")), "{told}");
    }
    let (_, body) = get(&api, "/wiki/Special:BlockList", Some("alice")).await;
    let told = row(&body);
    for (text, mark) in [
        ("Walter", hidden("(username hidden)")),
        ("libel", hidden("(reason hidden)")),
    ] {
        assert!(told.contains(&format!("<td>{text} {mark}</td>")), "{told}");
    }
    // A block with nothing hidden has no such mark.
    assert_eq!(body.matches("(reason hidden)").count(), 1, "{body}");
}

#[tokio::test]
async fn blocklist_and_log_and_undelete_index() {
    let api = FakeApi::default();
    let (status, body) = get(&api, "/wiki/Special:BlockList", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("(username hidden)"), "{body}");
    assert!(body.contains("everything but reading"), "{body}");
    assert!(!body.contains("Special:Unblock"), "{body}");
    let (_, body) = get(&api, "/wiki/Special:BlockList", Some("alice")).await;
    assert!(body.contains("Mallory"), "{body}");
    assert!(body.contains("(name hidden)"), "{body}");
    assert!(body.contains("/wiki/Special:Unblock/Mallory"), "{body}");
    // An autoblock (09 §3.5) is listed by its ID, never an address; who it follows is
    // told to those who may block, who may lift it by that ID.
    assert!(body.contains("Autoblock #31, following Mallory"), "{body}");
    assert!(body.contains("/wiki/Special:Unblock/%2331"), "{body}");
    let (_, body) = get(&api, "/wiki/Special:BlockList", None).await;
    assert!(body.contains("Autoblock #31"), "{body}");
    assert!(!body.contains("following"), "{body}");
    // A block on an address (09 §3.5) shows the address to those who may block, who
    // lift it by naming it; everyone else sees its ID.
    assert!(
        body.contains("Address block #41 (anonymous visitors)"),
        "{body}"
    );
    assert!(!body.contains("198.51.100"), "{body}");
    let (_, body) = get(&api, "/wiki/Special:BlockList", Some("alice")).await;
    assert!(
        body.contains("198.51.100.0/24 (anonymous visitors from this address)"),
        "{body}"
    );
    assert!(
        body.contains("/wiki/Special:Unblock/198.51.100.0/24"),
        "{body}"
    );
    assert!(!body.contains("Special:Contributions/198.51.100"), "{body}");
    // `Special:AutoblockList` is the autoblocks alone.
    let (status, body) = get(&api, "/wiki/Special:AutoblockList", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Autoblock #31, following Mallory"), "{body}");
    assert!(!body.contains("spam"), "{body}");
    assert!(!body.contains("open proxy"), "{body}");
    let (_, body) = get(&api, "/wiki/Special:Block/Carol", Some("alice")).await;
    assert!(body.contains("name=\"autoblock\""), "{body}");
    let (_, _, _) = post(
        &api,
        "/wiki/Special:Block",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("user", "Carol"),
            ("autoblock", "1"),
        ],
    )
    .await;
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "block");
    assert_eq!(f["autoblock"], "1");
    let (status, body) = get(
        &api,
        "/w/index.php?title=Special:Log&type=delete&page=Project:Gone",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<option value=\"delete\" selected"), "{body}");
    assert!(body.contains("value=\"Project:Gone\""), "{body}");
    assert!(body.contains("ts-change--log"), "{body}");
    let (_, body) = get(&api, "/wiki/Special:Log/rights", None).await;
    assert!(body.contains("<option value=\"rights\" selected"), "{body}");
    assert!(body.contains("No changes match these filters."), "{body}");
    let (_, body) = get(
        &api,
        "/w/index.php?title=Special:Log&page=Project:Never",
        None,
    )
    .await;
    assert!(body.contains("No changes match these filters."), "{body}");
    let (status, body) = get(&api, "/wiki/Special:Undelete", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("/wiki/Special:Undelete/Project:Gone"),
        "{body}"
    );
    let (status, body) = get(&api, "/wiki/Special:Undelete/Project:Gone", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("the old text"), "{body}");
}

#[tokio::test]
async fn the_move_form_posts_and_lands_on_the_new_title() {
    let api = FakeApi::default();
    // The overflow item, for a holder of `move`.
    let (_, body) = get(&api, "/wiki/Project:Open", Some("bob")).await;
    assert!(
        body.contains("/wiki/Special:MovePage/Project:Open"),
        "{body}"
    );
    let (_, body) = get(&api, "/wiki/Project:Open", None).await;
    assert!(!body.contains("Special:MovePage"), "{body}");
    // The form: the options only for their holders.
    let (status, body) = get(&api, "/wiki/Special:MovePage/Project:Open", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Move Project:Open"), "{body}");
    assert!(
        body.contains("name=\"to\" value=\"Project:Open\""),
        "{body}"
    );
    assert!(
        body.contains("name=\"redirect\" value=\"1\" checked"),
        "{body}"
    );
    assert!(body.contains("name=\"subpages\""), "{body}");
    let (_, body) = get(&api, "/wiki/Special:MovePage/Project:Open", Some("bob")).await;
    assert!(!body.contains("name=\"redirect\""), "{body}");
    assert!(!body.contains("name=\"subpages\""), "{body}");
    let (status, body) = get(&api, "/wiki/Special:MovePage/Project:Open", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Log in to do this."), "{body}");
    // The post: unchecking the redirect box sends `noredirect`; the move lands on the
    // new title.
    let (status, headers, _) = post(
        &api,
        "/wiki/Special:MovePage/Project:Open",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("to", "Project:Opened"),
            ("reason", "why"),
            ("subpages", "1"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers[header::LOCATION]
            .to_str()
            .unwrap()
            .ends_with("/wiki/Project:Opened")
    );
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "move");
    assert_eq!(f["from"], "Project:Open");
    assert_eq!(f["to"], "Project:Opened");
    assert_eq!(f["noredirect"], "1");
    assert_eq!(f["movesubpages"], "1");
    // Bob cannot suppress the redirect, so an absent box means one is left.
    post(
        &api,
        "/wiki/Special:MovePage/Project:Open",
        "bob",
        &[("token", "csrf-bob+\\"), ("to", "Project:Opened")],
    )
    .await;
    assert!(!last_write(&api).1.contains_key("noredirect"));
    // A refusal is shown over the form, with what was typed.
    let (status, _, body) = post(
        &api,
        "/wiki/Special:MovePage/Project:Open",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("to", "Project:Taken"),
            ("redirect", "1"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("already exists"), "{body}");
    assert!(body.contains("value=\"Project:Taken\""), "{body}");
}

// 0129 §2; 22 §1.2 rule 14: every spelling of the page to move names one page, which
// the site reads as the wiki's title of it.
#[tokio::test]
async fn every_spelling_of_the_page_to_move_is_one_page() {
    let api = FakeApi::default();
    for path in [
        "/wiki/Special:MovePage/Project:Open",
        "/wiki/Special:MovePage/project:open",
        "/wiki/Special:MovePage/Project:_open_",
        "/wiki/special:MovePage/project:Open",
        "/w/index.php?title=Special:MovePage&target=project:open",
    ] {
        let (status, body) = get(&api, path, Some("alice")).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(body.contains("Move Project:Open"), "{path}: {body}");
        assert!(
            body.contains("name=\"to\" value=\"Project:Open\""),
            "{path}: {body}"
        );
    }
    for path in [
        "/wiki/Special:MovePage/foo_bar",
        "/wiki/Special:MovePage/Foo%20bar",
        "/wiki/Special:MovePage/foo__bar",
    ] {
        let (_, body) = get(&api, path, Some("alice")).await;
        assert!(
            body.contains("name=\"to\" value=\"Foo bar\""),
            "{path}: {body}"
        );
    }
    let (status, _, _) = post(
        &api,
        "/wiki/Special:MovePage/project:open",
        "alice",
        &[("token", "csrf-alice+\\"), ("to", "Project:Opened")],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(last_write(&api).1["from"], "Project:Open");
}

// 0129 §2; 22 §1.2 rule 14: every spelling of the page to restore names one page, and
// the registry's own name for a namespace is the one written (`Interface`).
#[tokio::test]
async fn every_spelling_of_the_page_to_restore_is_one_page() {
    let api = FakeApi::default();
    for path in [
        "/wiki/Special:Undelete/project:_gone",
        "/wiki/Special:Undelete/Project:gone",
        "/w/index.php?title=special:undelete&target=project:gone",
    ] {
        let (status, body) = get(&api, path, Some("alice")).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        // The wiki was asked for `Project:Gone`, which has three deleted revisions.
        assert!(body.contains("name=\"revs\" value=\"3\""), "{path}: {body}");
    }
    for path in [
        "/wiki/Special:MovePage/mediawiki:foo_bar",
        "/wiki/Special:MovePage/interface:foo_bar",
    ] {
        let (_, body) = get(&api, path, Some("alice")).await;
        assert!(
            body.contains("name=\"to\" value=\"Interface:Foo bar\""),
            "{path}: {body}"
        );
    }
}

// 0010 §10; 19 §2.3: `Special:RenameUser`.
#[tokio::test]
async fn renameuser_is_a_form_for_a_holder_of_the_right() {
    let api = FakeApi::default();
    let (status, body) = get(&api, "/wiki/Special:RenameUser/Carol", Some("alice")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains("name=\"user\" type=\"text\" value=\"Carol\""),
        "{body}"
    );
    assert!(body.contains("name=\"newuser\""), "{body}");
    assert!(body.contains("A name is never reused"), "{body}");
    // A sysop without renameuser is refused, and a reader sent to log in.
    let (status, body) = get(&api, "/wiki/Special:RenameUser", Some("bob")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("permission to rename accounts"), "{body}");
    let (status, body) = get(&api, "/wiki/Special:RenameUser", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Special:UserLogin"), "{body}");
}

#[tokio::test]
async fn renameuser_sends_one_rename() {
    let api = FakeApi::default();
    let (status, headers, _) = post(
        &api,
        "/wiki/Special:RenameUser",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("user", "Carol"),
            ("newuser", "Caroline"),
            ("reason", "asked"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers[header::LOCATION]
            .to_str()
            .unwrap()
            .ends_with("Special:RenameUser/Caroline?done=Caroline")
    );
    let (_, f) = last_write(&api);
    assert_eq!(f["action"], "renameuser");
    assert_eq!(f["user"], "Carol");
    assert_eq!(f["newuser"], "Caroline");
    assert_eq!(f["reason"], "asked");
    // A tombstoned or reserved name comes back on the form.
    let (status, _, body) = post(
        &api,
        "/wiki/Special:RenameUser",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("user", "Carol"),
            ("newuser", "Dave"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("That name is reserved"), "{body}");
    assert!(body.contains("value=\"Dave\""), "{body}");
}

/// 21 §4.1 (0047 §7): Nuke's options. Talk pages for anyone; **Block after nuking** for
/// a holder of `block`, which lands on the Block form naming the job; hiding summaries
/// only for a holder of `deleterevision`, which Alice is not.
#[tokio::test]
async fn special_nuke_offers_its_options() {
    let api = FakeApi::default();
    let listed = "/w/index.php?title=Special:Nuke&listed=1&subsidiaries=1&target=Mallory";
    let (_, body) = get(&api, listed, Some("alice")).await;
    assert!(body.contains("name=\"deletetalk\""), "{body}");
    assert!(body.contains("name=\"blockafter\""), "{body}");
    assert!(!body.contains("name=\"hidesummaries\""), "{body}");
    let (status, headers, _) = post(
        &api,
        "/wiki/Special:Nuke",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("target", "Mallory"),
            ("listed", "1"),
            ("s:page:1", "1"),
            ("deletetalk", "1"),
            ("hidesummaries", "1"),
            ("blockafter", "1"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers[header::LOCATION],
        "/wiki/Special:Block/Mallory?nuked=12"
    );
    let sent = api.writes.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(sent["deletetalk"], "true");
    assert_eq!(sent["hide_summaries"], "true");
    let (_, body) = get(&api, "/wiki/Special:Block/Mallory?nuked=12", Some("alice")).await;
    assert!(body.contains("Nuke job 12 is queued."), "{body}");
}

/// 21 §4.1 (0047 §7): `Special:Nuke` asks a holder of `nuke` for an account, lists what
/// it did by kind with a checkbox each and the reason beside what will be left alone,
/// and starts the job with the boxes that were ticked, landing on the job's page; a
/// large Nuke comes back asking for the name.
#[tokio::test]
async fn special_nuke_lists_then_starts_the_job() {
    let api = FakeApi::default();
    let (status, _) = get(&api, "/wiki/Special:Nuke", Some("bob")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, body) = get(&api, "/wiki/Special:Nuke", None).await;
    assert!(body.contains("Log in to do this."), "{body}");

    // Nothing named: the search form alone, the subsidiaries box ticked.
    let (status, body) = get(&api, "/wiki/Special:Nuke", Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("name=\"target\""), "{body}");
    assert!(body.contains("name=\"pattern\""), "{body}");
    assert!(!body.contains("ts-nuke__form"), "{body}");

    let listed = "/w/index.php?title=Special:Nuke&listed=1&subsidiaries=1&target=Mallory";
    let (status, body) = get(&api, listed, Some("alice")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Pages it created, to delete"), "{body}");
    assert!(
        body.contains("Posts in others&#39; threads, to hide")
            || body.contains("Posts in others' threads, to hide"),
        "{body}"
    );
    assert!(body.contains("name=\"s:page:1\""), "{body}");
    assert!(body.contains("name=\"s:entity:Q9\""), "{body}");
    assert!(body.contains("2 changes"), "{body}");
    // What will be left alone has its reason and no checkbox.
    assert!(!body.contains("name=\"s:page:3\""), "{body}");
    assert!(
        body.contains("left alone: edited since by someone else"),
        "{body}"
    );
    assert!(body.contains("value=\"csrf-alice+\\\""), "{body}");
    assert!(body.contains("/wiki/Special:Block/Mallory"), "{body}");
    assert!(!body.contains("name=\"confirm\""), "{body}");

    let (_, body) = get(
        &api,
        "/w/index.php?title=Special:Nuke&listed=1&target=Nobody",
        Some("alice"),
    )
    .await;
    assert!(body.contains("There is no account by that name."), "{body}");

    // Starting it sends the boxes ticked and lands on the job.
    let (status, headers, _) = post(
        &api,
        "/wiki/Special:Nuke",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("target", "Mallory"),
            ("listed", "1"),
            ("subsidiaries", "1"),
            ("s:page:1", "1"),
            ("s:post:5:8", "1"),
            ("reason", "Spam"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/wiki/Special:Jobs/12");
    let (path, f) = api.writes.lock().unwrap().last().unwrap().clone();
    assert!(path.ends_with("/nuke"), "{path}");
    assert_eq!(f["target"], "\"Mallory\"");
    assert_eq!(f["select"], "[\"page:1\",\"post:5:8\"]");
    assert_eq!(f["reason"], "\"Spam\"");
    assert!(!f.contains_key("subsidiaries"), "{f:?}");
    assert!(!f.contains_key("deletetalk"), "{f:?}");

    // A large Nuke without the name comes back with the field, the ticks kept.
    let (status, _, body) = post(
        &api,
        "/wiki/Special:Nuke",
        "alice",
        &[
            ("token", "csrf-alice+\\"),
            ("target", "Mallory"),
            ("pattern", "big"),
            ("listed", "1"),
            ("s:page:1", "1"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("Type the target&#39;s name to confirm")
            || body.contains("Type the target's name to confirm"),
        "{body}"
    );
    assert!(body.contains("name=\"confirm\""), "{body}");
    assert_eq!(f.get("confirm"), None);
    let last = api.writes.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(last["subsidiaries"], "\"0\"");
}
