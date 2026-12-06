//! Markdown (0008 §5; 0019 §5; 14 §1.6): CommonMark with GitHub's tables, strikethrough,
//! autolinks and task lists, and MediaWiki's `[[Title]]`, `[[Title|text]]` and
//! `[[Title#Section]]` links, rendered to HTML.
//!
//! Two things come from the caller, since both are the tenant's: where a wiki link goes
//! (the title resolver of 0008 §3), and the sanitizer (the allow-list of 0008 §8, which
//! the wikitext renderer owns). Raw HTML in the source passes to the sanitizer, which
//! keeps what the allow-list keeps; CommonMark alone would pass it through.

use std::fmt::Write as _;

use comrak::nodes::NodeValue;
use comrak::{Arena, Options, format_html, parse_document};

/// A rendered document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The sanitized HTML, in a `<div class="ts-markdown">`.
    pub html: String,
    /// The targets of its wiki links, as written, in order, each once.
    pub links: Vec<String>,
}

fn options() -> Options<'static> {
    let mut o = Options::default();
    o.extension.strikethrough = true;
    o.extension.table = true;
    o.extension.autolink = true;
    o.extension.tasklist = true;
    // `[[Title|text]]`: the title before the pipe, as MediaWiki writes it.
    o.extension.wikilinks_title_after_pipe = true;
    // Raw HTML reaches the sanitizer, which decides what stays.
    o.render.r#unsafe = true;
    o
}

/// What a wiki link shows, from the caller's title resolver (14 §1.6).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WikiLink {
    /// Where it goes.
    pub href: String,
    /// The text of a link written without its own, where that is not the target as
    /// written: an entity's label for `[[Item:Q42]]`.
    pub label: Option<String>,
    /// Its `class`: `new` for a page that does not exist.
    pub class: Option<String>,
    /// Its `title`.
    pub title: Option<String>,
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Renders markdown. `link` turns a wiki link's target into its `href`; `sanitize` cleans
/// the HTML before it is returned.
pub fn render(
    text: &str,
    link: &dyn Fn(&str) -> String,
    sanitize: &dyn Fn(&str) -> String,
) -> Rendered {
    render_links(
        text,
        &|t| WikiLink {
            href: link(t),
            ..WikiLink::default()
        },
        sanitize,
    )
}

/// Renders markdown, each wiki link as `link` says: its `href`, and where given its label,
/// class and title, so that an entity is mentioned by its label and a link to a missing
/// page is marked as one (14 §1.6). `sanitize` cleans the HTML before it is returned.
pub fn render_links(
    text: &str,
    link: &dyn Fn(&str) -> WikiLink,
    sanitize: &dyn Fn(&str) -> String,
) -> Rendered {
    let arena = Arena::new();
    let options = options();
    let root = parse_document(&arena, text, &options);
    let mut links: Vec<String> = Vec::new();
    let nodes: Vec<_> = root.descendants().collect();
    for node in nodes {
        let target = match &node.data.borrow().value {
            NodeValue::WikiLink(w) => w.url.trim().to_string(),
            _ => continue,
        };
        if !links.contains(&target) {
            links.push(target.clone());
        }
        let shown = link(&target);
        if shown.label.is_none() && shown.class.is_none() && shown.title.is_none() {
            if let NodeValue::WikiLink(w) = &mut node.data.borrow_mut().value {
                w.url = shown.href;
            }
            continue;
        }
        // The link written out, since the formatter writes a wiki link's `href` alone. Its
        // text is the text written after the pipe, or the label of a link without one.
        let mut written = String::new();
        for d in node.descendants().skip(1) {
            if let NodeValue::Text(t) = &d.data.borrow().value {
                written.push_str(t);
            }
        }
        let text = match shown.label {
            Some(label) if written.trim() == target => label,
            _ => written,
        };
        let mut html = format!("<a href=\"{}\"", escape(&shown.href));
        if let Some(c) = &shown.class {
            let _ = write!(html, " class=\"{}\"", escape(c));
        }
        if let Some(t) = &shown.title {
            let _ = write!(html, " title=\"{}\"", escape(t));
        }
        let _ = write!(html, " data-wikilink=\"true\">{}</a>", escape(&text));
        let children: Vec<_> = node.children().collect();
        for c in children {
            c.detach();
        }
        node.data.borrow_mut().value = NodeValue::HtmlInline(html);
    }
    let mut out = String::new();
    if format_html(root, &options, &mut out).is_err() {
        out.clear();
    }
    Rendered {
        html: format!("<div class=\"ts-markdown\">{}</div>", sanitize(&out)),
        links,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wiki(t: &str) -> String {
        format!("/wiki/{}", t.replace(' ', "_"))
    }

    fn keep(h: &str) -> String {
        h.to_string()
    }

    // 14 §1.6: an entity is mentioned by its label, a missing page is marked, and a link
    // with its own text keeps it.
    #[test]
    fn labels_and_missing_links() {
        let shown = |t: &str| match t {
            "Item:Q42" => WikiLink {
                href: wiki(t),
                label: Some("Douglas <Adams>".into()),
                title: Some("Item:Q42".into()),
                ..WikiLink::default()
            },
            "Nowhere" => WikiLink {
                href: "/w/index.php?title=Nowhere&action=edit&redlink=1".into(),
                class: Some("new".into()),
                title: Some("Nowhere (page does not exist)".into()),
                ..WikiLink::default()
            },
            _ => WikiLink {
                href: wiki(t),
                ..WikiLink::default()
            },
        };
        let r = render_links(
            "[[Item:Q42]], [[Item:Q42|him]], [[Nowhere]], [[Nowhere|a *gap*]] and [[Here]].",
            &shown,
            &keep,
        );
        assert!(
            r.html.contains(
                "<a href=\"/wiki/Item:Q42\" title=\"Item:Q42\" data-wikilink=\"true\">Douglas &lt;Adams&gt;</a>"
            ),
            "{}",
            r.html
        );
        assert!(
            r.html
                .contains("title=\"Item:Q42\" data-wikilink=\"true\">him</a>"),
            "{}",
            r.html
        );
        assert!(
            r.html.contains(
                "<a href=\"/w/index.php?title=Nowhere&amp;action=edit&amp;redlink=1\" class=\"new\" title=\"Nowhere (page does not exist)\" data-wikilink=\"true\">Nowhere</a>"
            ),
            "{}",
            r.html
        );
        assert!(
            r.html.contains("data-wikilink=\"true\">a *gap*</a>"),
            "{}",
            r.html
        );
        assert!(
            r.html
                .contains("<a href=\"/wiki/Here\" data-wikilink=\"true\">Here</a>"),
            "{}",
            r.html
        );
        assert_eq!(r.links, ["Item:Q42", "Nowhere", "Here"]);
    }

    #[test]
    fn commonmark_and_wiki_links() {
        let r = render(
            "**Yes**, see [[Item:Q42]] and [[Project:Scope|the scope]].",
            &wiki,
            &keep,
        );
        assert!(r.html.contains("<strong>Yes</strong>"), "{}", r.html);
        assert!(
            r.html
                .contains("<a href=\"/wiki/Item:Q42\" data-wikilink=\"true\">Item:Q42</a>"),
            "{}",
            r.html
        );
        assert!(
            r.html
                .contains("<a href=\"/wiki/Project:Scope\" data-wikilink=\"true\">the scope</a>"),
            "{}",
            r.html
        );
        assert_eq!(r.links, ["Item:Q42", "Project:Scope"]);
    }

    #[test]
    fn the_sanitizer_sees_raw_html() {
        let r = render("a <script>x</script> b", &wiki, &|h: &str| {
            h.replace("<script>x</script>", "")
        });
        assert!(!r.html.contains("script"), "{}", r.html);
    }

    #[test]
    fn tildes_are_text() {
        let r = render("a ~~~~ b", &wiki, &keep);
        assert!(r.html.contains("a ~~~~ b"), "{}", r.html);
    }

    /// A GitHub-style table renders: "CommonMark with GitHub-style tables" (0008 §5).
    #[test]
    fn github_tables_render() {
        let r = render("| a | b |\n| - | - |\n| 1 | 2 |", &wiki, &keep);
        assert!(r.html.contains("<table>"), "{}", r.html);
        assert!(r.html.contains("<th>a</th>"), "{}", r.html);
        assert!(r.html.contains("<td>2</td>"), "{}", r.html);
    }
}
