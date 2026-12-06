//! Talk pages and threads (0019 §8; 19 §6.1; 14 §1–§4): what a reader sees at
//! `Item talk:Q42` and at `Thread:2026-10-22/Why is P31 wrong here`, and the two forms a
//! reader posts from them.
//!
//! The look is a talk page's, as DiscussionTools draws one: each thread a heading with a
//! rule beneath it, posts indented by depth, each ending in its author's signature line
//! with the time as its permalink. What tells the reader this is not a wikitext page is the
//! frame: there is no Edit tab, posts have their own Reply, a status shows as a chip beside
//! the subject once a post has set one, and a thread's header names where it lives.
//!
//! - **A talk page** lists its threads pinned first, then in the order they were attached
//!   to it, newest last; `?sort=activity` orders them by their latest post instead. A
//!   closed thread is collapsed behind a summary line, readable without JavaScript
//!   (`<details>`). **Add topic** (`?action=addtopic`) opens the new-thread form.
//! - **A thread page** shows the whole tree, with ranges a post collapsed (hatting) in a
//!   `<details>` at the place of their first post, its home and listings, its status, and
//!   the reply form, with a **Status** menu: a status is set by posting (14 §2.1).
//! - **Posting** goes to the thread API with the viewer's CSRF token. The form says which
//!   markup the wiki's posts use (`thread.markup`); a trailing signature is removed by the
//!   API without comment (14 §1.6).
//!
//! - **History** (`?action=history`) is the talk page's composite history, or the thread's
//!   own, each row saying what it did ("replied", "listed the thread here").
//!
//! - **Actions** (`?action=thread&op=…`; [`actions`]): rename, move, list on another page,
//!   remove a listing, pin and unpin, close and reopen, each from a form with a confirm
//!   button, offered in the thread page's overflow menu; **Pin here** and **Unpin here** on
//!   each thread of a talk page.
//!
//! Not yet: the Page data tab, starting a thread on a user talk page, boards, foreign
//! threads.

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use scatter_titles::Namespaces;
use serde::Serialize;
use triplespace_client::{
    CacheInfo, ClientError, Incoming, Lookup, NewThreadOn, PageInfo, PostForm, PostView, SiteInfo,
    ThreadView, Written,
};

use triplespace_ui_kit::Site;
use triplespace_ui_kit::changelist::{clock, date};
use triplespace_ui_kit::choice::Choice;
use triplespace_ui_kit::codex::{
    Action as ButtonAction, Button, ButtonModel, Message, MessageKind, MessageModel, Weight,
};
use triplespace_ui_kit::frame::{Page, Tab, title_url};
use triplespace_ui_kit::i18n::Messages;
use triplespace_ui_kit::pages::{self, Context, Params};
use triplespace_ui_kit::titles;

pub mod actions;

/// The deepest a post is indented where the instance sets no `thread.max_depth`; a deeper one
/// is shown at this depth with a "replying to" line.
const MAX_DEPTH: usize = 6;

/// The statuses the Status menu offers where the API reports none: the shipped defaults
/// (`thread-statuses.toml`), less `archived`, which imports write.
const STATUSES: &[&str] = &[
    "open",
    "in-progress",
    "blocked",
    "resolved",
    "closed",
    "wontfix",
    "declined",
    "stale",
];

/// The depth to which a thread indents its posts here (`thread.max_depth`; 0019 A38).
fn max_depth(site: &SiteInfo) -> usize {
    site.thread_max_depth.unwrap_or(MAX_DEPTH)
}

/// The statuses the Status menu offers, in order: what the API reports, less the retired
/// ones and `archived`, which only an import sets (14 §2.1; 0019 A38).
fn offered_statuses(site: &SiteInfo) -> Vec<String> {
    if site.thread_statuses.is_empty() {
        return STATUSES.iter().map(ToString::to_string).collect();
    }
    site.thread_statuses
        .iter()
        .filter(|s| !s.retired && s.name != "archived")
        .map(|s| s.name.clone())
        .collect()
}

/// Whether a status closes a thread, by the API's word, or the shipped defaults'.
fn closes(site: &SiteInfo, status: &str) -> bool {
    match site.thread_statuses.iter().find(|s| s.name == status) {
        Some(s) => s.closed,
        None => !matches!(status, "open" | "in-progress" | "blocked"),
    }
}

/// What a title in a discussion namespace is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A talk page: the threads attached to a subject.
    Talk,
    /// A thread.
    Thread,
}

/// What a namespace's pages are, from the namespace registry's default model.
#[must_use]
pub fn kind_of(ns: i64) -> Option<Kind> {
    let ns = i32::try_from(ns).ok()?;
    let Some(n) = Namespaces::embedded().get(ns) else {
        // A talk namespace of the wiki's own (10 §1.3 rules 2 and 4): the odd number after
        // its subject's.
        return scatter_titles::subject_number(ns).map(|_| Kind::Talk);
    };
    match n.default_model.as_deref() {
        Some("triplespace-talk") => Some(Kind::Talk),
        Some("triplespace-thread") => Some(Kind::Thread),
        _ => None,
    }
}

/// The namespace a title's prefix names, by number, as this wiki names its namespaces:
/// one of its own (by its canonical name or an alias, 10 §1.3 rule 4), a registry
/// namespace under the wiki's name for it or an alias (`namespace_names`; 0008 A55), or
/// the registry's canonical or local name. `None` where the prefix names none, or there
/// is no prefix.
fn prefix_number(title: &str, site: &SiteInfo) -> Option<(i32, String)> {
    let (prefix, rest) = title.split_once(':')?;
    let p = prefix.replace('_', " ");
    let p = p.trim();
    let named = |name: &str, aliases: &[String]| {
        name.eq_ignore_ascii_case(p) || aliases.iter().any(|a| a.eq_ignore_ascii_case(p))
    };
    let id = site
        .own_namespaces
        .iter()
        .find(|n| named(&n.canonical, &n.aliases))
        .map(|n| n.id)
        .or_else(|| {
            site.namespace_names
                .iter()
                .find(|n| named(&n.name, &n.aliases))
                .map(|n| n.id)
        })
        .or_else(|| titles::namespace_named(p).map(|n| n.id))?;
    Some((id, rest.to_string()))
}

/// Whether a title may name a talk page or thread, by its prefix alone: one that names a
/// talk namespace or `Thread:`, whatever the namespace is called on this wiki (0008 A55),
/// or, for a name the site was not told of, one that ends in ` talk`. Only these titles
/// cost the extra lookup that decides.
#[must_use]
pub fn may_be_discussion(title: &str, site: &SiteInfo) -> bool {
    if let Some((id, _)) = prefix_number(title, site) {
        return kind_of(i64::from(id)).is_some();
    }
    let Some((prefix, _)) = title.split_once(':') else {
        return false;
    };
    let p = prefix.trim().replace('_', " ").to_lowercase();
    p.ends_with(" talk")
}

/// The subject of a talk title: `Item talk:Q42` → `Item:Q42`, `Talk:Foo` → `Foo`, and in a
/// talk namespace of the wiki's own, whatever its name, the title in the subject namespace
/// numbered before it, under its canonical name, which every wiki reads (`Diskussion:Foo`
/// → `Foo`, `Benutzer Diskussion:A` → `User:A`). A prefix the site does not know is read
/// by its ` talk` ending.
#[must_use]
pub fn subject_of(talk: &str, site: &SiteInfo) -> Option<String> {
    if let Some((id, rest)) = prefix_number(talk, site) {
        let subject = scatter_titles::subject_number(id)?;
        let name = match site.own_namespaces.iter().find(|n| n.id == subject) {
            Some(n) => n.canonical.clone(),
            None => Namespaces::embedded().get(subject)?.canonical.clone(),
        };
        return Some(if name.is_empty() {
            rest
        } else {
            format!("{name}:{rest}")
        });
    }
    let (prefix, rest) = talk.split_once(':')?;
    let p = prefix.replace('_', " ");
    let lower = p.to_lowercase();
    let cut = lower.strip_suffix(" talk")?.len();
    Some(format!("{}:{rest}", &p[..cut]))
}

fn thread_href(title: &str) -> String {
    format!("/wiki/Thread:{}", title_url(title))
}

/// The signature line's time: `14:02, 24 October 2026 (UTC)`.
fn sig_time(m: &Messages, iso: &str) -> String {
    format!("{}, {} (UTC)", clock(iso), date(m, iso))
}

fn status_label(m: &Messages, status: &str) -> String {
    let key = format!("ts-thread-status-{status}");
    if m.has(&key) {
        m.get(&key)
    } else {
        status.to_string()
    }
}

// ---------------------------------------------------------------------------------------
// The view models (19 §5.10): what the skin's `discussion/*.html` templates draw.
// ---------------------------------------------------------------------------------------

/// The status chip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusChip {
    /// `closed` or `open`.
    pub state: &'static str,
    /// The status, as the API names it.
    pub status: String,
    /// The status, as the reader's language says it.
    pub label: String,
}

/// A post's author, linked, with their talk page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Author {
    /// The user page.
    pub user: Choice,
    /// The talk page.
    pub talk: Choice,
}

/// A post's signature line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Signature {
    /// The author; `None` where hidden.
    pub author: Option<Author>,
    /// What the line says of a hidden author.
    pub hidden: String,
    /// "signed as X", on an imported post whose signature named someone else (13 §5.13).
    pub signed_as: Option<String>,
    /// The time, which is the post's permalink on its thread page: an imported post's
    /// original time.
    pub time: Option<Choice>,
    /// "edited by X", where anyone but the author edited the post (19 §6.1).
    pub edited: Option<String>,
}

/// A status a post set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Event {
    /// "X set the status".
    pub text: String,
    /// The chip.
    pub chip: StatusChip,
}

/// One post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostModel {
    /// The post ID.
    pub id: u64,
    /// An imported post's DiscussionTools ID, an anchor that links made to the comment
    /// or heading elsewhere land on (0090 §9).
    pub anchor: Option<String>,
    /// Its legacy ID, where different: a second anchor, for older links (0090 A12).
    pub legacy_anchor: Option<String>,
    /// Whether it is a heading post, drawn as its heading alone (0090 §3).
    pub heading: bool,
    /// The depth shown, at most `MAX_DEPTH` (6).
    pub depth: usize,
    /// "Replying to X", for a post deeper than the depth shown.
    pub replying_to: Option<String>,
    /// The text, HTML: the API's rendering of the post; `None` where hidden.
    pub post_html: Option<String>,
    /// What the post says of hidden text.
    pub hidden: String,
    /// A status the post set.
    pub event: Option<Event>,
    /// The signature line.
    pub signature: Signature,
    /// **Reply**.
    pub reply: Option<Choice>,
    /// Said of a post whose text the viewer reads though it is hidden from others.
    pub hidden_note: Option<String>,
    /// **Change visibility**, for a holder of `deleterevision` (0023 A20).
    pub visibility: Option<Choice>,
}

/// The posts of a thread in tree order, flattened: a post, or the opening or closing of
/// a hat, the `<details>` that holds a collapsed range at the place of its first post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[allow(clippy::large_enum_variant)]
pub enum PostItem {
    /// A hat opens: the collapsing post's text is its summary.
    HatOpen {
        /// The depth shown.
        depth: usize,
        /// The collapsing post's text, HTML.
        post_html: String,
        /// "collapsed by X".
        by: String,
    },
    /// A post.
    Post {
        /// The post.
        post: PostModel,
    },
    /// A hat closes.
    HatClose,
}

/// The text area of a form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextArea {
    /// The `id`.
    pub id: String,
    /// The `name`.
    pub name: String,
    /// The label.
    pub label: String,
    /// The value, with the leading newline the textarea's parser eats.
    pub value: String,
    /// The rows.
    pub rows: u8,
}

/// One status the reply form offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusOption {
    /// The value.
    pub value: String,
    /// The label.
    pub label: String,
    /// Whether it is selected.
    pub selected: bool,
}

/// The reply form of a thread page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyForm {
    /// Where it posts.
    pub action: String,
    /// The CSRF token.
    pub token: String,
    /// The post replied to.
    pub reply_to: Option<u64>,
    /// The text.
    pub text: TextArea,
    /// The status menu's label.
    pub status_label: String,
    /// The menu's first entry: no change.
    pub no_change: String,
    /// The statuses.
    pub statuses: Vec<StatusOption>,
    /// The markup line.
    pub markup: String,
    /// **Reply**.
    pub submit: ButtonModel,
}

/// The new-thread form of a talk page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicForm {
    /// Where it posts.
    pub action: String,
    /// The CSRF token.
    pub token: String,
    /// The subject field's label.
    pub subject_label: String,
    /// The subject.
    pub subject: String,
    /// The text.
    pub text: TextArea,
    /// The markup line.
    pub markup: String,
    /// **Cancel**.
    pub cancel: Choice,
    /// **Add topic**.
    pub submit: ButtonModel,
}

/// Where else a listed thread lives: "started on X", or "also on A, B".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Elsewhere {
    /// The label.
    pub label: String,
    /// The pages.
    pub pages: Vec<Choice>,
}

/// One thread on a talk page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedThread {
    /// The thread ID.
    pub id: u64,
    /// The pin's label, where the thread is pinned here.
    pub pinned: Option<String>,
    /// The subject, linked to the thread page.
    pub subject: Choice,
    /// The status chip, once a post has set one.
    pub chip: Option<StatusChip>,
    /// "Latest comment … · n comments · n people in discussion".
    pub meta: String,
    /// Where else it lives.
    pub elsewhere: Option<Elsewhere>,
    /// The summary of a closed thread, which collapses its posts.
    pub closed: Option<String>,
    /// The posts.
    pub posts: Vec<PostItem>,
    /// **Pin here** or **Unpin here**, for a viewer who may.
    pub pin: Option<Choice>,
}

/// A talk page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TalkPage {
    /// "n threads, n pinned".
    pub summary: String,
    /// **Add topic**.
    pub add: Option<Choice>,
    /// What the API refused.
    pub notice: Option<MessageModel>,
    /// The new-thread form.
    pub form: Option<TopicForm>,
    /// The login line, for a viewer who is not signed in.
    pub login: Option<Choice>,
    /// What the page says when it has no threads.
    pub empty: Option<MessageModel>,
    /// The threads.
    pub threads: Vec<ListedThread>,
}

/// A thread page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadPage {
    /// The home: its label and the page.
    pub home: Option<(String, Choice)>,
    /// Also on: its label and the pages.
    pub also: Option<(String, Vec<Choice>)>,
    /// The status chip.
    pub chip: StatusChip,
    /// "Latest comment … · n comments · n people in discussion".
    pub meta: String,
    /// The posts.
    pub posts: Vec<PostItem>,
    /// What the API refused.
    pub notice: Option<MessageModel>,
    /// The reply form.
    pub form: Option<ReplyForm>,
    /// The login line, for a viewer who is not signed in.
    pub login: Option<Choice>,
}

fn choice(href: String, label: String) -> Choice {
    Choice {
        href,
        label,
        current: false,
    }
}

fn page_link(title: &str) -> Choice {
    choice(format!("/wiki/{}", title_url(title)), title.to_string())
}

fn message_model(kind: MessageKind, text: &str) -> MessageModel {
    Message::block(kind, text).model()
}

/// The status chip.
fn chip_model(m: &Messages, status: &str, closed: bool) -> StatusChip {
    StatusChip {
        state: if closed { "closed" } else { "open" },
        status: status.to_string(),
        label: status_label(m, status),
    }
}

/// A post's signature line: the author and their talk page, and the time, which is the
/// post's permalink on its thread page.
fn signature_model(m: &Messages, p: &PostView, thread_title: &str) -> Signature {
    Signature {
        author: p.author.as_ref().map(|a| Author {
            user: choice(format!("/wiki/User:{}", title_url(a)), a.clone()),
            talk: choice(
                format!("/wiki/User_talk:{}", title_url(a)),
                m.get("ts-thread-talk"),
            ),
        }),
        hidden: m.get("ts-thread-user-hidden"),
        signed_as: p
            .signed_as
            .as_ref()
            // An author an import named `source>Name` (07 §1.4) is the Name that signed.
            .filter(|s| {
                p.author
                    .as_deref()
                    .map(|a| a.split_once('>').map_or(a, |(_, name)| name))
                    != Some(s.as_str())
            })
            .map(|s| m.with("ts-thread-signed-as", &[s])),
        time: p.original.as_deref().or(p.published.as_deref()).map(|t| {
            choice(
                format!("{}#post-{}", thread_href(thread_title), p.id),
                sig_time(m, t),
            )
        }),
        edited: edited_note(m, &p.editors, p.updated.as_deref()),
    }
}

/// The "edited by" note (19 §6.1): the others who edited a post, named, a hidden one as
/// the signature names a hidden author, and when the post was last edited (0019 A36). A
/// post is speech, so the note is always shown.
fn edited_note(m: &Messages, editors: &[Option<String>], updated: Option<&str>) -> Option<String> {
    if editors.is_empty() {
        return None;
    }
    let names: Vec<String> = editors
        .iter()
        .map(|e| e.clone().unwrap_or_else(|| m.get("ts-thread-user-hidden")))
        .collect();
    let names = names.join(", ");
    Some(match updated {
        Some(when) => m.with("ts-thread-edited-by-at", &[&names, &sig_time(m, when)]),
        None => m.with("ts-thread-edited-by", &[&names]),
    })
}

/// One post: its text, its status line, its signature, and Reply.
fn post_model(
    site: &SiteInfo,
    m: &Messages,
    p: &PostView,
    thread: &ThreadView,
    parent_name: Option<&str>,
    reply_href: Option<String>,
) -> PostModel {
    PostModel {
        id: p.id,
        anchor: p.dt_id.clone(),
        legacy_anchor: p
            .dt_legacy_id
            .clone()
            .filter(|l| p.dt_id.as_ref() != Some(l)),
        heading: p.heading.is_some(),
        depth: p.depth.min(max_depth(site)),
        replying_to: (p.depth > max_depth(site))
            .then_some(parent_name)
            .flatten()
            .map(|name| m.with("ts-thread-replying-to", &[name])),
        post_html: p.html.clone(),
        hidden: m.get("ts-thread-text-hidden"),
        event: p.status.as_ref().map(|st| {
            let closed = closes(site, st);
            Event {
                text: m.with(
                    "ts-thread-set-status",
                    &[p.author.as_deref().unwrap_or("?")],
                ),
                chip: chip_model(m, st, closed),
            }
        }),
        signature: signature_model(m, p, &thread.title),
        reply: reply_href.map(|href| choice(href, m.get("ts-thread-reply"))),
        hidden_note: None,
        visibility: None,
    }
}

/// Adds what a holder of `deleterevision` is offered on a thread's own page (0023 A20):
/// on each post **Change visibility**, which leads to `Special:RevisionDelete` for the
/// post's revision, and on a post whose text is hidden from others, a note that says so,
/// since such a viewer reads it as any other. Anyone else gets the posts as they are.
fn moderated(cx: &Context, t: &ThreadView, mut items: Vec<PostItem>) -> Vec<PostItem> {
    if !(cx.holds("deleterevision")
        && cx
            .features
            .has(triplespace_ui_kit::features::Feature::RevisionDelete))
    {
        return items;
    }
    let target = format!("Thread:{}", t.title);
    for item in &mut items {
        let PostItem::Post { post } = item else {
            continue;
        };
        post.visibility = Some(choice(
            format!(
                "/wiki/Special:RevisionDelete?type=revision&ids={}&target={}",
                post.id,
                title_url(&target)
            ),
            cx.m.get("ts-thread-visibility"),
        ));
        let hidden = t.posts.iter().any(|p| p.id == post.id && p.texthidden);
        if hidden && post.post_html.is_some() {
            post.hidden_note = Some(cx.m.get("ts-thread-text-hidden-shown"));
        }
    }
    items
}

/// The posts of a thread in tree order, with each standing collapse drawn as a
/// `<details>` at the place of its first post, under the collapsing post's text.
/// `reply` makes a post's Reply link.
fn posts_model(
    site: &SiteInfo,
    m: &Messages,
    t: &ThreadView,
    reply: &dyn Fn(&PostView) -> Option<String>,
) -> Vec<PostItem> {
    let by_id: std::collections::HashMap<u64, &PostView> =
        t.posts.iter().map(|p| (p.id, p)).collect();
    // The posts that collapse a standing range: shown at the place of the range's first.
    let mut at_first: std::collections::HashMap<u64, &PostView> = std::collections::HashMap::new();
    for p in &t.posts {
        if let Some((first, _)) = p.collapse
            && by_id.get(&first).is_some_and(|f| f.collapsed)
        {
            at_first.insert(first, p);
        }
    }
    let collapsers: std::collections::HashSet<u64> = at_first.values().map(|p| p.id).collect();
    let mut items = Vec::new();
    let mut open_until: Vec<u64> = Vec::new();
    for p in &t.posts {
        if collapsers.contains(&p.id) {
            continue;
        }
        if let Some(c) = at_first.get(&p.id) {
            items.push(PostItem::HatOpen {
                depth: p.depth.min(max_depth(site)),
                post_html: c.html.clone().unwrap_or_default(),
                by: m.with(
                    "ts-thread-collapsed-by",
                    &[c.author.as_deref().unwrap_or("?")],
                ),
            });
            open_until.push(c.collapse.map_or(p.id, |(_, last)| last));
        }
        let parent = p
            .in_reply_to
            .and_then(|r| by_id.get(&r))
            .and_then(|q| q.author.as_deref());
        items.push(PostItem::Post {
            post: post_model(site, m, p, t, parent, reply(p)),
        });
        while open_until.last() == Some(&p.id) {
            open_until.pop();
            items.push(PostItem::HatClose);
        }
    }
    for _ in open_until {
        items.push(PostItem::HatClose);
    }
    items
}

/// "Latest comment … · n comments · n people in discussion".
fn meta(m: &Messages, t: &ThreadView) -> String {
    let latest = t
        .posts
        .iter()
        .filter_map(|p| p.published.as_deref())
        .max()
        .unwrap_or_default();
    let mut people: Vec<&str> = t.posts.iter().filter_map(|p| p.author.as_deref()).collect();
    people.sort_unstable();
    people.dedup();
    let n = t.posts.len().to_string();
    let k = people.len().to_string();
    m.with("ts-thread-meta", &[&sig_time(m, latest), &n, &k])
}

/// Whether any post has set a status: until one has, a thread reads as an ordinary
/// section and shows no chip.
fn status_set(t: &ThreadView) -> bool {
    t.posts.iter().any(|p| p.status.is_some())
}

/// The markup line under a text area.
fn markup_line(m: &Messages, markup: &str) -> String {
    m.get(if markup == "wikitext" {
        "ts-thread-markup-wikitext"
    } else {
        "ts-thread-markup-markdown"
    })
}

fn text_area(id: &str, name: &str, label: &str, value: &str, rows: u8) -> TextArea {
    TextArea {
        id: id.to_string(),
        name: name.to_string(),
        label: label.to_string(),
        value: format!("\n{value}"),
        rows,
    }
}

fn submit(label: &str) -> ButtonModel {
    Button {
        label,
        kind: "submit",
        action: ButtonAction::Progressive,
        weight: Weight::Primary,
    }
    .model()
}

/// The reply form of a thread page.
#[allow(clippy::too_many_arguments)]
fn reply_form(
    site: &SiteInfo,
    m: &Messages,
    t: &ThreadView,
    markup: &str,
    token: &str,
    reply_to: Option<&PostView>,
    text: &str,
    status: &str,
) -> ReplyForm {
    let label = match reply_to {
        Some(p) => m.with("ts-thread-reply-to", &[p.author.as_deref().unwrap_or("?")]),
        None => m.get("ts-thread-reply-thread"),
    };
    ReplyForm {
        action: format!(
            "/w/index.php?title=Thread:{}&action=reply",
            title_url(&t.title)
        ),
        token: token.to_string(),
        reply_to: reply_to.map(|p| p.id),
        text: text_area("ts-reply-text", "wpTextbox1", &label, text, 5),
        status_label: m.get("ts-thread-status"),
        no_change: m.get("ts-thread-status-nochange"),
        statuses: offered_statuses(site)
            .into_iter()
            .map(|st| StatusOption {
                label: status_label(m, &st),
                selected: st == status,
                value: st,
            })
            .collect(),
        markup: markup_line(m, markup),
        submit: submit(&m.get("ts-thread-reply")),
    }
}

/// The new-thread form of a talk page.
fn topic_form(
    m: &Messages,
    talk: &str,
    markup: &str,
    token: &str,
    subject: &str,
    text: &str,
) -> TopicForm {
    TopicForm {
        action: format!("/w/index.php?title={}&action=addtopic", title_url(talk)),
        token: token.to_string(),
        subject_label: m.get("ts-thread-subject"),
        subject: subject.to_string(),
        text: text_area(
            "ts-topic-text",
            "wpTextbox1",
            &m.get("ts-thread-description"),
            text,
            6,
        ),
        markup: markup_line(m, markup),
        cancel: choice(
            format!("/wiki/{}", title_url(talk)),
            m.get("ts-thread-cancel"),
        ),
        submit: submit(&m.get("ts-talk-add-topic")),
    }
}

/// A fresh CSRF token, the page made the viewer's alone.
async fn token(
    site: &Site,
    cx: &mut Context,
    incoming: &Incoming,
) -> Result<(String, Vec<axum::http::HeaderValue>), ClientError> {
    let t = site.client().token(incoming, "csrf").await?;
    cx.inputs.push(t.value.cache);
    cx.inputs.push(CacheInfo::default());
    Ok((t.value.value, t.set_cookies))
}

fn login_line(cx: &Context, title: &str, key: &str) -> Option<Choice> {
    cx.features
        .has(triplespace_ui_kit::features::Feature::Login)
        .then(|| {
            choice(
                format!(
                    "/w/index.php?title=Special:UserLogin&returnto={}",
                    title_url(title)
                ),
                cx.m.get(key),
            )
        })
}

fn talk_tabs(m: &Messages, site: &SiteInfo, talk: &str, subject: &str) -> Vec<Tab> {
    talk_tabs_at(m, site, talk, subject, false)
}

fn talk_tabs_at(
    m: &Messages,
    site: &SiteInfo,
    talk: &str,
    subject: &str,
    history: bool,
) -> Vec<Tab> {
    let base = format!("/wiki/{}", title_url(talk));
    vec![
        Tab::new(
            m,
            &triplespace_ui_kit::titles::nstab_key(subject, &site.own_namespaces),
            "ts-tab-subject",
            format!("/wiki/{}", title_url(subject)),
        ),
        Tab::new(m, "talk", "ts-tab-discussion", base.clone()).current(!history),
        Tab::new(
            m,
            "history",
            "ts-tab-history",
            format!("{base}?action=history"),
        )
        .current(history),
    ]
}

fn thread_tabs(m: &Messages, title: &str) -> Vec<Tab> {
    thread_tabs_at(m, title, false)
}

fn thread_tabs_at(m: &Messages, title: &str, history: bool) -> Vec<Tab> {
    let base = thread_href(title);
    vec![
        Tab::new(m, "view", "ts-tab-thread", base.clone()).current(!history),
        Tab::new(
            m,
            "history",
            "ts-tab-history",
            format!("{base}?action=history"),
        )
        .current(history),
    ]
}

/// The History tab of a talk page or thread (16 §6.1): `GET /page/{id}/history`, which for
/// a talk page is composite (the rows of every thread attached to it, and the events of
/// threads leaving it), drawn as every history is, each row saying what it did to which
/// thread. A talk page no thread was ever attached to has no history yet.
async fn history(
    site: &Site,
    mut cx: Context,
    headers: &HeaderMap,
    incoming: &Incoming,
    info: Lookup<PageInfo>,
    kind: Kind,
    params: &Params,
) -> Response {
    let (prefixed, id) = match info {
        Lookup::Found(p) => (p.title, Some(p.page_id)),
        Lookup::Missing { title, .. } => (title, None),
        Lookup::Invalid => return pages::no_page(&cx, headers, String::new()),
    };
    if kind == Kind::Thread && id.is_none() {
        return pages::no_page(&cx, headers, prefixed);
    }
    let ask = crate::entity::history::Ask::of(&params.map);
    let query = ask.query(cx.m.lang());
    let page = match id {
        Some(id) => match site.client().page_history(incoming, id, &query).await {
            Ok(f) => {
                cx.inputs.push(f.cache);
                f.value.unwrap_or_default()
            }
            Err(e) => return pages::api_failed(&cx, headers, &e),
        },
        None => triplespace_client::ActivityPage::default(),
    };
    let subject = subject_of(&prefixed, &cx.site).unwrap_or_else(|| prefixed.clone());
    pages::respond(&cx, headers, StatusCode::OK, |m| Page {
        title: prefixed.clone(),
        returnto: Some(prefixed.clone()),
        tabs: match kind {
            Kind::Talk => talk_tabs_at(m, &cx.site, &prefixed, &subject, true),
            Kind::Thread => thread_tabs_at(
                m,
                prefixed.strip_prefix("Thread:").unwrap_or(&prefixed),
                true,
            ),
        },
        body: crate::entity::history::body_here(&cx, &prefixed, &ask, id, &page),
        ..Page::default()
    })
}

/// What a form keeps when the API refuses it.
#[derive(Debug, Default)]
struct Kept<'a> {
    notice: Option<String>,
    subject: &'a str,
    text: &'a str,
    status: &'a str,
    reply_to: Option<u64>,
}

/// Serves a discussion title's Read and Add topic, or `None` for every other title and
/// ask, which the document pages serve.
pub async fn serve(
    site: &Site,
    headers: &HeaderMap,
    incoming: &Incoming,
    mut cx: Context,
    title: &str,
    params: &Params,
) -> Result<Response, Context> {
    let action = params.map.get("action").map(String::as_str);
    if !matches!(
        action,
        None | Some("view" | "addtopic" | "history" | "thread" | "render")
    ) || params.map.contains_key("diff")
        || params.map.contains_key("oldid")
        || !may_be_discussion(title, &cx.site)
    {
        return Err(cx);
    }
    let info = match site.client().page_info(incoming, title).await {
        Ok(i) => i,
        Err(e) => return Ok(pages::api_failed(&cx, headers, &e)),
    };
    cx.inputs.push(info.cache);
    let ns = match &info.value {
        Lookup::Found(p) => p.ns,
        Lookup::Missing { ns, .. } => *ns,
        Lookup::Invalid => return Err(cx),
    };
    let kept = Kept {
        subject: params.map.get("subject").map_or("", String::as_str),
        ..Kept::default()
    };
    let reply_to = params.map.get("replyto").and_then(|r| r.parse().ok());
    if action == Some("thread") {
        return match kind_of(ns) {
            Some(Kind::Thread) => {
                Ok(actions::form(site, cx, headers, incoming, info.value, params).await)
            }
            _ => Err(cx),
        };
    }
    // `action=render` on a thread is its posts without the frame (20 §3.2); a talk page's
    // is its document's.
    if action == Some("render") {
        return match kind_of(ns) {
            Some(Kind::Thread) => {
                Ok(thread_fragment(site, cx, headers, incoming, info.value, params).await)
            }
            _ => Err(cx),
        };
    }
    if action == Some("history") {
        return match kind_of(ns) {
            Some(k) => Ok(history(site, cx, headers, incoming, info.value, k, params).await),
            None => Err(cx),
        };
    }
    match kind_of(ns) {
        Some(Kind::Talk) => Ok(talk(
            site,
            cx,
            headers,
            incoming,
            info.value,
            action == Some("addtopic"),
            &kept,
            params.map.get("sort").is_some_and(|s| s == "activity"),
        )
        .await),
        Some(Kind::Thread) => Ok(thread(
            site,
            cx,
            headers,
            incoming,
            info.value,
            &Kept { reply_to, ..kept },
        )
        .await),
        None => Err(cx),
    }
}

/// A talk page.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn talk(
    site: &Site,
    mut cx: Context,
    headers: &HeaderMap,
    incoming: &Incoming,
    info: Lookup<PageInfo>,
    adding: bool,
    kept: &Kept<'_>,
    by_activity: bool,
) -> Response {
    let (prefixed, talk_id) = match info {
        Lookup::Found(p) => (p.title, Some(p.page_id)),
        Lookup::Missing { title, .. } => (title, None),
        Lookup::Invalid => unreachable!("checked by the caller"),
    };
    let subject = subject_of(&prefixed, &cx.site).unwrap_or_else(|| prefixed.clone());
    let user_talk = subject
        .split_once(':')
        .is_some_and(|(p, _)| p.eq_ignore_ascii_case("user"));
    let subject_id = match site.client().page_info(incoming, &subject).await {
        Ok(f) => {
            cx.inputs.push(f.cache);
            match f.value {
                Lookup::Found(p) => Some(p.page_id),
                _ => None,
            }
        }
        Err(e) => return pages::api_failed(&cx, headers, &e),
    };
    // The talk page of a subject that does not exist does not exist either (14 §1.3).
    if subject_id.is_none() && talk_id.is_none() && !user_talk {
        return pages::respond(&cx, headers, StatusCode::NOT_FOUND, |m| Page {
            body: cx.message(MessageKind::Notice, &m.get("ts-talk-no-subject")),
            tabs: talk_tabs(m, &cx.site, &prefixed, &subject),
            returnto: Some(prefixed.clone()),
            title: prefixed.clone(),
            ..Page::default()
        });
    }
    let mut threads: Vec<ThreadView> = Vec::new();
    if let Some(id) = talk_id {
        // The page's threads with their posts, in one read (0019 A38).
        match site.client().talk_page(incoming, id).await {
            Ok(l) => {
                cx.inputs.push(l.cache);
                threads = l.value;
            }
            Err(ClientError::Api { .. }) => {}
            Err(e) => return pages::api_failed(&cx, headers, &e),
        }
    }
    order(&mut threads, talk_id.unwrap_or(0), by_activity);
    // A user talk page takes a topic whether or not the user page exists; the API refuses
    // a name no account holds.
    let can_add = cx.user.is_some() && (subject_id.is_some() || user_talk);
    let mut cookies = Vec::new();
    let mut tok = String::new();
    // Reading one's own talk page reads its messages: the orange bar goes (19 §6.2), as
    // MediaWiki's did.
    let own = user_talk
        && cx
            .user
            .as_deref()
            .is_some_and(|u| subject.split_once(':').is_some_and(|(_, n)| n == u));
    if own && cx.notifications.as_ref().is_some_and(|n| n.messages > 0) {
        match token(site, &mut cx, incoming).await {
            Ok((t, c)) => {
                if let Ok(triplespace_client::settings::Saved::Ok(_)) = site
                    .client()
                    .mark_read(incoming, None, Some("message"), &t)
                    .await
                    && let Some(n) = cx.notifications.as_mut()
                {
                    n.messages = 0;
                }
                tok = t;
                cookies = c;
            }
            Err(e) => return pages::api_failed(&cx, headers, &e),
        }
    }
    if adding && can_add && tok.is_empty() {
        match token(site, &mut cx, incoming).await {
            Ok((t, c)) => {
                tok = t;
                cookies = c;
            }
            Err(e) => return pages::api_failed(&cx, headers, &e),
        }
    }
    let markup = cx.site.thread_markup.clone();
    let tid = talk_id.unwrap_or(0);
    let status = if kept.notice.is_some() {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let watch = triplespace_ui_kit::watch::control(site, &cx, incoming, &prefixed).await;
    let r = pages::respond(&cx, headers, status, |m| {
        let pinned = threads
            .iter()
            .filter(|t| t.attached_to(tid).is_some_and(|a| a.pinned.is_some()))
            .count();
        let body = cx.draw(
            "discussion/talk.html",
            TalkPage {
                summary: m.with(
                    "ts-talk-summary",
                    &[&threads.len().to_string(), &pinned.to_string()],
                ),
                add: (can_add && !adding).then(|| {
                    choice(
                        format!("/wiki/{}?action=addtopic#new-topic", title_url(&prefixed)),
                        m.get("ts-talk-add-topic"),
                    )
                }),
                notice: kept
                    .notice
                    .as_deref()
                    .map(|n| message_model(MessageKind::Error, n)),
                form: (adding && can_add)
                    .then(|| topic_form(m, &prefixed, &markup, &tok, kept.subject, kept.text)),
                login: (adding && !can_add && cx.user.is_none())
                    .then(|| login_line(&cx, &prefixed, "ts-thread-login"))
                    .flatten(),
                empty: (threads.is_empty() && !adding)
                    .then(|| message_model(MessageKind::Notice, &m.get("ts-talk-empty"))),
                threads: threads
                    .iter()
                    .map(|t| ListedThread {
                        pin: talk_id
                            .and_then(|_| actions::pin_here(&cx, t, &prefixed, t.attached_to(tid))),
                        ..listed_thread(&cx.site, m, t, tid)
                    })
                    .collect(),
            },
        );
        Page {
            title: prefixed.clone(),
            returnto: Some(prefixed.clone()),
            tabs: talk_tabs(m, &cx.site, &prefixed, &subject),
            body,
            watch,
            ..Page::default()
        }
    });
    pages::with_cookies(r, &cookies)
}

/// Pinned first, in the order they were pinned; then in the order they were attached to
/// this page, newest last, or by their latest post, newest first (19 §6.1).
fn order(threads: &mut [ThreadView], talk_id: u64, by_activity: bool) {
    let latest = |t: &ThreadView| {
        t.posts
            .iter()
            .filter_map(|p| p.published.clone())
            .max()
            .unwrap_or_default()
    };
    threads.sort_by(|a, b| {
        let (aa, ba) = (a.attached_to(talk_id), b.attached_to(talk_id));
        let (ap, bp) = (
            aa.and_then(|x| x.pinned.clone()),
            ba.and_then(|x| x.pinned.clone()),
        );
        match (&ap, &bp) {
            (Some(x), Some(y)) => return x.cmp(y),
            (Some(_), None) => return std::cmp::Ordering::Less,
            (None, Some(_)) => return std::cmp::Ordering::Greater,
            (None, None) => {}
        }
        if by_activity {
            latest(b).cmp(&latest(a))
        } else {
            let at = |x: Option<&triplespace_client::Attached>| {
                x.and_then(|y| y.attached.clone()).unwrap_or_default()
            };
            at(aa).cmp(&at(ba)).then(a.id.cmp(&b.id))
        }
    });
}

/// One thread on a talk page.
fn listed_thread(site: &SiteInfo, m: &Messages, t: &ThreadView, talk_id: u64) -> ListedThread {
    let here = t.attached_to(talk_id);
    let elsewhere: Vec<&triplespace_client::Attached> = std::iter::once(&t.home)
        .chain(&t.listings)
        .filter(|a| a.talk_page_id != Some(talk_id))
        .collect();
    let started_here = t.home.talk_page_id == Some(talk_id);
    let elsewhere = if !started_here && let Some(h) = &t.home.title {
        Some(Elsewhere {
            label: m.get("ts-thread-started-on"),
            pages: vec![page_link(h)],
        })
    } else if !elsewhere.is_empty() {
        Some(Elsewhere {
            label: m.get("ts-thread-also-on"),
            pages: elsewhere
                .iter()
                .filter_map(|a| a.title.as_deref())
                .map(page_link)
                .collect(),
        })
    } else {
        None
    };
    ListedThread {
        id: t.id,
        pinned: here
            .is_some_and(|a| a.pinned.is_some())
            .then(|| m.get("ts-thread-pinned")),
        subject: choice(thread_href(&t.title), t.subject.clone()),
        chip: status_set(t).then(|| chip_model(m, &t.status, t.closed)),
        meta: meta(m, t),
        elsewhere,
        closed: t.closed.then(|| {
            m.with(
                "ts-thread-show",
                &[&status_label(m, &t.status), &t.posts.len().to_string()],
            )
        }),
        posts: posts_model(site, m, t, &|p| {
            Some(format!("{}?replyto={}#reply", thread_href(&t.title), p.id))
        }),
        pin: None,
    }
}

/// A thread page.
#[allow(clippy::too_many_lines)]
async fn thread(
    site: &Site,
    mut cx: Context,
    headers: &HeaderMap,
    incoming: &Incoming,
    info: Lookup<PageInfo>,
    kept: &Kept<'_>,
) -> Response {
    let Lookup::Found(page) = info else {
        let title = match info {
            Lookup::Missing { title, .. } => title,
            _ => String::new(),
        };
        return pages::no_page(&cx, headers, title);
    };
    let t = match site.client().thread(incoming, page.page_id).await {
        Ok(t) => {
            cx.inputs.push(t.cache);
            t.value
        }
        Err(ClientError::Api { .. }) => return pages::no_page(&cx, headers, page.title),
        Err(e) => return pages::api_failed(&cx, headers, &e),
    };
    let mut cookies = Vec::new();
    let mut tok = String::new();
    if cx.user.is_some() {
        match token(site, &mut cx, incoming).await {
            Ok((v, c)) => {
                tok = v;
                cookies = c;
            }
            Err(e) => return pages::api_failed(&cx, headers, &e),
        }
    }
    let markup = cx.site.thread_markup.clone();
    let status = if kept.notice.is_some() {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let watch =
        triplespace_ui_kit::watch::control(site, &cx, incoming, &format!("Thread:{}", t.title))
            .await;
    let menu = actions::menu(&cx, &t);
    let r = pages::respond(&cx, headers, status, |m| {
        let title = t.title.clone();
        let body = cx.draw(
            "discussion/thread.html",
            ThreadPage {
                home: t
                    .home
                    .title
                    .as_deref()
                    .map(|h| (m.get("ts-thread-home"), page_link(h))),
                also: {
                    let also: Vec<Choice> = t
                        .listings
                        .iter()
                        .filter_map(|a| a.title.as_deref())
                        .map(page_link)
                        .collect();
                    (!also.is_empty()).then(|| (m.get("ts-thread-also-on"), also))
                },
                chip: chip_model(m, &t.status, t.closed),
                meta: meta(m, &t),
                posts: moderated(
                    &cx,
                    &t,
                    posts_model(&cx.site, m, &t, &|p| {
                        cx.user
                            .as_ref()
                            .map(|_| format!("{}?replyto={}#reply", thread_href(&title), p.id))
                    }),
                ),
                notice: kept
                    .notice
                    .as_deref()
                    .map(|n| message_model(MessageKind::Error, n)),
                form: cx.user.as_ref().map(|_| {
                    let reply_to = kept
                        .reply_to
                        .and_then(|r| t.posts.iter().find(|p| p.id == r));
                    reply_form(
                        &cx.site,
                        m,
                        &t,
                        &markup,
                        &tok,
                        reply_to,
                        kept.text,
                        kept.status,
                    )
                }),
                login: cx
                    .user
                    .is_none()
                    .then(|| login_line(&cx, &format!("Thread:{}", t.title), "ts-thread-login"))
                    .flatten(),
            },
        );
        let full = format!("Thread:{}", t.title);
        Page {
            title: full.clone(),
            returnto: Some(full),
            tabs: thread_tabs(m, &t.title),
            actions: menu,
            body,
            watch,
            ..Page::default()
        }
    });
    pages::with_cookies(r, &cookies)
}

/// What `discussion/posts.html` draws: a thread's posts, or one of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct PostsFragment {
    posts: Vec<PostItem>,
}

/// `action=render` on a thread (0034 §5; 20 §3.2): its posts as the thread's page draws
/// them, without the frame; with `region=post/{id}`, the one post. A thread that is
/// missing, or that the viewer may not read, answers as its page does; a post the thread
/// does not have is an unknown region.
// `region=row/{id}`, the other region of 0034 §5 not yet served, waits for Table pages.
async fn thread_fragment(
    site: &Site,
    mut cx: Context,
    headers: &HeaderMap,
    incoming: &Incoming,
    info: Lookup<PageInfo>,
    params: &Params,
) -> Response {
    if cx.build_skewed(headers) {
        return pages::build_skew();
    }
    let Lookup::Found(page) = info else {
        let title = match info {
            Lookup::Missing { title, .. } => title,
            _ => String::new(),
        };
        return pages::no_page(&cx, headers, title);
    };
    let t = match site.client().thread(incoming, page.page_id).await {
        Ok(t) => {
            cx.inputs.push(t.cache);
            t.value
        }
        Err(ClientError::Api { .. }) => return pages::no_page(&cx, headers, page.title),
        Err(e) => return pages::api_failed(&cx, headers, &e),
    };
    let title = t.title.clone();
    let reply = |p: &PostView| {
        cx.user
            .as_ref()
            .map(|_| format!("{}?replyto={}#reply", thread_href(&title), p.id))
    };
    let posts = match params.map.get("region").map(String::as_str) {
        None => posts_model(&cx.site, &cx.m, &t, &reply),
        Some(region) => {
            let post = region
                .strip_prefix("post/")
                .and_then(|id| id.parse::<u64>().ok())
                .and_then(|id| t.posts.iter().find(|p| p.id == id));
            let Some(p) = post else {
                return pages::unknown_region(region);
            };
            let parent = p
                .in_reply_to
                .and_then(|r| t.posts.iter().find(|q| q.id == r))
                .and_then(|q| q.author.as_deref());
            vec![PostItem::Post {
                post: post_model(&cx.site, &cx.m, p, &t, parent, reply(p)),
            }]
        }
    };
    let posts = moderated(&cx, &t, posts);
    let html = cx.draw("discussion/posts.html", PostsFragment { posts });
    pages::fragment(&cx, headers, StatusCode::OK, move || html)
}

/// The message a refusal shows.
fn refusal(m: &Messages, code: &str, message: &str) -> String {
    let key = format!("ts-thread-refused-{code}");
    if m.has(&key) {
        m.get(&key)
    } else {
        m.with("ts-thread-refused", &[message])
    }
}

/// A form posted to a discussion title: `action=addtopic` on a talk page, `action=reply`
/// on a thread; `None` for anything else.
#[allow(clippy::too_many_lines)]
pub async fn post(
    site: &Site,
    headers: &HeaderMap,
    incoming: &Incoming,
    mut cx: Context,
    title: &str,
    action: &str,
    form: &Params,
) -> Result<Response, Context> {
    if !matches!(action, "addtopic" | "reply" | "thread") || !may_be_discussion(title, &cx.site) {
        return Err(cx);
    }
    // The page is the viewer's alone: it holds their token and their text.
    cx.inputs.push(CacheInfo::default());
    let info = match site.client().page_info(incoming, title).await {
        Ok(i) => i.value,
        Err(e) => return Ok(pages::api_failed(&cx, headers, &e)),
    };
    let token = form.map.get("wpEditToken").map_or("", String::as_str);
    let text = form
        .map
        .get("wpTextbox1")
        .map_or("", |t| t.trim_start_matches('\n'));
    let status = form.map.get("status").map_or("", String::as_str);
    let reply_to = form.map.get("replyto").and_then(|r| r.parse::<u64>().ok());
    let ns = match &info {
        Lookup::Found(p) => p.ns,
        Lookup::Missing { ns, .. } => *ns,
        Lookup::Invalid => return Err(cx),
    };
    match (kind_of(ns), action) {
        (Some(Kind::Thread), "thread") => {
            Ok(actions::post(site, headers, incoming, cx, info, form).await)
        }
        (Some(Kind::Talk), "addtopic") => {
            let prefixed = match &info {
                Lookup::Found(p) => p.title.clone(),
                Lookup::Missing { title, .. } => title.clone(),
                Lookup::Invalid => return Err(cx),
            };
            let subject = form.map.get("wpSummary").map_or("", String::as_str);
            let subject_title = subject_of(&prefixed, &cx.site).unwrap_or_default();
            let user = subject_title
                .split_once(':')
                .filter(|(p, _)| p.eq_ignore_ascii_case("user"))
                .map(|(_, name)| name.to_string());
            let on = match &user {
                Some(name) => NewThreadOn::User(name),
                None => match site.client().page_info(incoming, &subject_title).await {
                    Ok(f) => match f.value {
                        Lookup::Found(p) => NewThreadOn::Page(p.page_id),
                        _ => return Ok(pages::no_page(&cx, headers, prefixed)),
                    },
                    Err(e) => return Ok(pages::api_failed(&cx, headers, &e)),
                },
            };
            let w = site
                .client()
                .start_thread(
                    incoming,
                    on,
                    subject,
                    &PostForm {
                        text,
                        in_reply_to: None,
                        status: None,
                        token,
                    },
                )
                .await;
            match w {
                Ok(Written::Done { thread, .. }) => Ok(pages::see_other(
                    &format!("/wiki/{}#thread-{thread}", title_url(&prefixed)),
                    &[],
                )),
                Ok(Written::Refused { code, message }) => {
                    let notice = refusal(&cx.m, &code, &message);
                    let kept = Kept {
                        notice: Some(notice),
                        subject,
                        text,
                        ..Kept::default()
                    };
                    Ok(talk(site, cx, headers, incoming, info, true, &kept, false).await)
                }
                Err(e) => Ok(pages::api_failed(&cx, headers, &e)),
            }
        }
        (Some(Kind::Thread), "reply") => {
            let Lookup::Found(page) = &info else {
                return Ok(pages::no_page(&cx, headers, title.to_string()));
            };
            let w = site
                .client()
                .reply(
                    incoming,
                    page.page_id,
                    &PostForm {
                        text,
                        in_reply_to: reply_to,
                        status: Some(status),
                        token,
                    },
                )
                .await;
            match w {
                Ok(Written::Done { revid, .. }) => Ok(pages::see_other(
                    &format!("/wiki/{}#post-{revid}", title_url(&page.title)),
                    &[],
                )),
                Ok(Written::Refused { code, message }) => {
                    let notice = refusal(&cx.m, &code, &message);
                    let kept = Kept {
                        notice: Some(notice),
                        text,
                        status,
                        reply_to,
                        ..Kept::default()
                    };
                    Ok(thread(site, cx, headers, incoming, info, &kept).await)
                }
                Err(e) => Ok(pages::api_failed(&cx, headers, &e)),
            }
        }
        _ => Err(cx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn talk_titles_and_their_subjects() {
        let none = &SiteInfo::default();
        assert!(may_be_discussion("Item talk:Q42", none));
        assert!(may_be_discussion("Talk:Foo", none));
        assert!(may_be_discussion("Thread:2026-10-22/Why", none));
        assert!(may_be_discussion("Librarybase_talk:Scope", none));
        assert!(!may_be_discussion("Item:Q42", none));
        assert!(!may_be_discussion("Talkative", none));
        assert_eq!(
            subject_of("Item talk:Q42", none).as_deref(),
            Some("Item:Q42")
        );
        assert_eq!(subject_of("Talk:Foo", none).as_deref(), Some("Foo"));
        assert_eq!(
            subject_of("User talk:Alice", none).as_deref(),
            Some("User:Alice")
        );
        assert_eq!(
            subject_of("Librarybase talk:Scope", none).as_deref(),
            Some("Librarybase:Scope")
        );
        assert_eq!(subject_of("Thread:2026-10-22/Why", none), None);
        assert_eq!(subject_of("Item:Q42", none), None);
    }

    // 0008 A55; 14 §1.3: a talk namespace is one whatever this wiki calls it, and its
    // subject is the namespace numbered before it.
    #[test]
    fn a_talk_namespace_under_another_name_is_a_talk_namespace() {
        use triplespace_client::{NamespaceName, OwnNamespace};
        let name = |id: i32, name: &str, aliases: &[&str]| NamespaceName {
            id,
            name: name.to_string(),
            aliases: aliases.iter().map(ToString::to_string).collect(),
        };
        let own = |id: i32, canonical: &str, aliases: &[&str]| OwnNamespace {
            id,
            canonical: canonical.to_string(),
            aliases: aliases.iter().map(ToString::to_string).collect(),
            kind: "pages".to_string(),
        };
        let site = SiteInfo {
            namespace_names: vec![
                name(1, "Diskussion", &["D"]),
                name(2, "Benutzer", &[]),
                name(3, "Benutzer Diskussion", &["BD"]),
                name(4, "Bibliothek", &[]),
            ],
            own_namespaces: vec![
                own(3000, "Rezept", &["R"]),
                own(3001, "Rezept talk", &["RD"]),
            ],
            ..SiteInfo::default()
        };
        for talk in [
            "Diskussion:Foo",
            "diskussion:Foo",
            "D:Foo",
            "Benutzer_Diskussion:Alice",
            "BD:Alice",
            "Talk:Foo",
            "RD:Brot",
        ] {
            assert!(may_be_discussion(talk, &site), "{talk}");
        }
        for other in [
            "Benutzer:Alice",
            "Bibliothek:Scope",
            "Rezept:Brot",
            "R:Brot",
        ] {
            assert!(!may_be_discussion(other, &site), "{other}");
        }
        assert_eq!(subject_of("Diskussion:Foo", &site).as_deref(), Some("Foo"));
        assert_eq!(subject_of("BD:Alice", &site).as_deref(), Some("User:Alice"));
        assert_eq!(subject_of("RD:Brot", &site).as_deref(), Some("Rezept:Brot"));
        assert_eq!(subject_of("Benutzer:Alice", &site), None);
        // A wiki that says nothing of the name does not read it.
        assert!(!may_be_discussion("Diskussion:Foo", &SiteInfo::default()));
        assert_eq!(kind_of(1), Some(Kind::Talk));
        assert_eq!(kind_of(214), Some(Kind::Thread));
        assert_eq!(kind_of(0), None);
    }

    fn post(id: u64, depth: usize, author: &str) -> PostView {
        PostView {
            id,
            in_reply_to: (id > 1).then_some(id - 1),
            author: Some(author.into()),
            published: Some(format!("2026-10-2{id}T10:0{id}:00Z")),
            media_type: "text/markdown".into(),
            html: Some(format!("<div class=\"ts-markdown\"><p>Post {id}</p></div>")),
            depth,
            ..PostView::default()
        }
    }

    // 19 §6.1: a post someone else edited always says so, since a post is speech; a
    // hidden editor is named as a hidden author is.
    #[test]
    fn a_post_others_edited_says_who() {
        let m = Messages::for_language("en");
        let mut p = post(2, 1, "Bob");
        assert_eq!(signature_model(&m, &p, "T").edited, None);
        p.editors = vec![Some("Alice".into()), None];
        assert_eq!(
            signature_model(&m, &p, "T").edited.as_deref(),
            Some("(edited by Alice, (username removed))")
        );
        // With the time of the latest edit, where the API gives one (0019 A36).
        p.updated = Some("2026-12-06T14:02:00Z".into());
        assert_eq!(
            signature_model(&m, &p, "T").edited.as_deref(),
            Some("(edited by Alice, (username removed); last edited 14:02, 6 December 2026 (UTC))")
        );
    }

    #[test]
    fn a_hat_wraps_its_range_at_the_place_of_its_first_post() {
        let m = Messages::for_language("en");
        let mut hat = post(4, 0, "MiraK");
        hat.in_reply_to = None;
        hat.collapse = Some((2, 3));
        hat.html = Some("<p>Off topic</p>".into());
        let mut p2 = post(2, 1, "Hollis");
        p2.collapsed = true;
        let mut p3 = post(3, 2, "James");
        p3.collapsed = true;
        let t = ThreadView {
            id: 9,
            title: "2026-10-22/Why".into(),
            subject: "Why".into(),
            status: "open".into(),
            posts: vec![post(1, 0, "Hollis"), p2, p3, hat],
            ..ThreadView::default()
        };
        let items = posts_model(&SiteInfo::default(), &m, &t, &|_| None);
        let kinds: Vec<String> = items
            .iter()
            .map(|i| match i {
                PostItem::HatOpen { post_html, .. } => format!("hat({post_html})"),
                PostItem::Post { post } => format!("post {}", post.id),
                PostItem::HatClose => "close".into(),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "post 1",
                "hat(<p>Off topic</p>)",
                "post 2",
                "post 3",
                "close"
            ],
            "the hat wraps its range at the place of its first post; the collapsing post is its summary"
        );
        let PostItem::Post { post } = &items[0] else {
            unreachable!()
        };
        let author = post.signature.author.as_ref().expect("an author");
        assert_eq!(author.user.label, "Hollis");
        assert_eq!(
            post.signature.time.as_ref().map(|t| t.label.as_str()),
            Some("10:01, 21 October 2026 (UTC)")
        );
    }

    #[test]
    fn a_chip_only_once_a_status_is_set() {
        let mut t = ThreadView {
            posts: vec![post(1, 0, "Hollis")],
            status: "open".into(),
            ..ThreadView::default()
        };
        assert!(!status_set(&t));
        t.posts[0].status = Some("in-progress".into());
        assert!(status_set(&t));
    }

    #[test]
    fn pinned_first_then_attached_order() {
        let att = |id: u64, at: &str, pinned: Option<&str>| ThreadView {
            id,
            home: triplespace_client::Attached {
                talk_page_id: Some(7),
                attached: Some(at.into()),
                pinned: pinned.map(str::to_string),
                ..Default::default()
            },
            ..ThreadView::default()
        };
        let mut v = vec![
            att(1, "2026-01-01", None),
            att(2, "2026-03-01", Some("2026-03-02")),
            att(3, "2026-02-01", None),
        ];
        order(&mut v, 7, false);
        assert_eq!(v.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 1, 3]);
    }
}
