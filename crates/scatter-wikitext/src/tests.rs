//! Rendering tests for single constructs. The golden tests against Librarybase's own
//! renders are in `tests/golden.rs`.

use super::*;
use crate::html::url_encode_title;

struct Fixture;

impl Resolver for Fixture {
    fn info(&self, t: &Title) -> PageInfo {
        PageInfo {
            exists: !t.text.starts_with("Missing"),
            redirect: t.text.starts_with("Redirect"),
            redirect_to: t
                .text
                .starts_with("Redirect")
                .then(|| "Target page".to_string()),
            label: (t.namespace == 120).then(|| format!("label of {}", t.text)),
        }
    }
    fn url(&self, t: &Title) -> String {
        format!("/wiki/{}", url_encode_title(&t.prefixed(&config())))
    }
    fn missing_url(&self, t: &Title) -> String {
        format!(
            "/w/index.php?title={}&action=edit&redlink=1",
            url_encode_title(&t.prefixed(&config()))
        )
    }
}

fn config() -> Config {
    let mut s = ConfigSource::default();
    s.namespaces.push(Namespace::new(120, "Item"));
    Config::new(s)
}

fn r(text: &str) -> String {
    let c = config();
    let page = Title::new(4, "Test");
    let html = render(text, &c, &Fixture, &page).html;
    html.strip_prefix("<div class=\"mw-parser-output\">")
        .and_then(|h| h.strip_suffix("</div>"))
        .unwrap_or(&html)
        .replace('\n', "")
}

#[test]
fn paragraphs() {
    assert_eq!(r("a\nb"), "<p>ab</p>");
    assert_eq!(r("a\n\nb"), "<p>a</p><p>b</p>");
    assert_eq!(r("a\n\n\nb"), "<p>a</p><p><br>b</p>");
    assert_eq!(r("<div>x</div>\ny"), "<div>x</div><p>y</p>");
    assert_eq!(r("<div>\nx\n</div>"), "<div><p>x</p></div>");
}

#[test]
fn apostrophes() {
    // Five then five: italic outside, as MediaWiki writes it.
    assert_eq!(
        r("''a'' '''b''' '''''c'''''"),
        "<p><i>a</i> <b>b</b> <i><b>c</b></i></p>"
    );
    assert_eq!(r("'''''a''' b''"), "<p><i><b>a</b> b</i></p>");
    assert_eq!(r("'''''a'' b'''"), "<p><b><i>a</i> b</b></p>");
    assert_eq!(r("''unclosed"), "<p><i>unclosed</i></p>");
    assert_eq!(r("l'''amour'' x"), "<p>l'<i>amour</i> x</p>");
    assert_eq!(r("''''x''''"), "<p>'<b>x'</b></p>");
}

/// 19 §5.10: where the site asks for link marks, a second or later link to a page is
/// `{prefix}repeat`, here `ts-repeat` (0115 §6), beside the class it has, and a redirect's
/// link says where it goes. Without them the output is MediaWiki's ([`links`]).
#[test]
fn link_marks() {
    let c = Config::new(ConfigSource {
        link_marks: true,
        class_prefix: "ts-".into(),
        ..ConfigSource::default()
    });
    let page = Title::new(4, "Test");
    let html = render(
        "[[A]] [[A|again]] [[A#Part]] [[B]] [[Missing]] [[Missing]] [[Redirect x]] [[Redirect x]]",
        &c,
        &Fixture,
        &page,
    )
    .html;
    assert!(
        html.contains("<a href=\"/wiki/A\" title=\"A\">A</a>"),
        "{html}"
    );
    assert!(
        html.contains("<a href=\"/wiki/A\" class=\"ts-repeat\" title=\"A\">again</a>"),
        "{html}"
    );
    assert!(
        html.contains("<a href=\"/wiki/A#Part\" class=\"ts-repeat\""),
        "{html}"
    );
    assert!(
        html.contains("<a href=\"/wiki/B\" title=\"B\">B</a>"),
        "{html}"
    );
    assert_eq!(html.matches("class=\"new\"").count(), 1, "{html}");
    assert_eq!(html.matches("class=\"new ts-repeat\"").count(), 1, "{html}");
    assert!(
        html.contains("class=\"mw-redirect\" title=\"Redirect x \u{2192} Target page\""),
        "{html}"
    );
    assert!(
        html.contains("class=\"mw-redirect ts-repeat\" title=\"Redirect x \u{2192} Target page\""),
        "{html}"
    );
}

#[test]
fn links() {
    assert_eq!(
        r("[[Project:Scope]] [[Missing page|m]] [[Redirect x]]s"),
        "<p><a href=\"/wiki/Project:Scope\" title=\"Project:Scope\">Project:Scope</a> \
         <a href=\"/w/index.php?title=Missing_page&amp;action=edit&amp;redlink=1\" class=\"new\" title=\"Missing page (page does not exist)\">m</a> \
         <a href=\"/wiki/Redirect_x\" class=\"mw-redirect\" title=\"Redirect x\">Redirect xs</a></p>"
    );
    assert_eq!(
        r("[[Item:Q5]] [[Item:Q5|own]]"),
        "<p><a href=\"/wiki/Item:Q5\" title=\"Item:Q5\">label of Q5</a> <a href=\"/wiki/Item:Q5\" title=\"Item:Q5\">own</a></p>"
    );
    assert_eq!(
        r("[[Project:Test]] [[#Sec]]"),
        "<p><a class=\"mw-selflink selflink\">Project:Test</a> <a href=\"#Sec\">#Sec</a></p>"
    );
    assert_eq!(r("[[a<b]]"), "<p>[[a&lt;b]]</p>");
}

#[test]
fn external_links() {
    assert_eq!(
        r("[https://a.org A] [https://b.org] see https://c.org/x."),
        "<p><a rel=\"nofollow\" class=\"external text\" href=\"https://a.org\">A</a> \
         <a rel=\"nofollow\" class=\"external autonumber\" href=\"https://b.org\">[1]</a> \
         see <a rel=\"nofollow\" class=\"external free\" href=\"https://c.org/x\">https://c.org/x</a>.</p>"
    );
}

#[test]
fn lists_and_headings() {
    assert_eq!(
        r("*a\n**b\n*c"),
        "<ul><li>a<ul><li>b</li></ul></li><li>c</li></ul>"
    );
    assert_eq!(r("#a\n#b"), "<ol><li>a</li><li>b</li></ol>");
    assert_eq!(r(";t:d"), "<dl><dt>t</dt><dd>d</dd></dl>");
    assert_eq!(
        r("== A b! =="),
        "<h2><span id=\"A_b.21\"></span><span class=\"mw-headline\" id=\"A_b!\">A b!</span></h2>"
    );
    assert_eq!(
        r("==A==\n==A=="),
        "<h2><span class=\"mw-headline\" id=\"A\">A</span></h2><h2><span class=\"mw-headline\" id=\"A_2\">A</span></h2>"
    );
}

#[test]
fn toc() {
    let html = r("x\n==A==\n===B===\n==C==\n==D==");
    assert!(html.starts_with("<p>x</p><div id=\"toc\""), "{html}");
    assert!(html.contains("<li class=\"toclevel-2 tocsection-2\"><a href=\"#B\"><span class=\"tocnumber\">1.1</span> <span class=\"toctext\">B</span></a></li>"), "{html}");
    assert!(!r("__NOTOC__\n==A==\n==B==\n==C==\n==D==").contains("toc"));
    assert!(r("==A==\n__TOC__").contains("id=\"toc\""));
}

#[test]
fn tables() {
    assert_eq!(
        r(
            "{| class=\"wikitable\" onclick=\"x\"\n|+ Cap\n! H1 !! H2\n|- style=\"color:red\"\n| a || b\nc\n|}"
        ),
        "<table class=\"wikitable\"><caption>Cap</caption><tbody><tr><th>H1</th><th>H2</th></tr>\
         <tr style=\"color:red\"><td>a</td><td>b<p>c</p></td></tr></tbody></table>"
    );
}

#[test]
fn html_and_extension_tags() {
    assert_eq!(
        r("<span style=\"background:url(x)\" onclick=\"y\">s</span>"),
        "<p><span style=\"/* insecure input */\">s</span></p>"
    );
    assert_eq!(r("<nowiki>''x'' [[y]]</nowiki>"), "<p>''x'' [[y]]</p>");
    assert_eq!(r("<pre>a ''b''</pre>"), "<pre>a ''b''</pre>");
    assert_eq!(
        r("<script>x</script>"),
        "<p>&lt;script&gt;x&lt;/script&gt;</p>"
    );
    assert_eq!(
        r("a<noinclude>b</noinclude><includeonly>c</includeonly>"),
        "<p>ab</p>"
    );
}

/// A chip's classes take the configured prefix, `wt-` by default (0115 §6).
#[test]
fn chips() {
    assert_eq!(
        r("{{Tpl|x}}"),
        "<p><span class=\"wt-chip wt-chip--wikitext wt-chip--template\" title=\"Template not rendered\"><code>{{Tpl|x}}</code></span></p>"
    );
    let ts = Config::new(ConfigSource {
        class_prefix: "ts-".into(),
        ..ConfigSource::default()
    });
    let html = render("{{Tpl}}", &ts, &Fixture, &Title::new(4, "T")).html;
    assert!(
        html.contains("class=\"ts-chip ts-chip--wikitext ts-chip--template\""),
        "{html}"
    );
    let rendered = render("{{Tpl}}", &config(), &Fixture, &Title::new(4, "T"));
    assert_eq!(rendered.extracted.templates[0].name, "Tpl");
}

#[test]
fn redirects_and_categories() {
    let c = config();
    let page = Title::new(4, "T");
    let out = render(
        "#REDIRECT [[Project:Scope]]\n[[Category:X|k]]",
        &c,
        &Fixture,
        &page,
    );
    assert_eq!(out.extracted.redirect, Some(Title::new(4, "Scope")));
    assert_eq!(out.extracted.categories[0].name, "X");
    assert!(out.html.contains("<div class=\"redirectMsg\"><p>Redirect to:</p><ul class=\"redirectText\"><li><a href=\"/wiki/Project:Scope\" title=\"Project:Scope\">Project:Scope</a></li></ul></div>"), "{}", out.html);
}

#[test]
fn preformatted() {
    assert_eq!(r(" a ''b''\n c"), "<pre>a <i>b</i>c</pre>");
}

/// `[[:Category:Name]]` is a link to the category page, not membership (0008 §8).
#[test]
fn a_leading_colon_category_link_is_not_membership() {
    let c = config();
    let e = extract("[[:Category:Name]]", &c, &Title::new(0, "P"));
    assert!(e.categories.is_empty(), "{:?}", e.categories);
    assert_eq!(e.links.len(), 1);
    assert_eq!(e.links[0].target.prefixed(&c), "Category:Name");
}

/// `<syntaxhighlight>` is rendered as plain `<pre>` (0008 §8).
#[test]
fn syntaxhighlight_is_plain_pre() {
    assert_eq!(
        r("<syntaxhighlight lang=\"rust\">let x = 1 &amp; 2;</syntaxhighlight>"),
        "<pre>let x = 1 &amp; 2;</pre>"
    );
}

/// `[[:File:…]]` links to description pages: "[[:File:…]]` links to description pages" (0008 §8).
#[test]
fn a_leading_colon_file_link_links_to_the_description_page() {
    let c = config();
    let e = extract("[[:File:Example.png]]", &c, &Title::new(0, "P"));
    assert_eq!(e.links.len(), 1, "{:?}", e.links);
    assert_eq!(e.links[0].target.namespace, 6);
    assert_eq!(e.links[0].target.text, "Example.png");
    assert!(e.templates.is_empty(), "{:?}", e.templates);
    let out = render("[[:File:Example.png]]", &c, &Fixture, &Title::new(0, "P"));
    assert!(
        out.html.contains(
            "<a href=\"/wiki/File:Example.png\" title=\"File:Example.png\">File:Example.png</a>"
        ),
        "{}",
        out.html
    );
}

/// 0033 §9.1, A36: the parser's work is bounded by a step budget, not a clock, so a
/// pathological page renders as its source in the same way on every machine and in the
/// browser, and nested unclosed openers no longer take exponential time or memory.
#[test]
fn parse_budget() {
    // No input known takes more than a few dozen steps a byte (0115 §5), so the fallback
    // is shown with a small budget: the source, as text.
    let text = "== A ==\n[[B]] and {{C}}\n";
    let rendered = crate::render_within(text, &config(), &Fixture, &Title::new(4, "T"), &[], 5);
    assert!(rendered.html.contains("<pre>== A =="), "{}", rendered.html);
    assert_eq!(
        rendered.warnings,
        ["0..0: parse stopped at its step budget"]
    );
    // Unmatched braces and unclosed tables are text from the start (0115 §5) and render
    // as it, inside the real budget.
    let tables = "{|\n|a\n".repeat(3_000) + "|}";
    let tables = render(&tables, &config(), &Fixture, &Title::new(4, "T"));
    assert!(tables.warnings.iter().all(|w| !w.contains("budget")));
    let braces = render(
        &"{{".repeat(20_000),
        &config(),
        &Fixture,
        &Title::new(4, "T"),
    );
    assert!(
        braces
            .html
            .starts_with("<div class=\"mw-parser-output\"><p>{{{{")
    );
    // An ordinary page is well inside it.
    assert!(r("== A ==\n[[B]] {{C}}\n").contains("<h2>"));
}

/// Cite's `<ref>` and `<references />` (0008 §8; 11 §1.2): numbered markers, the list where
/// `<references />` is, named notes reused, and Cite's ids.
#[test]
fn references_are_numbered_and_listed() {
    assert_eq!(
        r(
            "a<ref>One ''note''.</ref> b<ref name=\"x\">Two</ref> c<ref name=\"x\" />\n\n<references />"
        ),
        "<p>a<sup id=\"cite_ref-1\" class=\"reference\"><a href=\"#cite_note-1\">[1]</a></sup> \
         b<sup id=\"cite_ref-x_2-0\" class=\"reference\"><a href=\"#cite_note-x-2\">[2]</a></sup> \
         c<sup id=\"cite_ref-x_2-1\" class=\"reference\"><a href=\"#cite_note-x-2\">[2]</a></sup></p>\
         <div class=\"mw-references-wrap\"><ol class=\"references\">\
         <li id=\"cite_note-1\"><span class=\"mw-cite-backlink\"><a href=\"#cite_ref-1\">↑</a></span> \
         <span class=\"reference-text\">One <i>note</i>.</span></li>\
         <li id=\"cite_note-x-2\"><span class=\"mw-cite-backlink\">↑ <sup><a href=\"#cite_ref-x_2-0\">a</a></sup> \
         <sup><a href=\"#cite_ref-x_2-1\">b</a></sup></span> <span class=\"reference-text\">Two</span></li>\
         </ol></div>"
    );
}

/// The notes no `<references />` lists go to the end of the page; a `<references />` starts
/// its group again; groups are numbered apart; a list-defined note takes its text from
/// `<references>…</references>`; a name with no text is Cite's error (0008 §8; 11 §1.2).
#[test]
fn references_without_a_list_groups_and_errors() {
    let out = r("a<ref>x</ref>");
    assert!(
        out.ends_with("<span class=\"reference-text\">x</span></li></ol></div>"),
        "{out}"
    );
    let out = r("a<ref>x</ref><references />b<ref>y</ref>");
    assert_eq!(out.matches("[1]").count(), 2, "{out}");
    assert_eq!(out.matches("<ol class=\"references\">").count(), 2, "{out}");
    let out = r("a<ref group=\"n\">x</ref>b<ref>y</ref>");
    assert!(
        out.contains(">[n 1]</a>") && out.contains(">[1]</a>"),
        "{out}"
    );
    let out = r("a<ref name=\"d\" />\n<references>\n<ref name=\"d\">Defined</ref>\n</references>");
    assert!(
        out.contains("<span class=\"reference-text\">Defined</span>"),
        "{out}"
    );
    assert_eq!(out.matches("class=\"reference\"").count(), 1, "{out}");
    let out = r("a<ref name=\"none\" />");
    assert!(
        out.contains("Cite error: no text was given for the reference named none"),
        "{out}"
    );
    assert!(!r("a<ref>x</ref>").contains("ts-chip") && !r("a<ref>x</ref>").contains("wt-chip"));
}
