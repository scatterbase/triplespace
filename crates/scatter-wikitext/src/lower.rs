//! Lowering: scatter-wikitext-parse's nodes to the render tree (11 §1.2).
//!
//! The parser's output is half a tree: lists, headings, tables and preformatted blocks
//! nest, but bold and italic are toggles, HTML tags are flat starts and ends, and
//! paragraphs are breaks. This pass supplies the rest, following MediaWiki's documented
//! behaviour:
//!
//! - **Lines.** The source is read line by line. A line holds inline nodes, is blank, is
//!   a block (heading, list, table, preformatted block, redirect), or held only comments
//!   and category links and is dropped, as MediaWiki drops it.
//! - **Paragraphs**, by MediaWiki's block-level rules: a text line opens a paragraph; a
//!   blank line after one makes the next text line a new paragraph, and a second blank
//!   line adds a `<br>`; a line holding a block tag (`<div>`, `<table>`, `<hr>`, `<pre>`,
//!   an end `</p>` and the rest) closes the paragraph and is not wrapped, and one that
//!   opens a block without closing it leaves the lines after it unwrapped until one does.
//! - **Bold and italic**, by MediaWiki's apostrophe rules, per line: runs of two, three
//!   and five apostrophes, four as one literal and three, more than five as literals and
//!   five; when both counts are odd one bold run becomes a literal and italic, chosen by
//!   the letters before it; five apostrophes open in the order the next run implies; and
//!   everything still open closes at the end of the line.
//! - **Tags** are sanitized and handed to the [`Builder`], which balances them.

use std::collections::HashMap;

use scatter_wikitext_parse::quotes::{self, Quote, QuotePlan};
use scatter_wikitext_parse::{
    DefinitionListItem, DefinitionListItemType, ListItem, Node as P, Positioned as _, TableCaption,
    TableCellType, TableRow,
};

use crate::config::{CATEGORY, Config, FILE};
use crate::html::{
    self, decode_entities, escape_id, legacy_id, parse_attributes, sanitize_attributes,
};
use crate::title::{Resolver, Title, parse_target};
use crate::tree::{Builder, Element, Node, Span, text_content};
use crate::{Category, ExternalLink, Extracted, InternalLink, Section, TemplateCall};

/// A piece of a line: a node, or part of a text node cut at newlines.
#[derive(Clone, Copy)]
enum Item<'a, 'n> {
    Node(&'n P<'a>),
    Text(&'a str, usize),
}

impl Item<'_, '_> {
    fn start(&self) -> usize {
        match self {
            Item::Node(n) => n.start(),
            Item::Text(_, s) => *s,
        }
    }
    fn end(&self) -> usize {
        match self {
            Item::Node(n) => n.end(),
            Item::Text(t, s) => s + t.len(),
        }
    }
}

enum Line<'a, 'n> {
    Inline(Vec<Item<'a, 'n>>),
    /// A line that held only comments and category links: it renders nothing and is not
    /// a blank line, but its categories still count.
    Removed(Vec<Item<'a, 'n>>),
    Blank,
    Block(&'n P<'a>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    None,
    P,
}

#[derive(Clone, Copy)]
enum Pending {
    Open,
    CloseOpen,
}

struct Para {
    last: Last,
    pending: Option<Pending>,
    in_block: bool,
}

pub(crate) struct Lowerer<'s, 'c> {
    src: &'s str,
    cfg: &'c Config,
    res: &'c dyn Resolver,
    page: &'c Title,
    pub(crate) b: Builder,
    pub(crate) out: Extracted,
    plan: QuotePlan,
    skip_apostrophes: usize,
    in_link: bool,
    /// The local targets the page has linked to so far, for `{prefix}repeat`.
    linked: std::collections::HashSet<Title>,
    autonumber: usize,
    anchors: HashMap<String, usize>,
    pub(crate) toc_here: bool,
    /// Cite's notes not yet listed, by group, in the order each group was first used
    /// (0008 §8; 11 §1.2).
    notes: Vec<(String, Vec<Note>)>,
    /// Cite's running key, which keeps every note's anchors unique on the page.
    note_key: usize,
    /// Inside `<references>…</references>`: its group. A `<ref>` there only gives a named
    /// note its text.
    defining: Option<String>,
}

/// One note of Cite's: a `<ref>`, and the later ones that reuse it by name.
struct Note {
    name: Option<String>,
    key: usize,
    /// Its number in its group's list.
    number: usize,
    /// Its rendered text; `None` until a `<ref>` of its name gives one.
    text: Option<Vec<Node>>,
    /// How many times the text cites it.
    uses: usize,
}

impl Note {
    /// The id of the list item, as Cite writes it.
    fn note_id(&self) -> String {
        match &self.name {
            Some(n) => format!("cite_note-{}-{}", escape_id(n), self.key),
            None => format!("cite_note-{}", self.key),
        }
    }

    /// The id of its `use`th marker in the text, from 0.
    fn ref_id(&self, use_: usize) -> String {
        match &self.name {
            Some(n) => format!("cite_ref-{}_{}-{use_}", escape_id(n), self.key),
            None => format!("cite_ref-{}", self.key),
        }
    }
}

/// Elements a [`crate::render`] tree uses to mark where `__TOC__` was.
/// An element name no text can produce (the sanitizer escapes unknown tags), replaced
/// before the tree is serialized.
pub(crate) const TOC_MARKER: &str = "wt-toc-marker";

impl<'s, 'c> Lowerer<'s, 'c> {
    pub(crate) fn new(
        src: &'s str,
        cfg: &'c Config,
        res: &'c dyn Resolver,
        page: &'c Title,
    ) -> Self {
        Self {
            src,
            cfg,
            res,
            page,
            b: Builder::new(),
            out: Extracted::default(),
            plan: QuotePlan::default(),
            skip_apostrophes: 0,
            in_link: false,
            linked: std::collections::HashSet::new(),
            autonumber: 0,
            anchors: HashMap::new(),
            toc_here: false,
            notes: Vec::new(),
            note_key: 0,
            defining: None,
        }
    }

    // ---- lines and paragraphs ------------------------------------------------------

    /// Lowers a sequence of block-level nodes. With `first_raw`, the first line is not
    /// wrapped in a paragraph: it shares its source line with a table cell's marker.
    pub(crate) fn blocks(&mut self, nodes: &[P<'s>], first_raw: bool) {
        let mut flat = Vec::new();
        flatten(nodes, &mut flat);
        let lines = self.lines(&flat);
        let mut st = Para {
            last: Last::None,
            pending: None,
            in_block: false,
        };
        for (i, line) in lines.iter().enumerate() {
            let raw = first_raw && i == 0;
            match line {
                Line::Removed(items) => {
                    for item in items {
                        if let Item::Node(n) = item {
                            self.inline(n);
                        }
                    }
                }
                Line::Block(node) => {
                    st.pending = None;
                    if let (P::Preformatted { nodes, .. }, true) = (node, st.in_block) {
                        // Inside an open block a leading space is only a space.
                        self.preformatted_as_text(nodes);
                        continue;
                    }
                    self.close_para(&mut st);
                    self.block(node);
                    if matches!(
                        node,
                        P::Table { .. }
                            | P::Heading { .. }
                            | P::Redirect { .. }
                            | P::HorizontalDivider { .. }
                    ) {
                        st.in_block = false;
                    }
                }
                Line::Blank => {
                    if raw || st.in_block {
                        continue;
                    }
                    if let Some(p) = st.pending.take() {
                        self.emit_pending(p);
                        self.b.void("br", Vec::new(), None);
                        st.last = Last::P;
                    } else if st.last == Last::P {
                        st.pending = Some(Pending::CloseOpen);
                    } else {
                        self.close_para(&mut st);
                        st.pending = Some(Pending::Open);
                    }
                }
                Line::Inline(items) => {
                    let (open, close) = Self::classify(items);
                    if raw {
                        st.in_block = false;
                    } else if open || close {
                        st.pending = None;
                        self.close_para(&mut st);
                        st.in_block = !close;
                    } else if !st.in_block {
                        if let Some(p) = st.pending.take() {
                            self.emit_pending(p);
                            st.last = Last::P;
                        } else if st.last != Last::P {
                            self.close_para(&mut st);
                            self.b.open_generated("p", Vec::new(), None);
                            st.last = Last::P;
                        }
                    }
                    self.line(items);
                    self.b.text("\n", None);
                }
            }
        }
        self.close_para(&mut st);
    }

    fn emit_pending(&mut self, p: Pending) {
        if let Pending::CloseOpen = p {
            self.b.close("p");
        }
        self.b.open_generated("p", Vec::new(), None);
    }

    fn close_para(&mut self, st: &mut Para) {
        if st.last == Last::P {
            self.b.close("p");
        }
        st.last = Last::None;
    }

    /// Whether a line opens a block MediaWiki's paragraph rules respect, and whether it
    /// closes one (MediaWiki's `openMatch` and `closeMatch`).
    fn classify(items: &[Item<'s, '_>]) -> (bool, bool) {
        let (mut open, mut close) = (false, false);
        for item in items {
            let Item::Node(n) = item else { continue };
            match n {
                P::StartTag { name, .. } => match name.as_ref() {
                    "table" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" | "tr" | "p"
                    | "ul" | "ol" | "dl" | "li" => open = true,
                    "td" | "th" | "blockquote" | "div" | "hr" | "center" => close = true,
                    _ => {}
                },
                P::EndTag { name, .. } => match name.as_ref() {
                    "tr" | "td" | "th" => open = true,
                    "table" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" | "p" | "li"
                    | "ul" | "ol" | "dl" | "blockquote" | "div" | "center" => close = true,
                    _ => {}
                },
                P::HorizontalDivider { .. } => close = true,
                // Cite's list is a `div` in MediaWiki's output, which its paragraph rules
                // see after the strip markers are replaced.
                P::Tag { name, .. }
                    if matches!(
                        name.as_ref(),
                        "pre" | "syntaxhighlight" | "source" | "references"
                    ) =>
                {
                    close = true;
                }
                _ => {}
            }
        }
        (open, close)
    }

    /// Groups items into lines by their source line.
    fn lines<'n>(&self, items: &[Item<'s, 'n>]) -> Vec<Line<'s, 'n>> {
        let starts: Vec<usize> = std::iter::once(0)
            .chain(self.src.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let line_of = |pos: usize| starts.partition_point(|&s| s <= pos).saturating_sub(1);
        let mut lines = Vec::new();
        let mut cur: Vec<Item<'s, 'n>> = Vec::new();
        let mut cur_last = 0usize;
        let mut next_line: Option<usize> = None;
        let flush = |cur: &mut Vec<Item<'s, 'n>>, lines: &mut Vec<Line<'s, 'n>>| {
            if cur.is_empty() {
                return;
            }
            let items = std::mem::take(cur);
            let removed = items.iter().all(|i| {
                matches!(i, Item::Node(P::Comment { .. } | P::Category { .. }))
                    || matches!(i, Item::Text(t, _) if t.trim().is_empty())
            }) && items.iter().any(|i| matches!(i, Item::Node(_)));
            if removed {
                lines.push(Line::Removed(items));
                return;
            }
            if items
                .iter()
                .all(|i| matches!(i, Item::Text(t, _) if t.trim().is_empty()))
            {
                lines.push(Line::Blank);
            } else {
                lines.push(Line::Inline(items));
            }
        };
        for &item in items {
            if let Item::Text("\n", _) = item {
                continue;
            }
            let start = item.start();
            let end = item.end().max(start + 1);
            let ls = line_of(start);
            let le = line_of(end - 1);
            let block = matches!(
                item,
                Item::Node(
                    P::Heading { .. }
                        | P::UnorderedList { .. }
                        | P::OrderedList { .. }
                        | P::DefinitionList { .. }
                        | P::Preformatted { .. }
                        | P::Table { .. }
                        | P::Redirect { .. }
                        | P::HorizontalDivider { .. }
                        | P::ParagraphBreak { .. }
                )
            );
            if !cur.is_empty() && ls <= cur_last && !block {
                cur.push(item);
                cur_last = cur_last.max(le);
                continue;
            }
            if !cur.is_empty() {
                flush(&mut cur, &mut lines);
                next_line = Some(cur_last + 1);
            }
            if let Some(n) = next_line {
                for _ in n..ls {
                    lines.push(Line::Blank);
                }
            }
            if let Item::Node(P::ParagraphBreak { .. }) = item {
                // Its blank lines are counted from the positions around it.
                next_line.get_or_insert(ls);
                continue;
            }
            if block {
                let Item::Node(n) = item else { unreachable!() };
                lines.push(Line::Block(n));
                next_line = Some(le + 1);
            } else {
                cur.push(item);
                cur_last = le;
                next_line = None;
            }
        }
        flush(&mut cur, &mut lines);
        lines
    }

    // ---- blocks --------------------------------------------------------------------

    fn block(&mut self, node: &P<'s>) {
        match node {
            P::Heading {
                level,
                nodes,
                start,
                end,
            } => self.heading(*level, nodes, *start..*end),
            P::UnorderedList { items, .. } => self.list("ul", items),
            P::OrderedList { items, .. } => self.list("ol", items),
            P::DefinitionList { items, .. } => self.definition_list(items),
            P::Preformatted { nodes, start, end } => {
                self.b.open("pre", Vec::new(), Some(*start..*end));
                self.preformatted_lines(nodes);
                self.b.close("pre");
            }
            P::Table {
                attributes,
                captions,
                rows,
                start,
                end,
            } => {
                self.table(attributes, captions, rows, *start..*end);
            }
            P::Redirect { target, start, end } => self.redirect(target, *start..*end),
            // `----` is a line of its own: text after it on the same line starts a new
            // paragraph, as MediaWiki 1.39 renders it.
            P::HorizontalDivider { start, end } => {
                self.b.void("hr", Vec::new(), Some(*start..*end));
            }
            _ => {}
        }
    }

    fn preformatted_lines(&mut self, nodes: &[P<'s>]) {
        let mut flat = Vec::new();
        flatten(nodes, &mut flat);
        let mut line: Vec<Item<'s, '_>> = Vec::new();
        for item in flat {
            if let Item::Text("\n", _) = item {
                self.line(&line);
                self.b.text("\n", None);
                line.clear();
            } else {
                line.push(item);
            }
        }
        self.line(&line);
    }

    fn preformatted_as_text(&mut self, nodes: &[P<'s>]) {
        self.b.text(" ", None);
        let mut flat = Vec::new();
        flatten(nodes, &mut flat);
        let mut line: Vec<Item<'s, '_>> = Vec::new();
        for item in flat {
            if let Item::Text("\n", _) = item {
                self.line(&line);
                self.b.text("\n ", None);
                line.clear();
            } else {
                line.push(item);
            }
        }
        self.line(&line);
        self.b.text("\n", None);
    }

    fn heading(&mut self, level: u8, nodes: &[P<'s>], span: Span) {
        let inner = self.sub(|l| {
            let mut flat = Vec::new();
            flatten(nodes, &mut flat);
            l.line(&flat);
        });
        let mut text = String::new();
        text_content(&inner, &mut text);
        let base = escape_id(&text);
        let key = base.to_lowercase();
        let n = self.anchors.entry(key).or_insert(0);
        *n += 1;
        let anchor = if *n == 1 {
            base.clone()
        } else {
            format!("{base}_{n}")
        };
        let legacy = legacy_id(&anchor);
        let name = format!("h{}", level.clamp(1, 6));
        let mut h = Element::new(&name, Vec::new(), Some(span.clone()));
        if legacy != anchor {
            h.push(Element::new("span", vec![("id".into(), legacy)], None));
        }
        let mut headline = Element::new(
            "span",
            vec![
                ("class".into(), "mw-headline".into()),
                ("id".into(), anchor.clone()),
            ],
            None,
        );
        headline.children.clone_from(&inner);
        h.push(headline);
        self.out.sections.push(Section {
            level,
            anchor,
            line: inner,
            number: String::new(),
            index: self.out.sections.len() + 1,
            span,
        });
        self.b.block(h);
    }

    fn list(&mut self, tag: &str, items: &[ListItem<'s>]) {
        self.b.open(tag, Vec::new(), None);
        for item in items {
            self.b
                .open_generated("li", Vec::new(), Some(item.start..item.end));
            self.item_content(&item.nodes);
            self.b.close("li");
        }
        self.b.close(tag);
    }

    /// A list item: its inline text is one line; nested lists follow it.
    fn item_content(&mut self, nodes: &[P<'s>]) {
        let split = nodes
            .iter()
            .position(|n| {
                matches!(
                    n,
                    P::UnorderedList { .. } | P::OrderedList { .. } | P::DefinitionList { .. }
                )
            })
            .unwrap_or(nodes.len());
        let mut flat = Vec::new();
        flatten(&nodes[..split], &mut flat);
        self.line(&flat);
        for n in &nodes[split..] {
            self.block(n);
        }
    }

    fn definition_list(&mut self, items: &[DefinitionListItem<'s>]) {
        self.b.open("dl", Vec::new(), None);
        for item in items {
            match item.type_ {
                DefinitionListItemType::Details => {
                    self.b
                        .open_generated("dd", Vec::new(), Some(item.start..item.end));
                    self.item_content(&item.nodes);
                    self.b.close("dd");
                }
                DefinitionListItemType::Term => {
                    // `;term:details` on one line: the first colon outside links and tags.
                    let colon = item.nodes.iter().enumerate().find_map(|(i, n)| match n {
                        P::Text { value, .. } => value.find(':').map(|p| (i, p)),
                        _ => None,
                    });
                    self.b
                        .open_generated("dt", Vec::new(), Some(item.start..item.end));
                    match colon {
                        None => {
                            self.item_content(&item.nodes);
                            self.b.close("dt");
                        }
                        Some((i, p)) => {
                            let P::Text { value, start, .. } = &item.nodes[i] else {
                                unreachable!()
                            };
                            let mut flat = Vec::new();
                            flatten(&item.nodes[..i], &mut flat);
                            let before = value[..p].trim_end();
                            if !before.is_empty() {
                                flat.push(Item::Text(before, *start));
                            }
                            self.line(&flat);
                            self.b.close("dt");
                            self.b.open_generated("dd", Vec::new(), None);
                            let mut flat = Vec::new();
                            let after = value[p + 1..].trim_start();
                            if !after.is_empty() {
                                flat.push(Item::Text(after, start + value.len() - after.len()));
                            }
                            flatten(&item.nodes[i + 1..], &mut flat);
                            self.line(&flat);
                            self.b.close("dd");
                        }
                    }
                }
            }
        }
        self.b.close("dl");
    }

    fn attrs_of(&self, tag: &str, nodes: &[P<'s>]) -> Vec<(String, String)> {
        match (nodes.first(), nodes.last()) {
            (Some(a), Some(z)) => {
                sanitize_attributes(tag, parse_attributes(&self.src[a.start()..z.end()]))
            }
            _ => Vec::new(),
        }
    }

    fn table(
        &mut self,
        attributes: &[P<'s>],
        captions: &[TableCaption<'s>],
        rows: &[TableRow<'s>],
        span: Span,
    ) {
        let attrs = self.attrs_of("table", attributes);
        self.b.open("table", attrs, Some(span));
        for cap in captions {
            let attrs = cap
                .attributes
                .as_deref()
                .map(|a| self.attrs_of("caption", a))
                .unwrap_or_default();
            self.b.open("caption", attrs, None);
            self.blocks(&cap.content, true);
            self.b.close("caption");
        }
        if !rows.is_empty() {
            self.b.open("tbody", Vec::new(), None);
        }
        for row in rows {
            let attrs = self.attrs_of("tr", &row.attributes);
            self.b.open("tr", attrs, Some(row.start..row.end));
            for cell in &row.cells {
                let tag = if cell.type_ == TableCellType::Heading {
                    "th"
                } else {
                    "td"
                };
                let attrs = cell
                    .attributes
                    .as_deref()
                    .map(|a| self.attrs_of(tag, a))
                    .unwrap_or_default();
                self.b.open(tag, attrs, None);
                self.blocks(&cell.content, true);
                self.b.close(tag);
            }
            self.b.close("tr");
        }
        if !rows.is_empty() {
            self.b.close("tbody");
        }
        self.b.close("table");
    }

    fn redirect(&mut self, target: &str, span: Span) {
        let Some(t) = parse_target(target, self.cfg, self.page) else {
            return;
        };
        self.out.redirect = Some(t.title.clone());
        let link = self.sub(|l| {
            l.anchor(&t.title, span.clone(), |l| {
                l.b.text(&t.title.prefixed(l.cfg), None);
            });
        });
        let mut div = Element::new(
            "div",
            vec![("class".into(), "redirectMsg".into())],
            Some(span),
        );
        div.push(Element::new("p", Vec::new(), None))
            .push_text(&self.cfg.messages().redirect_to);
        let ul = div.push(Element::new(
            "ul",
            vec![("class".into(), "redirectText".into())],
            None,
        ));
        ul.push(Element::new("li", Vec::new(), None)).children = link;
        self.b.block(div);
    }

    /// Runs `f` against a fresh builder and returns what it built.
    fn sub(&mut self, f: impl FnOnce(&mut Self)) -> Vec<Node> {
        let saved = std::mem::take(&mut self.b);
        let saved_plan = std::mem::take(&mut self.plan);
        f(self);
        self.plan = saved_plan;
        std::mem::replace(&mut self.b, saved).finish()
    }

    // ---- inline --------------------------------------------------------------------

    /// One line of inline items, with its own apostrophe plan.
    fn line(&mut self, items: &[Item<'s, '_>]) {
        let plan = self.plan_quotes(items);
        let saved = std::mem::replace(&mut self.plan, plan);
        self.skip_apostrophes = 0;
        self.items(items);
        let end = std::mem::take(&mut self.plan.end);
        self.quote_events(&end);
        self.plan = saved;
    }

    fn items(&mut self, items: &[Item<'s, '_>]) {
        let mut run = String::new();
        let mut run_span: Option<Span> = None;
        for item in items {
            match item {
                Item::Text(t, s) => {
                    let mut t: &str = t;
                    let mut s = *s;
                    while self.skip_apostrophes > 0 && t.starts_with('\'') {
                        t = &t[1..];
                        s += 1;
                        self.skip_apostrophes -= 1;
                    }
                    self.skip_apostrophes = 0;
                    run.push_str(t);
                    run_span = Some(join(run_span, s..s + t.len()));
                }
                Item::Node(P::CharacterEntity {
                    character,
                    start,
                    end,
                }) => {
                    run.push(*character);
                    run_span = Some(join(run_span, *start..*end));
                }
                Item::Node(n) => {
                    self.flush_run(&mut run, &mut run_span);
                    self.inline(n);
                }
            }
        }
        self.flush_run(&mut run, &mut run_span);
    }

    fn flush_run(&mut self, run: &mut String, span: &mut Option<Span>) {
        if run.is_empty() {
            return;
        }
        let text = std::mem::take(run);
        let span = span.take();
        if self.in_link {
            self.b.text(&text, span);
        } else {
            self.free_links(&text, span);
        }
    }

    // One arm per parser node, which is clearer whole than split.
    #[allow(clippy::too_many_lines)]
    fn inline(&mut self, node: &P<'s>) {
        match node {
            P::Text { value, start, .. } => {
                let mut run = (*value).to_string();
                let mut span = Some(*start..*start + value.len());
                self.flush_run(&mut run, &mut span);
            }
            P::CharacterEntity {
                character,
                start,
                end,
            } => {
                self.b.text(&character.to_string(), Some(*start..*end));
            }
            P::Bold { start, .. } | P::Italic { start, .. } | P::BoldItalic { start, .. } => {
                let (literal, events) = self
                    .plan
                    .at(*start)
                    .map(|r| (r.literal, r.events.clone()))
                    .unwrap_or_default();
                if literal > 0 {
                    self.b.text(&"'".repeat(literal), None);
                }
                let consumed = match node {
                    P::Italic { .. } => 2,
                    P::Bold { .. } => 3,
                    _ => 5,
                };
                self.skip_apostrophes = self.run_length(*start).saturating_sub(consumed);
                self.quote_events(&events);
            }
            P::Link {
                target,
                text,
                start,
                end,
                trail_start,
            } => self.link(target, text, *start..*end, *trail_start),
            P::Category {
                target,
                ordinal,
                start,
                end,
            } => {
                let sort_key = (!ordinal.is_empty()).then(|| {
                    let (a, z) = (ordinal[0].start(), ordinal[ordinal.len() - 1].end());
                    decode_entities(&self.src[a..z])
                });
                let name = parse_target(target, self.cfg, self.page)
                    .map_or_else(|| (*target).to_string(), |t| t.title.text);
                self.out.categories.push(Category {
                    name,
                    sort_key,
                    span: *start..*end,
                });
            }
            P::Image { start, end, .. } => self.chip(*start..*end, false),
            P::ExternalLink { nodes, start, end } => self.external_link(nodes, *start..*end),
            P::Template {
                name, start, end, ..
            } => {
                let name = match (name.first(), name.last()) {
                    (Some(a), Some(z)) => self.src[a.start()..z.end()].trim().to_string(),
                    _ => String::new(),
                };
                self.out.templates.push(TemplateCall {
                    name,
                    span: *start..*end,
                });
                self.chip(*start..*end, true);
            }
            P::Parameter { start, end, .. } => {
                self.b.text(&self.src[*start..*end], Some(*start..*end));
            }
            P::MagicWord { start, end } => {
                let word = self.src[*start..*end].trim_matches('_').to_uppercase();
                if word == "TOC" && !self.toc_here {
                    self.toc_here = true;
                    self.b.block(Element::new(TOC_MARKER, Vec::new(), None));
                }
                self.out.switches.push(word);
            }
            P::StartTag { name, start, end } => self.start_tag(name, *start..*end),
            P::EndTag { name, .. } => {
                if crate::tree::is_void(name) {
                    self.b.void(name, Vec::new(), None);
                } else if html::tag_allowed(name) {
                    self.b.close(name);
                }
            }
            P::Tag {
                name,
                nodes,
                start,
                end,
                content_start,
                content_end,
            } => self.extension_tag(name, nodes, *start..*end, *content_start..*content_end),
            P::HorizontalDivider { start, end } => {
                self.b.void("hr", Vec::new(), Some(*start..*end));
            }
            // Blocks where only inline content was expected.
            P::Heading { .. }
            | P::UnorderedList { .. }
            | P::OrderedList { .. }
            | P::DefinitionList { .. }
            | P::Preformatted { .. }
            | P::Table { .. }
            | P::Redirect { .. } => self.block(node),
            P::Comment { .. } | P::ParagraphBreak { .. } => {}
        }
    }

    fn start_tag(&mut self, name: &str, span: Span) {
        if !html::tag_allowed(name) {
            self.b.text(&self.src[span.clone()], Some(span));
            return;
        }
        let raw = &self.src[span.clone()];
        let self_closing = raw.ends_with("/>");
        let inner = raw
            .get(1 + name.len()..raw.len() - if self_closing { 2 } else { 1 })
            .unwrap_or("");
        let attrs = sanitize_attributes(name, parse_attributes(inner));
        if crate::tree::is_void(name) {
            self.b.void(name, attrs, Some(span));
        } else {
            self.b.open(name, attrs, Some(span));
            if self_closing {
                self.b.close(name);
            }
        }
    }

    /// The source of an extension tag: its attributes and its raw content, from the
    /// positions the parser gives (0115 §5).
    fn tag_parts(&self, span: &Span, content: &Span) -> (&'s str, &'s str) {
        // The start tag is `<name attributes>` or `<name attributes/>`, ending where the
        // content starts.
        let start_tag = &self.src[span.start..content.start];
        let attrs = start_tag
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim_end_matches('/');
        let attrs = attrs
            .split_once(|c: char| c.is_whitespace())
            .map_or("", |(_, a)| a);
        (attrs, &self.src[content.clone()])
    }

    fn extension_tag(&mut self, name: &str, nodes: &[P<'s>], span: Span, content: Span) {
        match name {
            "nowiki" => {
                let (_, content) = self.tag_parts(&span, &content);
                self.b.text(&decode_entities(content), Some(span));
            }
            "pre" | "syntaxhighlight" | "source" => {
                let (attrs, content) = self.tag_parts(&span, &content);
                let attrs = if name == "pre" {
                    sanitize_attributes("pre", parse_attributes(attrs))
                } else {
                    Vec::new()
                };
                let content = content.strip_prefix('\n').unwrap_or(content);
                self.b.open("pre", attrs, Some(span.clone()));
                self.b.text(&decode_entities(content), Some(span));
                self.b.close("pre");
            }
            "noinclude" | "onlyinclude" => {
                let mut flat = Vec::new();
                flatten(nodes, &mut flat);
                self.items(&flat);
            }
            "includeonly" | "section" => {}
            "ref" => self.reference(nodes, &span, &content),
            "references" => self.references(nodes, &span, &content),
            _ => self.chip(span, false),
        }
    }

    // ---- Cite --------------------------------------------------------------------

    /// `name` and `group` of a Cite tag, trimmed; an empty value is none.
    fn cite_attrs(&self, span: &Span, content: &Span) -> (Option<String>, String) {
        let (attrs, _) = self.tag_parts(span, content);
        let attrs = parse_attributes(attrs);
        let get = |k: &str| {
            attrs
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        (get("name"), get("group").unwrap_or_default())
    }

    /// `<ref>`: a note, numbered in its group, and a marker linking to it; a `name` reuses
    /// the note of that name, and the first `<ref>` of the name with text gives its text
    /// (0008 §8; 11 §1.2).
    fn reference(&mut self, nodes: &[P<'s>], span: &Span, content: &Span) {
        let (name, group) = self.cite_attrs(span, content);
        let group = self.defining.clone().unwrap_or(group);
        let given = !self.src[content.clone()].trim().is_empty();
        let text = given.then(|| self.note_text(nodes));
        let at = self
            .notes
            .iter()
            .position(|(g, _)| *g == group)
            .unwrap_or_else(|| {
                self.notes.push((group.clone(), Vec::new()));
                self.notes.len() - 1
            });
        let found = name.as_ref().and_then(|n| {
            self.notes[at]
                .1
                .iter()
                .position(|x| x.name.as_ref() == Some(n))
        });
        let i = if let Some(i) = found {
            let note = &mut self.notes[at].1[i];
            if note.text.is_none() {
                note.text = text;
            }
            i
        } else {
            self.note_key += 1;
            let list = &mut self.notes[at].1;
            list.push(Note {
                name,
                key: self.note_key,
                number: list.len() + 1,
                text,
                uses: 0,
            });
            list.len() - 1
        };
        if self.defining.is_some() {
            return;
        }
        let note = &mut self.notes[at].1[i];
        let label = if group.is_empty() {
            format!("[{}]", note.number)
        } else {
            format!("[{group} {}]", note.number)
        };
        let mut sup = Element::new(
            "sup",
            vec![
                ("id".into(), note.ref_id(note.uses)),
                ("class".into(), "reference".into()),
            ],
            Some(span.clone()),
        );
        sup.push(Element::new(
            "a",
            vec![("href".into(), format!("#{}", note.note_id()))],
            None,
        ))
        .push_text(&label);
        note.uses += 1;
        self.b.inline(sup);
    }

    /// A note's text, rendered as the page is; a single paragraph is unwrapped, as Cite
    /// renders a one-line note inline.
    fn note_text(&mut self, nodes: &[P<'s>]) -> Vec<Node> {
        let mut tree = self.sub(|l| l.blocks(nodes, false));
        if let [Node::Element(p)] = tree.as_mut_slice()
            && p.name == "p"
        {
            let mut children = std::mem::take(&mut p.children);
            if let Some(Node::Text(t)) = children.last_mut() {
                t.value = t.value.trim_end().to_string();
            }
            return children;
        }
        tree
    }

    /// `<references />`: the list of its group's notes so far, which starts the group
    /// again. Inside `<references>…</references>`, `<ref name>` gives notes their text.
    fn references(&mut self, nodes: &[P<'s>], span: &Span, content: &Span) {
        let (_, group) = self.cite_attrs(span, content);
        let saved = self.defining.replace(group.clone());
        for n in nodes {
            if matches!(n, P::Tag { name, .. } if name == "ref") {
                self.inline(n);
            }
        }
        self.defining = saved;
        let listed = match self.notes.iter().position(|(g, _)| *g == group) {
            Some(i) => self.notes.remove(i).1,
            None => Vec::new(),
        };
        let list = self.reference_list(&listed, Some(span.clone()));
        self.b.block(list);
    }

    /// The notes no `<references />` listed, each group's at the end of the page, as Cite
    /// adds them.
    pub(crate) fn remaining_references(&mut self) {
        for (_, notes) in std::mem::take(&mut self.notes) {
            if notes.iter().any(|n| n.uses > 0) {
                let list = self.reference_list(&notes, None);
                self.b.block(list);
            }
        }
    }

    fn reference_list(&self, notes: &[Note], span: Option<Span>) -> Element {
        let mut wrap = Element::new(
            "div",
            vec![("class".into(), "mw-references-wrap".into())],
            span,
        );
        let ol = wrap.push(Element::new(
            "ol",
            vec![("class".into(), "references".into())],
            None,
        ));
        for note in notes {
            let li = ol.push(Element::new(
                "li",
                vec![("id".into(), note.note_id())],
                None,
            ));
            let back = li.push(Element::new(
                "span",
                vec![("class".into(), "mw-cite-backlink".into())],
                None,
            ));
            match note.uses {
                0 => back.push_text("↑"),
                1 => back
                    .push(Element::new(
                        "a",
                        vec![("href".into(), format!("#{}", note.ref_id(0)))],
                        None,
                    ))
                    .push_text("↑"),
                n => {
                    back.push_text("↑");
                    for u in 0..n {
                        back.push_text(" ");
                        back.push(Element::new("sup", Vec::new(), None))
                            .push(Element::new(
                                "a",
                                vec![("href".into(), format!("#{}", note.ref_id(u)))],
                                None,
                            ))
                            .push_text(&backlink_label(u));
                    }
                }
            }
            li.push_text(" ");
            let text = li.push(Element::new(
                "span",
                vec![("class".into(), "reference-text".into())],
                None,
            ));
            match &note.text {
                Some(t) => text.children.clone_from(t),
                None => text
                    .push(Element::new(
                        "span",
                        vec![("class".into(), "error mw-ext-cite-error".into())],
                        None,
                    ))
                    .push_text(
                        &self
                            .cfg
                            .messages()
                            .cite_no_text
                            .replace("$1", note.name.as_deref().unwrap_or_default()),
                    ),
            }
        }
        wrap
    }

    /// A visible chip showing the source of something the subset does not render
    /// (0008 §8; 0010 §4).
    fn chip(&mut self, span: Span, template: bool) {
        let m = self.cfg.messages();
        let title = if template {
            &m.chip_template
        } else {
            &m.chip_unsupported
        };
        let kind = if template { "template" } else { "unsupported" };
        // The renderer's own classes take the configured prefix (0115 §6).
        let p = &self.cfg.source.class_prefix;
        let mut chip = Element::new(
            "span",
            vec![
                (
                    "class".into(),
                    format!("{p}chip {p}chip--wikitext {p}chip--{kind}"),
                ),
                ("title".into(), title.clone()),
            ],
            Some(span.clone()),
        );
        chip.push(Element::new("code", Vec::new(), None))
            .push_text(&self.src[span]);
        self.b.inline(chip);
    }

    // ---- links ---------------------------------------------------------------------

    fn link(&mut self, target: &'s str, text: &[P<'s>], span: Span, trail_start: usize) {
        let target_start = target.as_ptr() as usize - self.src.as_ptr() as usize;
        let target_end = target_start + target.len();
        let piped = self.src.as_bytes().get(target_end) == Some(&b'|');
        let Some(t) = parse_target(target, self.cfg, self.page) else {
            self.b.text(&self.src[span.clone()], Some(span));
            return;
        };
        if !t.leading_colon && t.title.interwiki.is_none() {
            if t.title.namespace == CATEGORY {
                self.out.categories.push(Category {
                    name: t.title.text,
                    sort_key: None,
                    span,
                });
                return;
            }
            if t.title.namespace == FILE {
                self.chip(span, false);
                return;
            }
        }
        self.out.links.push(InternalLink {
            target: t.title.clone(),
            span: span.clone(),
        });
        let label = if piped {
            None
        } else {
            self.res.info(&t.title).label
        };
        self.anchor(&t.title, span, |l| {
            let was = std::mem::replace(&mut l.in_link, true);
            if piped {
                let mut flat = Vec::new();
                flatten(text, &mut flat);
                l.items(&flat);
            } else {
                let shown = if let Some(label) = &label {
                    label.clone()
                } else {
                    let written = &l.src[target_start..target_end];
                    written
                        .strip_prefix(':')
                        .unwrap_or(written)
                        .trim()
                        .to_string()
                };
                l.b.text(&shown, None);
                let mut flat = Vec::new();
                for n in text.iter().filter(|n| n.start() >= trail_start) {
                    flatten(std::slice::from_ref(n), &mut flat);
                }
                l.items(&flat);
            }
            l.in_link = was;
        });
    }

    /// An `<a>` to a title, with `content` inside.
    fn anchor(&mut self, title: &Title, span: Span, content: impl FnOnce(&mut Self)) {
        let mut attrs: Vec<(String, String)> = Vec::new();
        let prefixed = title.prefixed(self.cfg);
        if let Some(prefix) = &title.interwiki {
            let url = self
                .cfg
                .interwiki(prefix)
                .map_or(String::new(), |iw| iw.url.clone());
            let mut encoded = html::url_encode_title(&title.text);
            if let Some(f) = &title.fragment {
                encoded.push('#');
                encoded.push_str(&escape_id(f));
            }
            attrs.push(("href".into(), url.replace("$1", &encoded)));
            attrs.push(("class".into(), "extiw".into()));
            attrs.push(("title".into(), prefixed));
        } else if title.without_fragment() == self.page.without_fragment() {
            match &title.fragment {
                Some(f) => attrs.push(("href".into(), format!("#{}", escape_id(f)))),
                None => attrs.push(("class".into(), "mw-selflink selflink".into())),
            }
        } else {
            let info = self.res.info(&title.without_fragment());
            // The marks MediaWiki's links do not carry (19 §5.10), where the site asks
            // for them: a second or later link to the same page is `{prefix}repeat`.
            let marks = self.cfg.source.link_marks;
            let repeat = marks && !self.linked.insert(title.without_fragment());
            let repeat_class = format!("{}repeat", self.cfg.source.class_prefix);
            let class = |own: Option<&str>| {
                let mut c: Vec<&str> = own.into_iter().collect();
                if repeat {
                    c.push(&repeat_class);
                }
                (!c.is_empty()).then(|| ("class".to_string(), c.join(" ")))
            };
            if info.exists {
                let mut href = self.res.url(&title.without_fragment());
                if let Some(f) = &title.fragment {
                    href.push('#');
                    href.push_str(&escape_id(f));
                }
                attrs.push(("href".into(), href));
                attrs.extend(class(info.redirect.then_some("mw-redirect")));
                // A redirect's link says where it goes.
                match info.redirect_to.filter(|_| marks && info.redirect) {
                    Some(to) => attrs.push(("title".into(), format!("{prefixed} \u{2192} {to}"))),
                    None => attrs.push(("title".into(), prefixed)),
                }
            } else {
                attrs.push((
                    "href".into(),
                    self.res.missing_url(&title.without_fragment()),
                ));
                attrs.extend(class(Some("new")));
                let tip = self
                    .cfg
                    .messages()
                    .missing_page
                    .replace("$1", &title.without_fragment().prefixed(self.cfg));
                attrs.push(("title".into(), tip));
            }
        }
        self.b.open("a", attrs, Some(span));
        content(self);
        self.b.close("a");
    }

    fn external_link(&mut self, nodes: &[P<'s>], span: Span) {
        // The URL runs to the first whitespace; the rest is the text.
        let mut url = String::new();
        let mut rest: Vec<Item<'s, '_>> = Vec::new();
        let mut in_url = true;
        let mut flat = Vec::new();
        flatten(nodes, &mut flat);
        for item in flat {
            if !in_url {
                rest.push(item);
                continue;
            }
            match item {
                Item::Text(t, s) => match t.find(char::is_whitespace) {
                    Some(i) => {
                        url.push_str(&t[..i]);
                        in_url = false;
                        let after = t[i..].trim_start();
                        if !after.is_empty() {
                            rest.push(Item::Text(after, s + t.len() - after.len()));
                        }
                    }
                    None => url.push_str(t),
                },
                Item::Node(P::CharacterEntity { character, .. }) => url.push(*character),
                other @ Item::Node(_) => {
                    in_url = false;
                    rest.push(other);
                }
            }
        }
        self.out.external_links.push(ExternalLink {
            url: url.clone(),
            span: span.clone(),
        });
        let has_text = rest
            .iter()
            .any(|i| !matches!(i, Item::Text(t, _) if t.trim().is_empty()));
        let class = if has_text {
            "external text"
        } else {
            "external autonumber"
        };
        self.b.open(
            "a",
            vec![
                ("rel".into(), "nofollow".into()),
                ("class".into(), class.into()),
                ("href".into(), url),
            ],
            Some(span),
        );
        let was = std::mem::replace(&mut self.in_link, true);
        if has_text {
            self.items(&rest);
        } else {
            self.autonumber += 1;
            self.b.text(&format!("[{}]", self.autonumber), None);
        }
        self.in_link = was;
        self.b.close("a");
    }

    /// Text, with bare URLs made links (`class="external free"`).
    fn free_links(&mut self, text: &str, span: Option<Span>) {
        let lower = text.to_lowercase();
        let mut pos = 0;
        let protocols: Vec<&str> = self
            .cfg
            .source
            .protocols
            .iter()
            .map(String::as_str)
            .filter(|p| *p != "//")
            .collect();
        let mut i = 0;
        while i < text.len() {
            if !text.is_char_boundary(i) {
                i += 1;
                continue;
            }
            let boundary = text[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_');
            let found = boundary
                .then(|| {
                    protocols
                        .iter()
                        .find(|p| lower[i..].starts_with(&p.to_lowercase()))
                })
                .flatten();
            let Some(proto) = found else {
                i += text[i..].chars().next().map_or(1, char::len_utf8);
                continue;
            };
            let after = i + proto.len();
            let mut end = after;
            for (o, c) in text[after..].char_indices() {
                if c.is_whitespace()
                    || c.is_control()
                    || matches!(c, '[' | ']' | '<' | '>' | '"' | '\u{FFFD}')
                {
                    break;
                }
                end = after + o + c.len_utf8();
            }
            let mut url = &text[i..end];
            loop {
                let trimmed = url.trim_end_matches([',', ';', '.', ':', '!', '?', '\'']);
                let trimmed = if trimmed.ends_with(')') && !trimmed.contains('(') {
                    &trimmed[..trimmed.len() - 1]
                } else {
                    trimmed
                };
                if trimmed.len() == url.len() {
                    break;
                }
                url = trimmed;
            }
            if url.len() <= proto.len() {
                i = after;
                continue;
            }
            let start_abs = span.as_ref().map(|s| s.start + i);
            self.b.text(&text[pos..i], None);
            let url_span = start_abs.map(|s| s..s + url.len());
            self.out.external_links.push(ExternalLink {
                url: url.to_string(),
                span: url_span.clone().unwrap_or(0..0),
            });
            self.b.open(
                "a",
                vec![
                    ("rel".into(), "nofollow".into()),
                    ("class".into(), "external free".into()),
                    ("href".into(), url.to_string()),
                ],
                url_span,
            );
            self.b.text(url, None);
            self.b.close("a");
            i += url.len();
            pos = i;
        }
        if pos == 0 {
            self.b.text(text, span);
        } else {
            self.b.text(&text[pos..], None);
        }
    }

    // ---- apostrophes ---------------------------------------------------------------

    fn run_length(&self, start: usize) -> usize {
        self.src[start..]
            .bytes()
            .take_while(|&b| b == b'\'')
            .count()
    }

    fn quote_events(&mut self, events: &[Quote]) {
        for e in events {
            match e {
                Quote::OpenBold => self.b.open("b", Vec::new(), None),
                Quote::OpenItalic => self.b.open("i", Vec::new(), None),
                Quote::CloseBold => self.b.close("b"),
                Quote::CloseItalic => self.b.close("i"),
            }
        }
    }

    /// Bold and italic for one line, by MediaWiki's apostrophe rules, which the parser
    /// carries (0115 §5).
    fn plan_quotes(&self, items: &[Item<'s, '_>]) -> QuotePlan {
        let mut runs = Vec::new();
        for item in items {
            if let Item::Node(n) = item {
                collect_quotes(n, &mut runs);
            }
        }
        quotes::plan_line(self.src, &runs)
    }
}

fn collect_quotes(n: &P<'_>, out: &mut Vec<(usize, quotes::Run)>) {
    if let Some(run) = quotes::run_of(n) {
        out.push(run);
        return;
    }
    match n {
        P::Link { text: children, .. }
        | P::ExternalLink {
            nodes: children, ..
        } => {
            for c in children {
                collect_quotes(c, out);
            }
        }
        P::Tag { name, nodes, .. } if matches!(name.as_ref(), "noinclude" | "onlyinclude") => {
            for c in nodes {
                collect_quotes(c, out);
            }
        }
        _ => {}
    }
}

/// Text nodes split at newlines; `noinclude` and `onlyinclude` replaced by their content
/// and `includeonly` dropped, as a page view does.
/// Cite's label for a marker's backlink: `a`…`z`, then `aa`, `ab`…
fn backlink_label(mut n: usize) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'a' + u8::try_from(n % 26).unwrap_or(0));
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

fn flatten<'a, 'n>(nodes: &'n [P<'a>], out: &mut Vec<Item<'a, 'n>>) {
    for n in nodes {
        match n {
            P::Text { value, start, .. } => {
                let mut offset = 0;
                for (k, piece) in value.split('\n').enumerate() {
                    if k > 0 {
                        out.push(Item::Text("\n", start + offset - 1));
                    }
                    if !piece.is_empty() {
                        out.push(Item::Text(piece, start + offset));
                    }
                    offset += piece.len() + 1;
                }
            }
            P::Tag { name, nodes, .. } if matches!(name.as_ref(), "noinclude" | "onlyinclude") => {
                flatten(nodes, out);
            }
            P::Tag { name, .. } if name.as_ref() == "includeonly" => {}
            other => out.push(Item::Node(other)),
        }
    }
}

fn join(a: Option<Span>, b: Span) -> Span {
    match a {
        Some(a) => a.start.min(b.start)..a.end.max(b.end),
        None => b,
    }
}
