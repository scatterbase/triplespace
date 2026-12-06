//! `Special:RevisionDelete` (0023 §9, A20; 21 §6.1): the visibility of revisions, as a
//! page. `?type=revision&ids=1|2` names them, as MediaWiki's page takes them; `type` may
//! be `logging` for log events, and `target` is the page to go back to. For each of the
//! three parts (the text, the summary, the author's name) the form offers to leave it,
//! hide it or show it again, with a reason, to a holder of `deleterevision`. Over the
//! form it says what is hidden of each revision now (A21), read again after a change.
//! The API decides the rest (`action=revisiondelete`; 09 §6.3).
//!
//! A post in a thread is a revision too, and this is how one hidden with the job that
//! wrote it (0104 §3) is shown again: its thread links here.

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::Value;
use triplespace_client::Incoming;
use triplespace_client::rights::RevisionVisibility;
use triplespace_client::settings::Saved;

use triplespace_ui_kit::Site;
use triplespace_ui_kit::choice::Choice;
use triplespace_ui_kit::codex::Weight;
use triplespace_ui_kit::codex::{Action, Button, ButtonModel, Message, MessageKind, MessageModel};
use triplespace_ui_kit::controls::{ControlModel, FieldRow, OptionModel};
use triplespace_ui_kit::features::Feature;
use triplespace_ui_kit::frame::{Page, title_url};
use triplespace_ui_kit::i18n::Messages;
use triplespace_ui_kit::pages::{self, Context, Params, Peer};
use triplespace_ui_pages::moderation::{GateModel, gate, link_to, reason_row};

const TITLE: &str = "Special:RevisionDelete";

/// The three parts, by the names `action=revisiondelete` gives them.
const PARTS: [&str; 3] = ["content", "comment", "user"];

/// `Special:RevisionDelete` as Plain's `special/revisiondelete.html` draws it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RevisionDeletePage {
    /// The notice it came back with, then what the page does and to which revisions.
    pub notices: Vec<MessageModel>,
    /// Where it posts.
    pub action: String,
    /// The CSRF token.
    pub token: String,
    /// What is hidden of each revision now, one line each; empty for log events.
    pub state: Vec<String>,
    /// `type`, `ids` and `target`, carried through.
    pub hidden: Vec<(String, String)>,
    /// One select per part: leave, hide, show.
    pub parts: Vec<FieldRow>,
    /// The reason.
    pub reason: FieldRow,
    /// **Change visibility**.
    pub submit: ButtonModel,
    /// Back to the page the revisions are of, where one was named.
    pub cancel: Option<Choice>,
}

/// What a request names.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ask {
    /// `revision` or `logging`.
    kind: String,
    /// The IDs, as given, each a number.
    ids: Vec<u64>,
    /// The page to go back to.
    target: Option<String>,
}

/// Reads `type`, `ids` and `target`. `None` where no ID is named, an ID is no number,
/// or the type is one the page does not take.
fn ask(params: &Params) -> Option<Ask> {
    let get = |k: &str| {
        params
            .map
            .get(k)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
    };
    let kind = match get("type").unwrap_or("revision") {
        "revision" | "archive" => "revision",
        "logging" => "logging",
        _ => return None,
    };
    let ids = get("ids")?
        .split(['|', ','])
        .map(|s| s.trim().parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    Some(Ask {
        kind: kind.to_string(),
        ids,
        target: get("target").map(|t| t.replace('_', " ")),
    })
}

fn joined(ids: &[u64], with: &str) -> String {
    ids.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(with)
}

/// The select of one part, with what was chosen.
fn part_row(m: &Messages, part: &str, chosen: &str) -> FieldRow {
    let id = format!("ts-revdel-{part}");
    let option = |value: &str, key: &str| OptionModel {
        value: value.to_string(),
        label: m.get(key),
        selected: chosen == value,
    };
    FieldRow {
        id: id.clone(),
        label: m.get(&id),
        class: None,
        control: ControlModel::Select {
            id: Some(id),
            name: part.to_string(),
            options: vec![
                option("", "ts-revdel-leave"),
                option("hide", "ts-revdel-hide"),
                option("show", "ts-revdel-show"),
            ],
            described_by: None,
        },
        help: None,
        help_id: None,
    }
}

/// The page with no revisions named: it says how it is reached.
fn unnamed(cx: &Context, headers: &HeaderMap) -> Response {
    let body = cx.draw(
        "moderation/gate.html",
        GateModel::notice(MessageKind::Notice, &cx.m.get("ts-revdel-unnamed")),
    );
    pages::respond(cx, headers, StatusCode::OK, |m| Page {
        title: m.get("ts-revdel-title"),
        returnto: Some(TITLE.to_string()),
        body,
        ..Page::default()
    })
}

/// The form.
async fn form(
    site: &Site,
    mut cx: Context,
    headers: &HeaderMap,
    incoming: &Incoming,
    ask: &Ask,
    notices: Vec<(MessageKind, String)>,
    typed: &Params,
) -> Response {
    let heading = cx.m.get("ts-revdel-title");
    if let Some(r) = gate(
        &cx,
        headers,
        TITLE,
        &heading,
        "deleterevision",
        "revisiondelete",
    ) {
        return r;
    }
    let token = match site.client().token(incoming, "csrf").await {
        Ok(t) => t,
        Err(e) => return pages::api_failed(&cx, headers, &e),
    };
    cx.inputs.push(token.value.cache);
    let m = &cx.m;
    let field = |k: &str| typed.map.get(k).map_or("", String::as_str);
    let mut notices_now: Vec<MessageModel> = notices
        .iter()
        .map(|(k, t)| Message::block(*k, t).model())
        .collect();
    let which = if ask.kind == "logging" {
        "ts-revdel-intro-logging"
    } else {
        "ts-revdel-intro"
    };
    notices_now.push(
        Message::block(
            MessageKind::Notice,
            &m.with(which, &[&joined(&ask.ids, ", ")]),
        )
        .model(),
    );
    // What is hidden now, as `prop=revisions` reports it; log events are not read.
    let mut state = Vec::new();
    if ask.kind == "revision" {
        let now = match site.client().revision_visibility(incoming, &ask.ids).await {
            Ok(v) => v,
            Err(e) => return pages::api_failed(&cx, headers, &e),
        };
        state = ask
            .ids
            .iter()
            .map(|id| state_line(m, *id, now.iter().find(|v| v.revid == *id)))
            .collect();
    }
    let mut hidden = vec![
        ("type".to_string(), ask.kind.clone()),
        ("ids".to_string(), joined(&ask.ids, "|")),
    ];
    if let Some(t) = &ask.target {
        hidden.push(("target".to_string(), t.clone()));
    }
    let model = RevisionDeletePage {
        notices: notices_now,
        action: format!("/wiki/{TITLE}"),
        token: token.value.value.clone(),
        state,
        hidden,
        parts: PARTS.iter().map(|p| part_row(m, p, field(p))).collect(),
        reason: reason_row(m, "ts-revdel-reason", field("reason")),
        submit: Button {
            label: &m.get("ts-revdel-submit"),
            kind: "submit",
            action: Action::Progressive,
            weight: Weight::Primary,
        }
        .model(),
        cancel: ask.target.as_ref().map(|t| {
            link_to(
                format!("/wiki/{}", title_url(t)),
                m.with("ts-revdel-back", &[t]),
            )
        }),
    };
    let body = cx.draw("special/revisiondelete.html", &model);
    let r = pages::respond(&cx, headers, StatusCode::OK, |_| Page {
        title: heading.clone(),
        returnto: Some(TITLE.to_string()),
        body,
        ..Page::default()
    });
    pages::with_cookies(r, &token.set_cookies)
}

/// `GET Special:RevisionDelete?type=…&ids=…`.
pub async fn serve(site: &Site, headers: &HeaderMap, peer: Peer, params: &Params) -> Response {
    let incoming = pages::incoming(headers, peer);
    let cx = match pages::context(site, &incoming, &params.map).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    if !cx.features.has(Feature::RevisionDelete) {
        return pages::no_page(&cx, headers, TITLE.to_string());
    }
    let Some(ask) = ask(params) else {
        return unnamed(&cx, headers);
    };
    form(
        site,
        cx,
        headers,
        &incoming,
        &ask,
        Vec::new(),
        &Params::default(),
    )
    .await
}

fn refusal(m: &Messages, code: &str, info: &str) -> String {
    match code {
        "permissiondenied" => m.with("ts-moderation-denied", &["deleterevision"]),
        "badtoken" => m.get("ts-login-expired"),
        "revdelete-nooversight" => m.get("ts-revdel-nothing-chosen"),
        _ if info.is_empty() => code.to_string(),
        _ => info.to_string(),
    }
}

/// What is hidden of one revision now, or that there is none by that ID.
fn state_line(m: &Messages, id: u64, now: Option<&RevisionVisibility>) -> String {
    let id = id.to_string();
    let Some(v) = now else {
        return m.with("ts-revdel-missing", &[&id]);
    };
    let hidden: Vec<String> = [
        (v.text, "ts-revdel-content"),
        (v.comment, "ts-revdel-comment"),
        (v.user, "ts-revdel-user"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, key)| m.get(key))
    .collect();
    if hidden.is_empty() {
        m.with("ts-revdel-state-shown", &[&id])
    } else if v.suppressed {
        m.with("ts-revdel-state-suppressed", &[&id, &hidden.join(", ")])
    } else {
        m.with("ts-revdel-state-hidden", &[&id, &hidden.join(", ")])
    }
}

/// What the API said: one notice that the change was made, where any was, and one for
/// each revision it did not find. The state over the form says the rest.
fn outcomes(m: &Messages, answer: &Value) -> Vec<(MessageKind, String)> {
    let items = answer["revisiondelete"]["items"].as_array();
    let mut out = Vec::new();
    if items.is_some_and(|i| i.iter().any(|i| i["status"] == "Success")) {
        out.push((MessageKind::Success, m.get("ts-revdel-changed")));
    }
    for i in items
        .into_iter()
        .flatten()
        .filter(|i| i["status"] != "Success")
    {
        let id = i["id"].as_u64().unwrap_or_default().to_string();
        out.push((MessageKind::Error, m.with("ts-revdel-missing", &[&id])));
    }
    out
}

/// `POST Special:RevisionDelete`.
pub async fn post(site: &Site, headers: &HeaderMap, peer: Peer, params: &Params) -> Response {
    let incoming = pages::incoming(headers, peer);
    let cx = match pages::context(site, &incoming, &params.map).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    if !cx.features.has(Feature::RevisionDelete) {
        return pages::no_page(&cx, headers, TITLE.to_string());
    }
    let Some(ask) = ask(params) else {
        return unnamed(&cx, headers);
    };
    let field = |k: &str| params.map.get(k).map_or("", String::as_str);
    let chosen = |what: &str| -> String {
        PARTS
            .iter()
            .filter(|p| field(p) == what)
            .copied()
            .collect::<Vec<_>>()
            .join("|")
    };
    let (hide, show) = (chosen("hide"), chosen("show"));
    if hide.is_empty() && show.is_empty() {
        let text = cx.m.get("ts-revdel-nothing-chosen");
        return form(
            site,
            cx,
            headers,
            &incoming,
            &ask,
            vec![(MessageKind::Error, text)],
            params,
        )
        .await;
    }
    let ids = joined(&ask.ids, "|");
    match site
        .client()
        .revisiondelete(
            &incoming,
            &ask.kind,
            &ids,
            &hide,
            &show,
            field("reason").trim(),
            field("token"),
        )
        .await
    {
        Ok(Saved::Ok(v)) => {
            let notices = outcomes(&cx.m, &v);
            // The choices are spent: the form comes back as it began.
            form(
                site,
                cx,
                headers,
                &incoming,
                &ask,
                notices,
                &Params::default(),
            )
            .await
        }
        Ok(Saved::Refused(r)) => {
            let first = r.first();
            let text = refusal(
                &cx.m,
                first.map_or("", |x| x.code.as_str()),
                first.map_or("", |x| x.message.as_str()),
            );
            form(
                site,
                cx,
                headers,
                &incoming,
                &ask,
                vec![(MessageKind::Error, text)],
                params,
            )
            .await
        }
        Err(e) => pages::api_failed(&cx, headers, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> Params {
        let mut p = Params::default();
        for (k, v) in pairs {
            p.map.insert((*k).to_string(), (*v).to_string());
        }
        p
    }

    // 0023 §9 (A20): the page takes MediaWiki's `type`, `ids` and `target`.
    #[test]
    fn the_request_names_revisions_as_mediawikis_page_takes_them() {
        let a = ask(&params(&[("ids", "12|15"), ("target", "Thread:A_b")])).unwrap();
        assert_eq!(a.kind, "revision");
        assert_eq!(a.ids, vec![12, 15]);
        assert_eq!(a.target.as_deref(), Some("Thread:A b"));
        assert_eq!(
            ask(&params(&[("type", "logging"), ("ids", "7")]))
                .unwrap()
                .kind,
            "logging"
        );
        assert_eq!(
            ask(&params(&[("type", "archive"), ("ids", "7")]))
                .unwrap()
                .kind,
            "revision"
        );
        assert!(ask(&params(&[])).is_none());
        assert!(ask(&params(&[("ids", "seven")])).is_none());
        assert!(ask(&params(&[("type", "oldimage"), ("ids", "7")])).is_none());
    }

    // 0023 A21: what is hidden now is said of each revision.
    #[test]
    fn the_state_of_each_revision_is_said() {
        let m = Messages::for_language("en");
        let v = |text, suppressed| RevisionVisibility {
            revid: 4,
            text,
            comment: false,
            user: false,
            suppressed,
        };
        assert_eq!(
            state_line(&m, 4, Some(&v(false, false))),
            "Revision 4: nothing is hidden."
        );
        assert_eq!(
            state_line(&m, 4, Some(&v(true, false))),
            "Revision 4: hidden now: Text."
        );
        assert!(state_line(&m, 4, Some(&v(true, true))).contains("suppressed"));
        assert_eq!(state_line(&m, 9, None), "There is no revision 9.");
    }

    #[test]
    fn a_change_is_said_once_and_each_miss_named() {
        let m = Messages::for_language("en");
        let answer = serde_json::json!({"revisiondelete": {"items": [
            {"id": 4, "status": "Success", "texthidden": true},
            {"id": 5, "status": "Success"},
            {"id": 6, "status": "Fail"},
        ]}});
        let out = outcomes(&m, &answer);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0, MessageKind::Success);
        assert_eq!(
            out[1],
            (MessageKind::Error, "There is no revision 6.".to_string())
        );
    }
}
