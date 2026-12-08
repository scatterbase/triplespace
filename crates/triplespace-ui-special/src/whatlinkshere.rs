//! `Special:WhatLinksHere` (0010 §12; 0008 §10; 19 §1.3): the pages that link to a title,
//! from `list=backlinks`, which reads the links projection. It is the **Links here** tab
//! of every document page and entity page.
//!
//! - The title is the subpage (`Special:WhatLinksHere/Project:Home`) or `target=`, as
//!   MediaWiki reads it; with neither, the page asks for one.
//! - Pages are listed in page-ID order, as MediaWiki lists them, 50 to a page; a redirect
//!   is marked. **Next 50** continues from where the list stopped (`from=`, the API's
//!   `blcontinue`).
//! - A free title lists its wanted links: the pages whose text links to it.
//! - **An entity's title also lists the entities that refer to it** (19 §1.3; 03 §4.3),
//!   from `GET /entity/{id}/referrers` (0012 A100), beside the pages that link to it:
//!   each by its label in the reader's language chain, fetched for the page at once,
//!   with where it refers (in a statement, a qualifier, a reference). The entities page
//!   on their own, 50 at a time (`efrom=`), so **Next 50** of either list leaves the
//!   other at its start.
//!
//! Not yet: the `namespace`, `hidelinks`, `hideredirs` and `hidetrans` filters, and the
//! links to each redirect to the title, indented under it.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Serialize;
use triplespace_client::ClientError;

use triplespace_ui_kit::Site;
use triplespace_ui_kit::choice::Choice;
use triplespace_ui_kit::codex::{Action, Button, Weight};
use triplespace_ui_kit::controls::AskForm;
use triplespace_ui_kit::controls::FormItem;
use triplespace_ui_kit::features::Feature;
use triplespace_ui_kit::frame::{Page, title_url};
use triplespace_ui_kit::i18n::Messages;
use triplespace_ui_kit::pages::{self, Params, Peer};
use triplespace_ui_pages::entity::is_entity_title;

/// Linking pages to a page of the list, and referring entities to a page of theirs.
const LIMIT: u32 = 50;

/// One linking page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Linking {
    /// The page, linked.
    pub page: Choice,
    /// "(redirect page)", where it is one.
    pub redirect: Option<String>,
}

/// `Special:WhatLinksHere`, as Plain's `special/whatlinkshere.html` draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WhatLinksHerePage {
    /// The form asking for a title.
    pub form: AskForm,
    /// "The following pages link to", before the title.
    pub intro: Option<String>,
    /// The title, linked.
    pub target: Option<Choice>,
    /// The linking pages.
    pub pages: Vec<Linking>,
    /// Said where none link to it.
    pub empty: Option<String>,
    /// **Next 50**.
    pub next: Option<Choice>,
    /// "The following entities refer to", before the title, where any do.
    pub entities_intro: Option<String>,
    /// The referring entities.
    pub entities: Vec<Referring>,
    /// **Next 50** of the referring entities.
    pub entities_next: Option<Choice>,
}

/// One referring entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Referring {
    /// The entity, linked, by its label and ID.
    pub entity: Choice,
    /// Where it refers: "(in a statement, in a qualifier)".
    pub roles: Option<String>,
}

/// The referring entities of a page of the list, and the labels to name them by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Referred {
    /// The page of referrers.
    pub page: triplespace_client::Referrers,
    /// Each referrer's label, by ID.
    pub labels: BTreeMap<String, String>,
}

/// The title asked about: the subpage, or `target=`.
fn target_of(title: &str, params: &Params) -> Option<String> {
    title
        .strip_prefix("Special:")
        .and_then(|t| t.split_once('/'))
        .map(|(_, rest)| rest.to_string())
        .or_else(|| params.map.get("target").cloned())
        .map(|t| t.replace('_', " ").trim().to_string())
        .filter(|t| !t.is_empty())
}

fn form(m: &Messages, target: &str) -> AskForm {
    AskForm {
        class: "ts-whatlinkshere__ask".into(),
        title: "Special:WhatLinksHere".into(),
        item: FormItem::text(m.get("ts-whatlinkshere-target"), "target", target),
        button: Button {
            label: &m.get("ts-whatlinkshere-go"),
            kind: "submit",
            action: Action::Progressive,
            weight: Weight::Normal,
        }
        .model(),
    }
}

/// Where a referrer refers, as the page says it: "(in a statement, in a reference)".
fn roles_text(m: &Messages, roles: &[String]) -> Option<String> {
    let named: Vec<String> = roles
        .iter()
        .filter(|r| matches!(r.as_str(), "mainsnak" | "qualifier" | "reference"))
        .map(|r| m.get(&format!("ts-whatlinkshere-role-{r}")))
        .collect();
    (!named.is_empty()).then(|| m.with("ts-whatlinkshere-roles", &[&named.join(", ")]))
}

fn page_model(
    m: &Messages,
    target: Option<&str>,
    found: Option<&triplespace_client::Backlinks>,
    referred: Option<&Referred>,
) -> WhatLinksHerePage {
    let mut page = WhatLinksHerePage {
        form: form(m, target.unwrap_or_default()),
        intro: None,
        target: None,
        pages: Vec::new(),
        empty: None,
        next: None,
        entities_intro: None,
        entities: Vec::new(),
        entities_next: None,
    };
    let (Some(target), Some(found)) = (target, found) else {
        return page;
    };
    let link = |t: &str| Choice {
        href: format!("/wiki/{}", title_url(t)),
        label: t.to_string(),
        current: false,
    };
    let referred = referred.filter(|r| !r.page.referrers.is_empty());
    if found.pages.is_empty() && referred.is_none() {
        page.empty = Some(m.with("ts-whatlinkshere-none", &[target]));
        return page;
    }
    page.target = Some(link(target));
    if let Some(r) = referred {
        page.entities_intro = Some(m.get("ts-whatlinkshere-entities-intro"));
        page.entities = r
            .page
            .referrers
            .iter()
            .map(|e| Referring {
                entity: Choice {
                    href: format!("/wiki/{}", title_url(&e.title)),
                    label: r.labels.get(&e.id).map_or_else(
                        || e.id.clone(),
                        |l| m.with("ts-whatlinkshere-entity", &[l, &e.id]),
                    ),
                    current: false,
                },
                roles: roles_text(m, &e.roles),
            })
            .collect();
        page.entities_next = r.page.next.as_ref().map(|n| Choice {
            href: format!(
                "/w/index.php?title=Special:WhatLinksHere/{}&efrom={}",
                title_url(target),
                url::form_urlencoded::byte_serialize(n.as_bytes()).collect::<String>()
            ),
            label: m.with("ts-whatlinkshere-next", &[&LIMIT.to_string()]),
            current: false,
        });
    }
    if found.pages.is_empty() {
        return page;
    }
    page.intro = Some(m.get("ts-whatlinkshere-intro"));
    page.pages = found
        .pages
        .iter()
        .map(|(t, redirect)| Linking {
            page: Choice {
                href: format!("/w/index.php?title={}&redirect=no", title_url(t)),
                ..link(t)
            },
            redirect: redirect.then(|| m.get("ts-whatlinkshere-redirect")),
        })
        .collect();
    page.next = found.next.as_ref().map(|n| Choice {
        href: format!(
            "/w/index.php?title=Special:WhatLinksHere/{}&from={}",
            title_url(target),
            url::form_urlencoded::byte_serialize(n.as_bytes()).collect::<String>()
        ),
        label: m.with("ts-whatlinkshere-next", &[&LIMIT.to_string()]),
        current: false,
    });
    page
}

/// The entities that refer to the entity `title` names, and their labels; `None` where
/// the entity is not there for the reader or the API has no such route (a web tier in
/// front of an API that is not an instance's).
async fn referred(
    site: &Site,
    cx: &mut pages::Context,
    incoming: &triplespace_client::Incoming,
    title: &str,
    params: &Params,
) -> Result<Option<Referred>, ClientError> {
    let found = match site
        .client()
        .referrers(
            incoming,
            title,
            LIMIT,
            params.map.get("efrom").map(String::as_str),
        )
        .await
    {
        Ok(f) => f,
        Err(ClientError::Api { code, .. }) if code.starts_with("http-") => return Ok(None),
        Err(e) => return Err(e),
    };
    cx.inputs.push(found.cache);
    let Some(page) = found.value else {
        return Ok(None);
    };
    let ids: Vec<String> = page.referrers.iter().map(|r| r.id.clone()).collect();
    let mut labels = BTreeMap::new();
    if !ids.is_empty() {
        let f = site
            .client()
            .labels(incoming, &ids, &cx.m.term_chain())
            .await?;
        cx.inputs.push(f.cache);
        labels = f.value.into_iter().map(|(k, l)| (k, l.value)).collect();
    }
    Ok(Some(Referred { page, labels }))
}

/// `GET Special:WhatLinksHere[/{title}]`.
pub async fn serve(
    site: &Site,
    headers: &HeaderMap,
    peer: Peer,
    title: &str,
    params: &Params,
) -> Response {
    let incoming = pages::incoming(headers, peer);
    let mut cx = match pages::context(site, &incoming, &params.map).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    if !cx.features.has(Feature::Pages) {
        return pages::no_page(&cx, headers, "Special:WhatLinksHere".into());
    }
    let target = target_of(title, params);
    let found = match &target {
        Some(t) => match site
            .client()
            .backlinks(
                &incoming,
                t,
                LIMIT,
                params.map.get("from").map(String::as_str),
            )
            .await
        {
            Ok(f) => {
                cx.inputs.push(f.cache);
                Some(f.value)
            }
            Err(ClientError::Api { code, .. }) if code == "invalidtitle" => None,
            Err(e) => return pages::api_failed(&cx, headers, &e),
        },
        None => None,
    };
    let referred = match target.as_deref().filter(|t| is_entity_title(t)) {
        Some(t) if found.is_some() => match referred(site, &mut cx, &incoming, t, params).await {
            Ok(r) => r,
            Err(e) => return pages::api_failed(&cx, headers, &e),
        },
        _ => None,
    };
    let body = cx.draw(
        "special/whatlinkshere.html",
        page_model(&cx.m, target.as_deref(), found.as_ref(), referred.as_ref()),
    );
    pages::respond(&cx, headers, StatusCode::OK, |m| Page {
        title: target.as_deref().map_or_else(
            || m.get("ts-whatlinkshere-title"),
            |t| m.with("ts-whatlinkshere-title-of", &[t]),
        ),
        returnto: Some(target.as_deref().map_or_else(
            || "Special:WhatLinksHere".to_string(),
            |t| format!("Special:WhatLinksHere/{t}"),
        )),
        body,
        ..Page::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0010 §12: the subpage names the title, as `target=` does.
    #[test]
    fn the_title_is_the_subpage_or_the_target() {
        let p = Params::new(vec![("target".into(), "Project:Home".into())]);
        assert_eq!(
            target_of("Special:WhatLinksHere/Item:Q5", &p).as_deref(),
            Some("Item:Q5")
        );
        assert_eq!(
            target_of("Special:WhatLinksHere", &p).as_deref(),
            Some("Project:Home")
        );
        assert_eq!(target_of("Special:WhatLinksHere", &Params::default()), None);
    }

    #[test]
    fn linking_pages_are_listed_with_their_redirects_marked() {
        let m = Messages::for_language("en");
        let found = triplespace_client::Backlinks {
            pages: vec![("Project:Index".into(), false), ("Home".into(), true)],
            next: Some("4:Home|12".into()),
        };
        let p = page_model(&m, Some("Project:Home"), Some(&found), None);
        assert_eq!(p.pages.len(), 2);
        assert!(p.pages[0].redirect.is_none() && p.pages[1].redirect.is_some());
        assert!(p.next.unwrap().href.ends_with("&from=4%3AHome%7C12"));
        let none = page_model(
            &m,
            Some("Project:Home"),
            Some(&triplespace_client::Backlinks::default()),
            None,
        );
        assert!(none.empty.is_some() && none.pages.is_empty());
    }

    // 19 §1.3; 0012 A100: an entity's title lists the entities that refer to it, by label,
    // with their roles, and pages them on their own.
    #[test]
    fn an_entity_lists_its_referrers_beside_its_linking_pages() {
        let m = Messages::for_language("en");
        let one = |id: &str, title: &str, roles: &[&str]| triplespace_client::Referrer {
            id: id.into(),
            title: title.into(),
            entity_type: "item".into(),
            roles: roles.iter().map(|r| (*r).to_string()).collect(),
        };
        let referred = Referred {
            page: triplespace_client::Referrers {
                referrers: vec![
                    one("Q42", "Item:Q42", &["mainsnak", "reference"]),
                    one("Q7", "Item:Q7", &[]),
                ],
                next: Some("Q7".into()),
            },
            labels: BTreeMap::from([("Q42".to_string(), "Douglas Adams".to_string())]),
        };
        let none = triplespace_client::Backlinks::default();
        let p = page_model(&m, Some("Item:Q5"), Some(&none), Some(&referred));
        assert!(p.empty.is_none() && p.pages.is_empty() && p.intro.is_none());
        assert_eq!(p.target.unwrap().href, "/wiki/Item:Q5");
        assert!(p.entities_intro.is_some());
        assert_eq!(p.entities[0].entity.href, "/wiki/Item:Q42");
        assert_eq!(p.entities[0].entity.label, "Douglas Adams (Q42)");
        assert_eq!(
            p.entities[0].roles.as_deref(),
            Some("(in a statement, in a reference)")
        );
        assert_eq!(p.entities[1].entity.label, "Q7");
        assert!(p.entities[1].roles.is_none());
        assert!(
            p.entities_next
                .unwrap()
                .href
                .ends_with("Special:WhatLinksHere/Item:Q5&efrom=Q7")
        );
        // Neither list has anything: the one message.
        let empty = Referred::default();
        let p = page_model(&m, Some("Item:Q5"), Some(&none), Some(&empty));
        assert!(p.empty.is_some() && p.entities.is_empty());
    }
}
