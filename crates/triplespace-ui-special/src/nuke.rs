//! `Special:Nuke` (0047 §7; 21 §4.1; 19 §6.3), for a holder of `nuke`: a form naming an
//! account or a change tag, with the window, a title pattern and a namespace; then what
//! the target did, by kind, each with a checkbox, checked as in MediaWiki, and what will
//! be left alone marked with the reason; then the job, whose page the submission lands
//! on. Above `nuke.confirm_threshold` candidates the form asks for the target's name
//! again. Three options sit over the button: the deleted pages' talk pages go too; the
//! target's edit summaries are hidden, for a holder of `deleterevision`; and, for an
//! account and a holder of `block`, **Block after nuking**, which lands on
//! `Special:Block` for the target, naming the job, in place of the job's page. The API
//! checks everything at its end, and its refusal is shown over the form.

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use triplespace_client::Incoming;
use triplespace_client::nuke::{NukeAsk, NukeOptions, NukePreview};
use triplespace_client::settings::Saved;

use triplespace_ui_kit::Site;
use triplespace_ui_kit::choice::Choice;
use triplespace_ui_kit::codex::{Action, Button, MessageKind, Weight};
use triplespace_ui_kit::codex::{ButtonModel, Message, MessageModel};
use triplespace_ui_kit::controls::{CheckRow, ControlModel, FieldRow};
use triplespace_ui_kit::features::Feature;
use triplespace_ui_kit::frame::{Page, title_url};
use triplespace_ui_kit::i18n::Messages;
use triplespace_ui_kit::pages::{self, Context, Params, Peer};
use triplespace_ui_pages::moderation::{gate, link_to, reason_row};

const TITLE: &str = "Special:Nuke";

/// The groups, in the order the page lists them.
const GROUPS: [&str; 6] = [
    "created-page",
    "created-thread",
    "created-entity",
    "edited-page",
    "edited-entity",
    "post",
];

/// `Special:Nuke` as Plain's `special/nuke.html` draws it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct NukePage {
    /// A refusal, then what the page does.
    pub notices: Vec<MessageModel>,
    /// The fields naming the target and narrowing the list.
    pub fields: Vec<FieldRow>,
    /// **With its subsidiaries**.
    pub subsidiaries: CheckRow,
    /// **List**.
    pub list: ButtonModel,
    /// What the target did, once one is named.
    pub result: Option<ResultModel>,
}

/// The candidates and the form that nukes them.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ResultModel {
    /// Said in place of the list where there is nothing.
    pub empty: Option<String>,
    /// Where the form posts.
    pub action: String,
    /// The CSRF token.
    pub token: String,
    /// The search, carried along: `(name, value)`.
    pub hidden: Vec<(String, String)>,
    /// The groups that have candidates.
    pub groups: Vec<GroupModel>,
    /// The reason.
    pub reason: FieldRow,
    /// The target's name again, above the threshold.
    pub confirm: Option<FieldRow>,
    /// The options: talk pages, edit summaries, **Block after nuking**.
    pub options: Vec<CheckRow>,
    /// **Nuke**.
    pub submit: ButtonModel,
    /// `Special:Block` for the target.
    pub block: Option<Choice>,
}

/// One kind of contribution.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GroupModel {
    /// What Nuke does with it.
    pub heading: String,
    /// Its candidates.
    pub items: Vec<ItemModel>,
}

/// One candidate.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ItemModel {
    /// Its checkbox, labelled with its title; `None` where it will be left alone.
    pub check: Option<ControlModel>,
    /// Its title, where it has no checkbox.
    pub title: String,
    /// How many changes it stands for, or why it is left alone.
    pub note: String,
}

fn ask_of(params: &Params) -> NukeAsk {
    let field = |k: &str| {
        params
            .map
            .get(k)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    NukeAsk {
        target: field("target"),
        tag: field("tag"),
        // On by default; the search form sends `subsidiaries=0` through a hidden field
        // when the box is cleared, since an unchecked box sends nothing.
        subsidiaries: !params.map.contains_key("listed") || params.map.contains_key("subsidiaries"),
        from: field("from"),
        until: field("until"),
        pattern: field("pattern"),
        namespace: field("namespace"),
    }
}

/// The checkbox name of a candidate.
fn box_name(id: &str) -> String {
    format!("s:{id}")
}

fn refusal(m: &Messages, code: &str, info: &str) -> String {
    match code {
        "nosuchuser" => m.get("ts-nuke-nosuchuser"),
        "nuke-nothing" => m.get("ts-nuke-nothing"),
        "nuke-confirm" => m.get("ts-nuke-confirm-wrong"),
        "badtimestamp" => m.get("ts-nuke-badtimestamp"),
        "badnamespace" => m.get("ts-nuke-badnamespace"),
        "permissiondenied" => m.with("ts-moderation-denied", &["nuke"]),
        "badtoken" => m.get("ts-login-expired"),
        _ => {
            if info.is_empty() {
                code.to_string()
            } else {
                info.to_string()
            }
        }
    }
}

/// The options over the button: off until ticked, and a form that came back keeps what
/// was ticked.
fn options_of(cx: &Context, ask: &NukeAsk, checked: Option<&Params>) -> Vec<CheckRow> {
    let m = &cx.m;
    let option = |name: &str| {
        let id = format!("ts-nuke-{name}");
        CheckRow {
            class: "ts-protect__talk".into(),
            control: ControlModel::check(
                &id,
                name,
                checked.is_some_and(|p| p.map.contains_key(name)),
                m.get(&id),
            ),
            help: m.get(&format!("{id}-help")),
        }
    };
    let mut options = vec![option("deletetalk")];
    if cx.holds("deleterevision") {
        options.push(option("hidesummaries"));
    }
    if !ask.target.is_empty() && cx.holds("block") {
        options.push(option("blockafter"));
    }
    options
}

fn result_model(
    cx: &Context,
    ask: &NukeAsk,
    preview: &NukePreview,
    token: &str,
    reason: &str,
    checked: Option<&Params>,
) -> ResultModel {
    let m = &cx.m;
    let options = options_of(cx, ask, checked);
    let mut groups = Vec::new();
    for group in GROUPS {
        let items: Vec<ItemModel> = preview
            .candidates
            .iter()
            .filter(|c| c.group == group)
            .map(|c| {
                if let Some(why) = &c.left {
                    return ItemModel {
                        check: None,
                        title: c.title.clone(),
                        note: m.with("ts-nuke-left", &[why]),
                    };
                }
                let name = box_name(&c.id);
                // Checked as in MediaWiki; a form that came back keeps what was ticked.
                let on = checked.is_none_or(|p| p.map.contains_key(&name));
                ItemModel {
                    check: Some(ControlModel::check(&name, &name, on, c.title.clone())),
                    title: c.title.clone(),
                    note: m.with("ts-nuke-records", &[&c.records.to_string()]),
                }
            })
            .collect();
        if !items.is_empty() {
            groups.push(GroupModel {
                heading: m.get(&format!("ts-nuke-group-{group}")),
                items,
            });
        }
    }
    let mut hidden: Vec<(String, String)> = [
        ("target", &ask.target),
        ("tag", &ask.tag),
        ("from", &ask.from),
        ("until", &ask.until),
        ("pattern", &ask.pattern),
        ("namespace", &ask.namespace),
    ]
    .into_iter()
    .filter(|(_, v)| !v.is_empty())
    .map(|(k, v)| (k.to_string(), v.clone()))
    .collect();
    hidden.push(("listed".into(), "1".into()));
    if ask.subsidiaries {
        hidden.push(("subsidiaries".into(), "1".into()));
    }
    let confirm = (preview.actionable > preview.confirm_threshold).then(|| {
        let mut row = FieldRow::text(
            "ts-nuke-confirm",
            "confirm",
            m.with("ts-nuke-confirm", &[&preview.named]),
            "",
            true,
        );
        row.help = Some(m.with(
            "ts-nuke-confirm-help",
            &[&preview.confirm_threshold.to_string()],
        ));
        row
    });
    ResultModel {
        empty: preview.candidates.is_empty().then(|| m.get("ts-nuke-none")),
        action: format!("/wiki/{TITLE}"),
        token: token.to_string(),
        hidden,
        groups,
        reason: reason_row(m, "ts-nuke-reason", reason),
        confirm,
        options,
        submit: Button {
            label: &m.get("ts-nuke-submit"),
            kind: "submit",
            action: Action::Destructive,
            weight: Weight::Primary,
        }
        .model(),
        block: (!ask.target.is_empty()).then(|| {
            link_to(
                format!("/wiki/Special:Block/{}", title_url(&ask.target)),
                m.with("ts-nuke-block", &[&ask.target]),
            )
        }),
    }
}

/// The page: the search form and, where a target is named, its candidates.
async fn page(
    site: &Site,
    mut cx: Context,
    headers: &HeaderMap,
    incoming: &Incoming,
    params: &Params,
    notice: Option<(MessageKind, String)>,
    posted: bool,
) -> Response {
    if !cx.features.has(Feature::Nuke) {
        return pages::no_page(&cx, headers, TITLE.to_string());
    }
    let heading = cx.m.get("ts-nuke-title");
    if let Some(r) = gate(&cx, headers, TITLE, &heading, "nuke", "view") {
        return r;
    }
    let ask = ask_of(params);
    let mut notices: Vec<MessageModel> = notice
        .iter()
        .map(|(k, t)| Message::block(*k, t).model())
        .collect();
    let mut result = None;
    let mut cookies = Vec::new();
    if !ask.target.is_empty() || !ask.tag.is_empty() {
        match site.client().nuke_preview(incoming, &ask).await {
            Ok(Saved::Ok(preview)) => {
                let token = match site.client().token(incoming, "csrf").await {
                    Ok(t) => t,
                    Err(e) => return pages::api_failed(&cx, headers, &e),
                };
                cx.inputs.push(token.value.cache);
                let reason = params.map.get("reason").map_or("", String::as_str);
                result = Some(result_model(
                    &cx,
                    &ask,
                    &preview,
                    &token.value.value,
                    reason,
                    posted.then_some(params),
                ));
                cookies = token.set_cookies;
            }
            Ok(Saved::Refused(r)) => {
                let first = r.first();
                let text = refusal(
                    &cx.m,
                    first.map_or("", |x| x.code.as_str()),
                    first.map_or("", |x| x.message.as_str()),
                );
                notices.push(Message::block(MessageKind::Error, &text).model());
            }
            Err(e) => return pages::api_failed(&cx, headers, &e),
        }
    }
    let m = &cx.m;
    notices.push(Message::block(MessageKind::Notice, &m.get("ts-nuke-intro")).model());
    let field = |id: &str, name: &str, value: &str| {
        let mut row = FieldRow::text(id, name, m.get(id), value, false);
        row.help = Some(m.get(&format!("{id}-help")));
        row
    };
    let model = NukePage {
        notices,
        fields: vec![
            field("ts-nuke-target", "target", &ask.target),
            field("ts-nuke-tag", "tag", &ask.tag),
            field("ts-nuke-pattern", "pattern", &ask.pattern),
            field("ts-nuke-namespace", "namespace", &ask.namespace),
            field("ts-nuke-from", "from", &ask.from),
            field("ts-nuke-until", "until", &ask.until),
        ],
        subsidiaries: CheckRow {
            class: "ts-protect__talk".into(),
            control: ControlModel::check(
                "ts-nuke-subsidiaries",
                "subsidiaries",
                ask.subsidiaries,
                m.get("ts-nuke-subsidiaries"),
            ),
            help: m.get("ts-nuke-subsidiaries-help"),
        },
        list: Button {
            label: &m.get("ts-nuke-list"),
            kind: "submit",
            action: Action::Progressive,
            weight: Weight::Normal,
        }
        .model(),
        result,
    };
    let body = cx.draw("special/nuke.html", &model);
    let r = pages::respond(&cx, headers, StatusCode::OK, |_| Page {
        title: heading.clone(),
        returnto: Some(TITLE.to_string()),
        body,
        ..Page::default()
    });
    pages::with_cookies(r, &cookies)
}

/// `GET Special:Nuke`.
pub async fn serve(site: &Site, headers: &HeaderMap, peer: Peer, params: &Params) -> Response {
    let incoming = pages::incoming(headers, peer);
    let cx = match pages::context(site, &incoming, &params.map).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    page(site, cx, headers, &incoming, params, None, false).await
}

/// `POST Special:Nuke`: queues the job and lands on its page.
pub async fn post(site: &Site, headers: &HeaderMap, peer: Peer, params: &Params) -> Response {
    let incoming = pages::incoming(headers, peer);
    let cx = match pages::context(site, &incoming, &params.map).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    if !cx.features.has(Feature::Nuke) {
        return pages::no_page(&cx, headers, TITLE.to_string());
    }
    let ask = ask_of(params);
    let select: Vec<String> = params
        .map
        .keys()
        .filter_map(|k| k.strip_prefix("s:").map(str::to_string))
        .collect();
    let field = |k: &str| params.map.get(k).map_or("", String::as_str);
    match site
        .client()
        .start_nuke(
            &incoming,
            &ask,
            NukeOptions {
                deletetalk: params.map.contains_key("deletetalk"),
                hide_summaries: params.map.contains_key("hidesummaries"),
            },
            &select,
            field("reason").trim(),
            field("confirm"),
            field("token"),
        )
        .await
    {
        Ok(Saved::Ok(v)) => {
            let job = v["job"].as_u64();
            // **Block after nuking**: the Block form for the target, naming the job.
            if params.map.contains_key("blockafter") && !ask.target.is_empty() {
                let nuked = job.map(|j| format!("?nuked={j}")).unwrap_or_default();
                return pages::see_other(
                    &format!("/wiki/Special:Block/{}{nuked}", title_url(&ask.target)),
                    &[],
                );
            }
            match job {
                Some(job) => pages::see_other(&format!("/wiki/Special:Jobs/{job}"), &[]),
                None => pages::see_other("/wiki/Special:Jobs", &[]),
            }
        }
        Ok(Saved::Refused(r)) => {
            let first = r.first();
            let text = refusal(
                &cx.m,
                first.map_or("", |x| x.code.as_str()),
                first.map_or("", |x| x.message.as_str()),
            );
            page(
                site,
                cx,
                headers,
                &incoming,
                params,
                Some((MessageKind::Error, text)),
                true,
            )
            .await
        }
        Err(e) => pages::api_failed(&cx, headers, &e),
    }
}
