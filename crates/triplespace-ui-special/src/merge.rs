//! `Special:MergeItems` and `Special:RedirectEntity` (0047 §5; 21 §3.1), server-rendered and
//! usable without JavaScript, at Wikibase's addresses: `fromid=`, `toid=` and `summary=`
//! fill the form, and `ignoreconflicts=` ticks what a merge is to go past.
//!
//! Each posts back here and writes through the module every other client uses
//! (`wbmergeitems`, `wbcreateredirect`), then comes back with what was done and the two
//! entities; a refusal is shown above the form with what was typed. An address fills the
//! form and never merges: only the posted form, with its token, writes.
//!
//! **A merge that meets a conflict** offers to go past that kind of conflict, which is when
//! its checkbox first shows. **Two items of two namespaces** are refused, and the refusal
//! has a button that links them as the same item, which is what can be done with them (0047
//! §5 (A55)).

use std::collections::BTreeMap;

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use triplespace_client::merge::CROSS_NAMESPACE;
use triplespace_client::settings::Saved;
use triplespace_client::{Incoming, MergeForm, MergeOutcome};

use triplespace_ui_kit::Site;
use triplespace_ui_kit::choice::Choice;
use triplespace_ui_kit::codex::{
    Action, Button, ButtonModel, Message, MessageKind, MessageModel, Weight,
};
use triplespace_ui_kit::controls::{CheckRow, ControlModel, FieldRow};
use triplespace_ui_kit::features::Feature;
use triplespace_ui_kit::frame::{Page, title_url};
use triplespace_ui_kit::i18n::Messages;
use triplespace_ui_kit::pages::{self, Context, Params, Peer};
use triplespace_ui_kit::values::implied_type;
use triplespace_ui_pages::entity::entity_href;
use triplespace_ui_pages::moderation::{GateModel, link_to};

/// The kinds of conflict a merge can go past, in the order Wikibase names them.
const CONFLICTS: [&str; 3] = ["description", "sitelink", "statement"];

/// The two forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// `Special:MergeItems`.
    Merge,
    /// `Special:RedirectEntity`.
    Redirect,
}

impl Which {
    /// The form a special page's name names.
    #[must_use]
    pub fn of(name: &str) -> Option<Self> {
        Some(match name {
            "MergeItems" | "MergeItem" => Self::Merge,
            "RedirectEntity" | "EntityRedirect" | "ItemRedirect" | "RedirectItem" => Self::Redirect,
            _ => return None,
        })
    }

    fn title(self) -> &'static str {
        match self {
            Self::Merge => "Special:MergeItems",
            Self::Redirect => "Special:RedirectEntity",
        }
    }

    fn key(self, suffix: &str) -> String {
        let name = match self {
            Self::Merge => "mergeitems",
            Self::Redirect => "redirectentity",
        };
        format!("ts-{name}-{suffix}")
    }

    /// The rights that let someone use the form, any one of them: a property is redirected
    /// with a right of its own (04 §4.10).
    fn rights(self) -> &'static [&'static str] {
        match self {
            Self::Merge => &["item-merge"],
            Self::Redirect => &["item-redirect", "ts-linkproperty"],
        }
    }
}

/// What the form holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Input {
    from: String,
    to: String,
    summary: String,
    /// The kinds of conflict to go past.
    ignore: Vec<String>,
}

impl Input {
    /// From the parameters, each conflict as Wikibase's `ignoreconflicts=a|b` or as the
    /// form's own checkbox.
    fn of(params: &Params) -> Self {
        let get = |k: &str| {
            let given = params.map.get(k).map(|v| v.trim().to_string());
            given.unwrap_or_default()
        };
        let asked = get("ignoreconflicts");
        let ignore = CONFLICTS.iter().filter(|kind| {
            asked.split('|').any(|a| a.trim() == **kind)
                || params.map.contains_key(&format!("ignore-{kind}"))
        });
        Self {
            from: get("fromid"),
            to: get("toid"),
            summary: get("summary"),
            ignore: ignore.map(ToString::to_string).collect(),
        }
    }

    /// The parameters that fill the form with it again.
    fn query(&self) -> String {
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        let ignore = self.ignore.join("|");
        for (k, v) in [
            ("fromid", &self.from),
            ("toid", &self.to),
            ("summary", &self.summary),
            ("ignoreconflicts", &ignore),
        ] {
            if !v.is_empty() {
                q.append_pair(k, v);
            }
        }
        q.finish()
    }
}

/// What a form did, as the address it goes on to says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Done {
    Redirected,
    Kept,
    Linked,
    Held,
}

impl Done {
    const ALL: [Self; 4] = [Self::Redirected, Self::Kept, Self::Linked, Self::Held];

    fn name(self) -> &'static str {
        match self {
            Self::Redirected => "redirected",
            Self::Kept => "kept",
            Self::Linked => "linked",
            Self::Held => "held",
        }
    }

    /// The message that says it, and how it is said: what was done in full, or with
    /// something left to know.
    fn said(self, which: Which, m: &Messages, input: &Input) -> MessageModel {
        let key = match which {
            Which::Merge => which.key(&format!("done-{}", self.name())),
            Which::Redirect => which.key("done"),
        };
        let kind = match self {
            Self::Redirected | Self::Linked => MessageKind::Success,
            Self::Kept | Self::Held => MessageKind::Warning,
        };
        Message::block(kind, &m.with(&key, &[&input.from, &input.to])).model()
    }
}

/// Either form as Plain's `special/merge.html` draws it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MergePage {
    /// What was done, or why it was not.
    pub notices: Vec<MessageModel>,
    /// The two entities, where something was done to them.
    pub entities: Vec<Choice>,
    /// The button that links two items a merge cannot join.
    pub link: Option<LinkOffer>,
    /// What the form does.
    pub intro: String,
    /// Where both forms post.
    pub action: String,
    /// The CSRF token.
    pub token: String,
    /// The two IDs and the summary.
    pub fields: Vec<FieldRow>,
    /// The conflicts to go past, each once it has come up.
    pub options: Vec<CheckRow>,
    /// **Merge items** or **Redirect**.
    pub submit: ButtonModel,
}

/// The form that links two items as the same one.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LinkOffer {
    /// What it sends, by name.
    pub hidden: Vec<(String, String)>,
    /// **Link as the same item**.
    pub submit: ButtonModel,
}

/// What stands above the form.
#[derive(Debug, Default)]
struct Above {
    notices: Vec<MessageModel>,
    entities: Vec<Choice>,
    link: bool,
}

impl Above {
    /// A refusal alone.
    fn refused(text: &str) -> Self {
        Self {
            notices: vec![Message::block(MessageKind::Error, text).model()],
            ..Self::default()
        }
    }
}

fn primary(label: &str) -> ButtonModel {
    Button {
        label,
        kind: "submit",
        action: Action::Progressive,
        weight: Weight::Primary,
    }
    .model()
}

/// The page's model. `conflict` is the kind of conflict that was just met.
fn model(
    m: &Messages,
    which: Which,
    input: &Input,
    token: &str,
    above: Above,
    conflict: Option<&str>,
) -> MergePage {
    let row = |name: &str, key: &str, value: &str, required: bool| {
        FieldRow::text(
            &format!("ts-merge-{name}"),
            name,
            m.get(key),
            value,
            required,
        )
    };
    let shown = |kind: &str| {
        let met = conflict == Some(kind) || input.ignore.iter().any(|k| k == kind);
        which == Which::Merge && met
    };
    let option = |kind: &str| {
        let key = which.key(&format!("ignore-{kind}"));
        let name = format!("ignore-{kind}");
        let on = input.ignore.iter().any(|k| k == kind);
        CheckRow {
            class: "ts-merge__option".into(),
            control: ControlModel::check(&format!("ts-merge-{name}"), &name, on, m.get(&key)),
            help: m.get(&format!("{key}-help")),
        }
    };
    let hidden = [
        ("fromid", &input.from),
        ("toid", &input.to),
        ("summary", &input.summary),
    ];
    MergePage {
        link: above.link.then(|| LinkOffer {
            hidden: hidden
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).clone()))
                .chain([("link".to_string(), "1".to_string())])
                .collect(),
            submit: primary(&m.get("ts-mergeitems-link")),
        }),
        notices: above.notices,
        entities: above.entities,
        intro: m.get(&which.key("intro")),
        action: format!("/w/index.php?title={}", title_url(which.title())),
        token: token.to_string(),
        fields: vec![
            row("fromid", &which.key("from"), &input.from, true),
            row("toid", &which.key("to"), &input.to, true),
            row("summary", "ts-mergeitems-summary", &input.summary, false),
        ],
        options: CONFLICTS
            .iter()
            .filter(|kind| shown(kind))
            .map(|kind| option(kind))
            .collect(),
        submit: primary(&m.get(&which.key("submit"))),
    }
}

/// The context, or the response that ends the request: the form not offered here (`404`), a
/// reader asked to log in, or someone without the right told so.
async fn start(
    site: &Site,
    headers: &HeaderMap,
    incoming: &Incoming,
    which: Which,
    query: &BTreeMap<String, String>,
    input: &Input,
) -> Result<Context, Response> {
    let cx = pages::context(site, incoming, query).await?;
    if !cx.features.has(Feature::Merge) {
        return Err(pages::no_page(&cx, headers, which.title().to_string()));
    }
    let (status, model) = if cx.user.is_none() {
        let back = input.query();
        let back: String = url::form_urlencoded::byte_serialize(back.as_bytes()).collect();
        let href = format!(
            "/wiki/Special:UserLogin?returnto={}&returntoquery={back}",
            title_url(which.title()),
        );
        let model = GateModel::login(&cx.m, "ts-moderation-login", href);
        (StatusCode::OK, model)
    } else if which.rights().iter().any(|r| cx.holds(r)) {
        return Ok(cx);
    } else {
        let text = cx.m.with("ts-moderation-denied", &[which.rights()[0]]);
        let model = GateModel::notice(MessageKind::Error, &text);
        (StatusCode::FORBIDDEN, model)
    };
    let body = cx.draw("moderation/gate.html", &model);
    Err(respond(&cx, headers, which, status, body))
}

fn respond(
    cx: &Context,
    headers: &HeaderMap,
    which: Which,
    status: StatusCode,
    body: String,
) -> Response {
    pages::respond(cx, headers, status, |m| Page {
        title: m.get(&which.key("title")),
        returnto: Some(which.title().to_string()),
        body,
        ..Page::default()
    })
}

/// The form, with a fresh token.
async fn form(
    site: &Site,
    mut cx: Context,
    headers: &HeaderMap,
    incoming: &Incoming,
    which: Which,
    input: &Input,
    (above, conflict): (Above, Option<&str>),
) -> Response {
    let token = match site.client().token(incoming, "csrf").await {
        Ok(t) => t,
        Err(e) => return pages::api_failed(&cx, headers, &e),
    };
    // A page holding the viewer's token is theirs alone.
    cx.inputs.push(token.value.cache);
    let model = model(&cx.m, which, input, &token.value.value, above, conflict);
    let body = cx.draw("special/merge.html", &model);
    let r = respond(&cx, headers, which, StatusCode::OK, body);
    pages::with_cookies(r, &token.set_cookies)
}

/// `GET Special:MergeItems` and `Special:RedirectEntity`.
pub async fn serve(
    site: &Site,
    headers: &HeaderMap,
    peer: Peer,
    which: Which,
    params: &Params,
) -> Response {
    let incoming = pages::incoming(headers, peer);
    let mut input = Input::of(params);
    let cx = match start(site, headers, &incoming, which, &params.map, &input).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let mut above = Above::default();
    // Where the form came back from what it did. As in Wikibase, the address says so, and
    // one that someone else wrote says it of two entities that the page links to.
    let named = params.map.get("done");
    let done = Done::ALL
        .into_iter()
        .find(|d| named.is_some_and(|n| n == d.name()));
    let ids = [&input.to, &input.from].map(|id| Some((id.clone(), implied_type(id)?)));
    if let (Some(done), [Some(to), Some(from)]) = (done, ids) {
        above.notices.push(done.said(which, &cx.m, &input));
        above.entities = [to, from]
            .map(|(id, kind)| link_to(entity_href(&id, &kind), id))
            .into();
        // The next two are others.
        input = Input::default();
    }
    form(site, cx, headers, &incoming, which, &input, (above, None)).await
}

/// `POST Special:MergeItems` and `Special:RedirectEntity`.
pub async fn post(
    site: &Site,
    headers: &HeaderMap,
    peer: Peer,
    which: Which,
    query: &BTreeMap<String, String>,
    params: &Params,
) -> Response {
    let incoming = pages::incoming(headers, peer);
    let input = Input::of(params);
    let cx = match start(site, headers, &incoming, which, query, &input).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let token = params.map.get("token").map_or("", String::as_str);
    let client = site.client();
    let outcome = match which {
        Which::Merge => {
            let ask = MergeForm {
                from: &input.from,
                to: &input.to,
                ignore: &input.ignore,
                summary: &input.summary,
                link: params.map.contains_key("link"),
            };
            client.merge_items(&incoming, &ask, token).await
        }
        Which::Redirect => client
            .create_redirect(&incoming, &input.from, &input.to, &input.summary, token)
            .await
            .map(redirected),
    };
    let done = match outcome {
        Ok(MergeOutcome::Redirected) => Done::Redirected,
        Ok(MergeOutcome::Kept) => Done::Kept,
        Ok(MergeOutcome::Linked { held: false }) => Done::Linked,
        Ok(MergeOutcome::Linked { held: true }) => Done::Held,
        Ok(MergeOutcome::Refused {
            code,
            message,
            conflict,
        }) => {
            let above = refused(&cx, which, &input, &code, &message);
            let above = (above, conflict.as_deref());
            return form(site, cx, headers, &incoming, which, &input, above).await;
        }
        Err(e) => return pages::api_failed(&cx, headers, &e),
    };
    let of = Input {
        from: input.from,
        to: input.to,
        ..Input::default()
    };
    let href = format!(
        "/w/index.php?title={}&{}&done={}",
        title_url(which.title()),
        of.query(),
        done.name()
    );
    pages::see_other(&href, &[])
}

/// `wbcreateredirect`'s answer, as a merge's is told.
fn redirected(saved: Saved<serde_json::Value>) -> MergeOutcome {
    match saved {
        Saved::Ok(_) => MergeOutcome::Redirected,
        Saved::Refused(why) => {
            let first = why.into_iter().next().unwrap_or_default();
            MergeOutcome::Refused {
                code: first.code,
                message: first.message,
                conflict: None,
            }
        }
    }
}

/// What a refusal puts above the form.
fn refused(cx: &Context, which: Which, input: &Input, code: &str, message: &str) -> Above {
    let m = &cx.m;
    match code {
        "badtoken" => Above::refused(&m.get("ts-login-expired")),
        CROSS_NAMESPACE => {
            let link = cx.holds("ts-link");
            let key = if link { "cross" } else { "cross-denied" };
            let text = m.with(&which.key(key), &[&input.from, &input.to]);
            Above {
                notices: vec![Message::block(MessageKind::Warning, &text).model()],
                link,
                ..Above::default()
            }
        }
        _ => {
            let why = if message.is_empty() { code } else { message };
            Above::refused(&m.with(&which.key("refused"), &[why]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> Params {
        let pairs = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()));
        Params::new(pairs.collect())
    }

    // 21 §3.1: Wikibase's parameters and the form's own boxes fill one form.
    #[test]
    fn wikibase_addresses() {
        let input = Input::of(&params(&[
            ("fromid", " Q1 "),
            ("toid", "Q2"),
            ("ignoreconflicts", "sitelink|nonsense"),
            ("ignore-description", "1"),
        ]));
        assert_eq!((input.from.as_str(), input.to.as_str()), ("Q1", "Q2"));
        assert_eq!(input.ignore, ["description", "sitelink"]);
        let back = url::form_urlencoded::parse(input.query().as_bytes())
            .into_owned()
            .collect();
        assert_eq!(Input::of(&Params::new(back)), input);
    }

    #[test]
    fn a_conflict_is_offered_once_it_has_come_up() {
        let m = Messages::for_language("en");
        let input = Input {
            ignore: vec!["sitelink".into()],
            ..Input::default()
        };
        let boxes = |which, conflict| {
            let page = model(&m, which, &input, "t", Above::default(), conflict);
            let ids = page.options.into_iter().map(|o| match o.control {
                ControlModel::Checkbox { name, checked, .. } => (name, checked),
                other => panic!("{other:?}"),
            });
            ids.collect::<Vec<_>>()
        };
        assert_eq!(
            boxes(Which::Merge, Some("description")),
            [
                ("ignore-description".to_string(), false),
                ("ignore-sitelink".to_string(), true)
            ]
        );
        assert!(boxes(Which::Redirect, None).is_empty());
    }
}
