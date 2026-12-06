//! A talk page or a thread as HTML, for `action=parse` (18 §2.3; 0019 A39): assembled from
//! the posts, each rendered in the markup it was written in, as the thread read renders
//! them ([`crate::thread_html`]). Rendering the talk page's wikitext instead would read a
//! markdown post as wikitext.
//!
//! - A talk page is its threads in its own order, each under an `<h2>` of its subject; a
//!   thread page is the one thread, without the heading.
//! - A thread whose status is not `open` says so in a line, as its wikitext does.
//! - Each post is a `ts-post` block carrying its depth, its rendering and its signature:
//!   the author and their talk page, linked, and the time. An imported post and a heading
//!   post have no signature of their own. What the viewer may not see reads `(comment
//!   removed)` and `(username removed)`.
//! - Each run of collapsed posts is a `<details>`, its summary the first line of the post
//!   that collapsed it.

use std::fmt::Write as _;

use scatter_wikitext::html::{escape_text, url_encode_title};
use serde_json::{Value, json};

use crate::pages::Site;

fn esc(s: &str) -> String {
    let mut o = String::new();
    escape_text(s, &mut o);
    o
}

/// `16:22, 25 October 2026 (UTC)` from an ISO time.
fn sig_time(iso: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let (date, time) = iso.split_once('T')?;
    let mut d = date.split('-');
    let (y, m, day) = (d.next()?, d.next()?, d.next()?);
    let month = MONTHS.get(m.parse::<usize>().ok()?.checked_sub(1)?)?;
    let day: u32 = day.parse().ok()?;
    Some(format!("{}, {day} {month} {y} (UTC)", time.get(..5)?))
}

/// A heading's anchor: the subject with spaces as underscores.
fn anchor(subject: &str) -> String {
    scatter_wikitext::html::escape_id(subject)
}

/// One post's signature line.
fn signature(site: &Site, p: &Value) -> String {
    let who = match p["author"].as_str() {
        Some(name) => {
            let link = |ns: i32, label: &str| {
                format!(
                    "<a href=\"/wiki/{}\">{}</a>",
                    url_encode_title(&site.prefixed(ns, name)),
                    esc(label)
                )
            };
            format!("{} ({})", link(2, name), link(3, "talk"))
        }
        None => "(username removed)".to_string(),
    };
    match p["published"].as_str().and_then(sig_time) {
        Some(t) => format!("<p class=\"ts-post__sig\">{who} {t}</p>"),
        None => format!("<p class=\"ts-post__sig\">{who}</p>"),
    }
}

/// One thread's posts, and its status line. The body has been through
/// [`crate::thread_html::add_html`].
fn thread_html(site: &Site, thread: &Value, out: &mut String) {
    let _ = write!(
        out,
        "<div class=\"ts-thread\" data-thread=\"{}\">",
        thread["id"].as_u64().unwrap_or(0)
    );
    if let Some(status) = thread["status"].as_str().filter(|s| *s != "open") {
        let _ = write!(
            out,
            "<p class=\"ts-thread__status\">Status: {}</p>",
            esc(status)
        );
    }
    let posts: Vec<&Value> = thread["posts"].as_array().into_iter().flatten().collect();
    let collapsed = |p: &Value| p["collapsed"].as_bool().unwrap_or(false);
    let mut open = false;
    for (k, p) in posts.iter().enumerate() {
        if collapsed(p) && !open {
            // Its summary is the first line of the post that collapsed it.
            let title = posts
                .iter()
                .find(|c| c["collapse"]["first"] == p["id"] && !p["id"].is_null())
                .or_else(|| posts.iter().find(|c| c["collapse"].is_object()))
                .and_then(|c| c["content"].as_str())
                .and_then(|t| t.lines().find(|l| !l.trim().is_empty()))
                .unwrap_or_default();
            let _ = write!(
                out,
                "<details class=\"ts-hat\"><summary>{}</summary>",
                esc(title.trim())
            );
            open = true;
        }
        let _ = write!(
            out,
            "<div class=\"ts-post\" id=\"post-{}\" data-depth=\"{}\">",
            p["id"].as_u64().unwrap_or(0),
            p["depth"].as_u64().unwrap_or(0)
        );
        match p["html"].as_str() {
            Some(html) => out.push_str(html),
            None => out.push_str("<p class=\"ts-post__hidden\">(comment removed)</p>"),
        }
        let own_signature =
            !p["imported"].as_bool().unwrap_or(false) && p["heading"].as_u64().is_none();
        if own_signature {
            out.push_str(&signature(site, p));
        }
        out.push_str("</div>");
        if open && posts.get(k + 1).is_none_or(|next| !collapsed(next)) {
            out.push_str("</details>");
            open = false;
        }
    }
    out.push_str("</div>");
}

/// The page's HTML, and for a talk page its sections as `prop=sections` lists them: one a
/// thread.
#[must_use]
pub fn render(site: &Site, bodies: &[Value], is_talk: bool) -> (String, Vec<Value>) {
    let mut out = String::from("<div class=\"mw-parser-output\">");
    let mut sections = Vec::new();
    for (k, thread) in bodies.iter().enumerate() {
        if is_talk {
            let subject = thread["subject"].as_str().unwrap_or_default();
            let id = anchor(subject);
            let _ = write!(out, "<h2 id=\"{}\">{}</h2>", esc(&id), esc(subject));
            let n = (k + 1).to_string();
            sections.push(json!({
                "toclevel": 1, "level": "2", "line": subject, "number": n, "index": n,
                "anchor": id,
            }));
        }
        thread_html(site, thread, &mut out);
    }
    out.push_str("</div>");
    (out, sections)
}
