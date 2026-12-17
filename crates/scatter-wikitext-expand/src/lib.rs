//! MediaWiki's preprocessor and frame expansion (0042 §4; 11 §1.4).
//!
//! **These are the first two slices.** They implement what a page view needs to
//! transclude templates, with or without arguments:
//!
//! - the preprocessor's brace matching, with `[[…]]` tracked so a `|` inside a link does
//!   not split a call;
//! - `<noinclude>`, `<includeonly>` and `<onlyinclude>`, resolved for viewing a page or
//!   for transcluding it;
//! - comments, and extension tags whose content is not wikitext, passed through
//!   untouched; the content of those the registry marks `wikitext` (Cite's `<ref>`) is
//!   expanded in the page's frame, as their extensions parse it;
//! - `{{Name}}`, `{{:Name}}` and `{{Name|a|b=c}}` transcluded through [`ExpandHost`],
//!   recursively, with loop detection and MediaWiki's limits on depth and on post-expand
//!   include size; a missing page becomes a red link to it;
//! - frames: numbered and named arguments, a named one trimmed and a later one of the
//!   same name winning, each expanded lazily in the frame of the call that gave it;
//!   `{{{name|default}}}` reads the frame, then the default, then the text as written;
//! - the newline MediaWiki puts before an expansion that starts a list, a table or a
//!   definition, so the line markup still starts a line.
//!
//! [`census`] scans a text for what it calls, with each call's registry status, for the
//! template census an import runs first (0042 §5; 10 §6).
//!
//! Everything else is left as written, for the renderer to show as a chip: variables and
//! parser functions (recognised from `docs/registry/wikitext-functions.toml`), `subst:`,
//! `msg:` and the other modifiers. The core variables and functions, ParserFunctions,
//! the parent chain `#invoke` reads, strip markers and the limit report are the later
//! slices of 11 §1.4.
//!
//! It is written from MediaWiki's documented behaviour, not translated from its PHP
//! (0042 §4). It does no I/O.

#![forbid(unsafe_code)]

// The README's example compiles and runs as a doctest (0115 §3).
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

pub mod census;
mod pst;
mod registry;

pub use pst::{Signer, pre_save_transform, signature_time};
pub use registry::Registry;

use std::collections::HashMap;

/// What a transclusion found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transcluded {
    /// The page's text.
    Found(String),
    /// No such page; its title as a link target (`Template:Name`), for the red link
    /// MediaWiki renders.
    Missing(String),
}

/// The facts expansion needs from its host (11 §1.4). This slice asks only for page text.
pub trait ExpandHost {
    /// The text of the page a call names, written as it is in the call (`cwbn`,
    /// `:Main page`, `User:Example/box`): Template is the default namespace and a leading
    /// colon means the main one, as the host's title resolver decides. `None` for a name
    /// that is not a title.
    fn transclude(&self, name: &str) -> Option<Transcluded>;

    /// The text of an interface message for `{{int:key}}`, the wiki's override where it
    /// has one (0095 §2), with `$1`… unreplaced; `None` leaves the call as written. The key
    /// is as written after `int:`, trimmed.
    fn message(&self, _key: &str) -> Option<String> {
        None
    }
}

/// MediaWiki's limit on nested transclusion (`$wgMaxTemplateDepth`).
pub const MAX_DEPTH: usize = 100;

/// MediaWiki's limit on what transclusion may add to a page, in bytes: the post-expand
/// include size, 2 MiB by default (`$wgMaxArticleSize`). Arguments let a template double
/// its output at every level, so without it a short page could expand without bound.
pub const MAX_INCLUDE_SIZE: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Viewing the page itself.
    View,
    /// Including it in another page.
    Transclude,
}

/// Expands `text` for viewing the page that holds it.
#[must_use]
pub fn expand_for_view(text: &str, host: &dyn ExpandHost) -> String {
    expand_for_view_mapped(text, host).text
}

/// Where each of a text's outermost calls (`{{…}}` and `{{{…}}}`) starts and ends, in
/// bytes, as the preprocessor matches its braces for viewing the page (0042 §4): calls
/// inside comments and extension tags are not calls, except in tags whose content is
/// wikitext (`<ref>`), and calls nested in a call are inside its range. A renderer or
/// another parser can check its own reading against it.
#[must_use]
pub fn call_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    preprocess(text, Mode::View, Registry::embedded())
        .iter()
        .filter_map(|n| match n {
            PNode::Template { at, end, .. } | PNode::Argument { at, end, .. } => Some(*at..*end),
            PNode::Text(_) => None,
        })
        .collect()
}

/// A call in the page's own text that transcluded a page (0042 §4, A22; 11 §1.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The name it was called by, as written and trimmed (`cwbn`, `:Main page`).
    pub name: String,
    /// Where its `{{` is in the page's text, in bytes.
    pub at: usize,
    /// What it expanded to, as a range of the expanded text.
    pub output: std::ops::Range<usize>,
}

/// An expansion, and where each of the page's own calls put its output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expansion {
    /// The expanded text.
    pub text: String,
    /// The calls written in the page itself, not those inside the templates they
    /// transclude, that transcluded a page; in the order written.
    pub calls: Vec<Call>,
}

/// Expands `text` for viewing the page that holds it, and maps the page's own calls to
/// their output, so a renderer can say which template drew which block.
#[must_use]
pub fn expand_for_view_mapped(text: &str, host: &dyn ExpandHost) -> Expansion {
    let registry = Registry::embedded();
    let mut e = Expander::new(host, registry);
    let nodes = preprocess(text, Mode::View, registry);
    let mut out = String::with_capacity(text.len());
    let mut calls = Vec::new();
    for n in &nodes {
        if let PNode::Template { parts, at, .. } = n {
            let start = out.len();
            if let Some(name) = e.template(n, parts, &mut out) {
                calls.push(Call {
                    name,
                    at: *at,
                    output: start..out.len(),
                });
            }
        } else {
            e.expand(std::slice::from_ref(n), &mut out);
        }
    }
    Expansion { text: out, calls }
}

// ---- the preprocessor tree ----------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum PNode {
    Text(String),
    /// `{{…}}`: the name, then the arguments; `at` is where its `{{` starts in the text
    /// it was read from.
    Template {
        parts: Vec<Vec<PNode>>,
        at: usize,
        /// Where its `}}` ends.
        end: usize,
    },
    /// `{{{…}}}`: the name, then the default; `at` and `end` as for a template.
    Argument {
        parts: Vec<Vec<PNode>>,
        at: usize,
        end: usize,
    },
}

struct Frame {
    brace: u8,
    count: usize,
    parts: Vec<Vec<PNode>>,
    /// Where its first brace is.
    start: usize,
}

impl Frame {
    fn current(&mut self) -> &mut Vec<PNode> {
        self.parts.last_mut().expect("a frame has a part")
    }
}

fn push_text(nodes: &mut Vec<PNode>, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(PNode::Text(t)) = nodes.last_mut() {
        t.push_str(s);
    } else {
        nodes.push(PNode::Text(s.to_string()));
    }
}

/// The source a frame would be if it never closed: its braces, then its parts joined by
/// `|`.
fn unwind(f: Frame, into: &mut Vec<PNode>) {
    let open = if f.brace == b'{' { "{" } else { "[" };
    push_text(into, &open.repeat(f.count));
    for (i, part) in f.parts.into_iter().enumerate() {
        if i > 0 {
            push_text(into, "|");
        }
        for n in part {
            match n {
                PNode::Text(t) => push_text(into, &t),
                other => into.push(other),
            }
        }
    }
}

/// Keeps only what `<onlyinclude>` marks, when it marks anything (transclusion only).
fn only_included(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if !lower.contains("<onlyinclude>") {
        return None;
    }
    let mut out = String::new();
    let mut rest = 0;
    while let Some(o) = lower[rest..].find("<onlyinclude>") {
        let start = rest + o + "<onlyinclude>".len();
        let end = lower[start..]
            .find("</onlyinclude>")
            .map_or(text.len(), |e| start + e);
        out.push_str(&text[start..end]);
        rest = (end + "</onlyinclude>".len()).min(text.len());
    }
    Some(out)
}

/// The tag at `i` (`<name …>`, `</name>`, `<name/>`): its name, whether it closes, and
/// its end.
fn tag_at(src: &str, i: usize) -> Option<(String, bool, bool, usize)> {
    let rest = &src[i + 1..];
    let (closing, rest) = match rest.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let name_len = rest
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    if name_len == 0 {
        return None;
    }
    let name = rest[..name_len].to_ascii_lowercase();
    let after = &rest[name_len..];
    if !after.starts_with(['>', '/', ' ', '\t', '\n']) {
        return None;
    }
    let gt = after.find('>')?;
    let self_closing = after[..gt].ends_with('/');
    let end = i + 1 + usize::from(closing) + name_len + gt + 1;
    Some((name, closing, self_closing, end))
}

/// Where the end tag `</name>` after `from` ends, case-insensitively; the end of the text
/// when there is none.
fn end_of_element(src: &str, from: usize, name: &str) -> usize {
    closing_tag_end(src, from, name).unwrap_or(src.len())
}

/// Where the closing tag of `name` after `from` ends, if there is one: `</name>` in any
/// case, with whitespace allowed before the `>` and nothing else, as MediaWiki's
/// preprocessor reads an end tag (`</ref name=x>` is not one).
fn closing_tag_end(src: &str, from: usize, name: &str) -> Option<usize> {
    closing_tag(src, from, name).map(|(_, end)| end)
}

/// Where the closing tag of `name` after `from` starts and ends, as [`closing_tag_end`]
/// reads it.
fn closing_tag(src: &str, from: usize, name: &str) -> Option<(usize, usize)> {
    let b = src.as_bytes();
    let mut position = from;
    while let Some(offset) = src.get(position..)?.find("</") {
        let at = position + offset;
        let name_end = at + 2 + name.len();
        if b.get(at + 2..name_end)
            .is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()))
        {
            let mut i = name_end;
            while matches!(b.get(i), Some(b' ' | b'\t' | b'\n')) {
                i += 1;
            }
            if b.get(i) == Some(&b'>') {
                return Some((at, i + 1));
            }
        }
        position = at + 2;
    }
    None
}

fn preprocess(text: &str, mode: Mode, registry: &Registry) -> Vec<PNode> {
    match (mode, only_included(text)) {
        (Mode::Transclude, Some(t)) => preprocess_from(&t, 0, t.len(), mode, registry),
        _ => preprocess_from(text, 0, text.len(), mode, registry),
    }
}

/// [`preprocess`] over `whole[from..to]`, positions counted in `whole`; the content of a
/// tag whose content is wikitext is read by the same call over its range.
// One state machine over the text, as the preprocessor's own is; splitting it would
// scatter the frame stack across functions.
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn preprocess_from(
    whole: &str,
    from: usize,
    to: usize,
    mode: Mode,
    registry: &Registry,
) -> Vec<PNode> {
    let src = &whole[..to];
    let b = src.as_bytes();
    let mut root: Vec<PNode> = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut i = from;
    let mut text_start = from;

    macro_rules! target {
        () => {
            match stack.last_mut() {
                Some(f) => f.current(),
                None => &mut root,
            }
        };
    }
    macro_rules! flush {
        ($to:expr) => {
            if text_start < $to {
                let piece = &src[text_start..$to];
                push_text(target!(), piece);
            }
        };
    }

    let mut unclosed: std::collections::HashSet<String> = std::collections::HashSet::new();
    while i < b.len() {
        let c = b[i];
        if c == b'<' {
            if src[i..].starts_with("<!--") {
                let end = src[i + 4..]
                    .find("-->")
                    .map_or(src.len(), |e| i + 4 + e + 3);
                i = end;
                continue;
            }
            if let Some((name, closing, self_closing, end)) = tag_at(src, i) {
                match (name.as_str(), mode) {
                    ("includeonly", Mode::View) if !closing => {
                        flush!(i);
                        i = if self_closing {
                            end
                        } else {
                            end_of_element(src, end, "includeonly")
                        };
                        text_start = i;
                        continue;
                    }
                    ("noinclude", Mode::Transclude) if !closing => {
                        flush!(i);
                        i = if self_closing {
                            end
                        } else {
                            end_of_element(src, end, "noinclude")
                        };
                        text_start = i;
                        continue;
                    }
                    ("includeonly" | "noinclude" | "onlyinclude", _) => {
                        flush!(i);
                        i = end;
                        text_start = i;
                        continue;
                    }
                    (n, _) if !closing && registry.is_extension_tag(n) => {
                        // Its content is the extension's, never expanded. With no closing
                        // tag the start tag is text and the scan goes on after it, as
                        // MediaWiki's preprocessor does (only the inclusion tags above run
                        // to the end); a name found unclosed once is unclosed from then
                        // on, which keeps `<nowiki><nowiki>…` linear.
                        if self_closing || unclosed.contains(n) {
                            i = end;
                        } else if let Some((close_at, close)) = closing_tag(src, end, n) {
                            if registry.expands_content(n) {
                                // Its extension parses the content as wikitext in this
                                // frame (Cite's `<ref>`): the tags stay text around it.
                                flush!(end);
                                let inner = preprocess_from(src, end, close_at, mode, registry);
                                let target = target!();
                                for node in inner {
                                    match node {
                                        PNode::Text(t) => push_text(target, &t),
                                        other => target.push(other),
                                    }
                                }
                                text_start = close_at;
                            }
                            i = close;
                        } else {
                            unclosed.insert(n.to_string());
                            i = end;
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            i += 1;
            continue;
        }
        if (c == b'{' || c == b'[') && b.get(i + 1) == Some(&c) {
            let n = b[i..].iter().take_while(|&&x| x == c).count();
            flush!(i);
            stack.push(Frame {
                brace: c,
                count: n,
                parts: vec![Vec::new()],
                start: i,
            });
            i += n;
            text_start = i;
            continue;
        }
        if c == b'|' && !stack.is_empty() {
            flush!(i);
            if let Some(f) = stack.last_mut() {
                if f.brace == b'{' {
                    f.parts.push(Vec::new());
                } else {
                    f.current().push(PNode::Text("|".into()));
                }
            }
            i += 1;
            text_start = i;
            continue;
        }
        if c == b']' && stack.last().is_some_and(|f| f.brace == b'[') && b.get(i + 1) == Some(&b']')
        {
            flush!(i);
            let mut f = stack.pop().expect("checked");
            let open_extra = f.count.saturating_sub(2);
            f.count = 2;
            let parent = target!();
            push_text(parent, &"[".repeat(open_extra));
            unwind(f, parent);
            push_text(parent, "]]");
            i += 2;
            text_start = i;
            continue;
        }
        if c == b'}' && stack.last().is_some_and(|f| f.brace == b'{') {
            let mut m = b[i..].iter().take_while(|&&x| x == b'}').count();
            flush!(i);
            let mut pos = i;
            while m >= 2 && stack.last().is_some_and(|f| f.brace == b'{') {
                let mut f = stack.pop().expect("checked");
                let matching = f.count.min(m).min(3);
                if matching < 2 {
                    stack.push(f);
                    break;
                }
                f.count -= matching;
                let close_end = pos + matching;
                let parts = std::mem::take(&mut f.parts);
                // The innermost braces close: this element starts after those left open.
                let node = if matching == 3 {
                    PNode::Argument {
                        parts,
                        at: f.start + f.count,
                        end: close_end,
                    }
                } else {
                    PNode::Template {
                        parts,
                        at: f.start + f.count,
                        end: close_end,
                    }
                };
                m -= matching;
                pos = close_end;
                if f.count >= 2 {
                    // The braces left open start a new element holding this one.
                    f.parts = vec![vec![node]];
                    stack.push(f);
                } else {
                    let parent = target!();
                    push_text(parent, &"{".repeat(f.count));
                    parent.push(node);
                }
            }
            if pos == i {
                // A lone `}` closes nothing and is text. Without this the scan did not
                // move, and `{{}` looped for ever.
                text_start = i;
                i += 1;
                continue;
            }
            i = pos;
            text_start = i;
            continue;
        }
        i += 1;
    }
    flush!(b.len());
    while let Some(f) = stack.pop() {
        let parent = target!();
        unwind(f, parent);
    }
    root
}

/// A node as text again: what is left unexpanded is written as the view sees it, with
/// `<includeonly>` and the other inclusion tags already resolved.
fn write_source(n: &PNode, out: &mut String) {
    let (open, close, parts) = match n {
        PNode::Text(t) => {
            out.push_str(t);
            return;
        }
        PNode::Template { parts, .. } => ("{{", "}}", parts),
        PNode::Argument { parts, .. } => ("{{{", "}}}", parts),
    };
    out.push_str(open);
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push('|');
        }
        for c in part {
            write_source(c, out);
        }
    }
    out.push_str(close);
}

// ---- expansion ----------------------------------------------------------------------

/// One argument of a call, as the caller wrote it: expanded lazily, in the caller's
/// frame, the first time the template reads it (11 §1.4).
struct Arg {
    value: Vec<PNode>,
    /// Named arguments are trimmed; numbered ones keep their whitespace, as MediaWiki's.
    trim: bool,
    /// The frame the call was written in, which its value is expanded in.
    caller: usize,
}

/// A call's arguments, by name: `1`, `2`… for the numbered ones.
#[derive(Default)]
struct ArgFrame {
    args: HashMap<String, Arg>,
    /// Each argument's value once read.
    expanded: HashMap<String, String>,
    /// The template the call transcluded, as it was called.
    name: String,
    /// The frame the call was written in. A loop is a template in this chain: an argument
    /// is expanded in its caller's frame, so `{{a|{{a|x}}}}` is no loop.
    parent: usize,
}

struct Expander<'h> {
    host: &'h dyn ExpandHost,
    registry: &'static Registry,
    stack: Vec<String>,
    /// The frames of the calls being expanded; the first is the page's own, which has no
    /// arguments.
    frames: Vec<ArgFrame>,
    /// The frame `{{{…}}}` reads now.
    current: usize,
    /// What transclusion has added so far, against [`MAX_INCLUDE_SIZE`].
    included: usize,
}

/// A call's parts after its name as arguments (0042 §4; 11 §1.4): a part with `=` in its
/// own text, outside any call in it, is named by what is before the first one, trimmed;
/// any other is numbered, counting only those. A later argument of the same name wins.
fn arguments(parts: &[Vec<PNode>], caller: usize) -> Vec<(Vec<PNode>, Arg)> {
    let mut out = Vec::new();
    let mut number = 0;
    for part in parts {
        // A link's text is flattened into the part's text: its `=` is the link's.
        let mut links = 0usize;
        let split = part.iter().enumerate().find_map(|(i, n)| match n {
            PNode::Text(t) => {
                let b = t.as_bytes();
                let mut j = 0;
                while j < b.len() {
                    match b[j] {
                        b'[' if b.get(j + 1) == Some(&b'[') => {
                            links += 1;
                            j += 2;
                            continue;
                        }
                        b']' if b.get(j + 1) == Some(&b']') && links > 0 => {
                            links -= 1;
                            j += 2;
                            continue;
                        }
                        b'=' if links == 0 => return Some((i, j)),
                        _ => {}
                    }
                    j += 1;
                }
                None
            }
            _ => None,
        });
        if let Some((i, at)) = split {
            let mut name = part[..i].to_vec();
            let mut value = Vec::new();
            if let PNode::Text(t) = &part[i] {
                push_text(&mut name, &t[..at]);
                push_text(&mut value, &t[at + 1..]);
            }
            value.extend_from_slice(&part[i + 1..]);
            out.push((
                name,
                Arg {
                    value,
                    trim: true,
                    caller,
                },
            ));
        } else {
            number += 1;
            out.push((
                vec![PNode::Text(number.to_string())],
                Arg {
                    value: part.clone(),
                    trim: false,
                    caller,
                },
            ));
        }
    }
    out
}

impl<'h> Expander<'h> {
    fn new(host: &'h dyn ExpandHost, registry: &'static Registry) -> Self {
        Self {
            host,
            registry,
            stack: Vec::new(),
            frames: vec![ArgFrame::default()],
            current: 0,
            included: 0,
        }
    }

    /// The value of argument `name` in the current frame, expanded in its caller's.
    fn argument(&mut self, name: &str) -> Option<String> {
        let frame = self.current;
        if let Some(v) = self.frames[frame].expanded.get(name) {
            return Some(v.clone());
        }
        let arg = self.frames[frame].args.get(name)?;
        let (value, trim, caller) = (arg.value.clone(), arg.trim, arg.caller);
        let saved = std::mem::replace(&mut self.current, caller);
        let mut v = String::new();
        self.expand(&value, &mut v);
        self.current = saved;
        let v = if trim { v.trim().to_string() } else { v };
        self.frames[frame]
            .expanded
            .insert(name.to_string(), v.clone());
        Some(v)
    }

    fn expand(&mut self, nodes: &[PNode], out: &mut String) {
        for n in nodes {
            match n {
                PNode::Text(t) => out.push_str(t),
                PNode::Argument { parts, .. } => {
                    let mut name = String::new();
                    self.expand(&parts[0], &mut name);
                    match self.argument(name.trim()) {
                        Some(v) => out.push_str(&v),
                        // Not given: the default, or the text as written.
                        None => match parts.get(1) {
                            Some(default) => self.expand(default, out),
                            None => write_source(n, out),
                        },
                    }
                }
                PNode::Template { parts, .. } => {
                    self.template(n, parts, out);
                }
            }
        }
    }

    /// Expands a call into `out`; the name it was called by when it transcluded a page,
    /// which [`expand_for_view_mapped`] records.
    fn template(&mut self, node: &PNode, parts: &[Vec<PNode>], out: &mut String) -> Option<String> {
        let mut name = String::new();
        self.expand(&parts[0], &mut name);
        let name = name.trim();
        if let Some(key) = name
            .split_once(':')
            .filter(|(m, _)| m.trim().eq_ignore_ascii_case("int"))
            .map(|(_, k)| k.trim())
        {
            self.message(node, key, &parts[1..], out);
            return None;
        }
        if name.is_empty() || self.registry.is_magic(name) {
            write_source(node, out);
            return None;
        }
        let Some(found) = self.host.transclude(name) else {
            write_source(node, out);
            return None;
        };
        match found {
            Transcluded::Missing(title) => {
                out.push_str("[[:");
                out.push_str(&title);
                out.push_str("]]");
                None
            }
            Transcluded::Found(text) => {
                let key = name.to_string();
                let mut depth = 0;
                let mut f = self.current;
                let mut looped = false;
                while f != 0 {
                    looped |= self.frames[f].name == key;
                    depth += 1;
                    f = self.frames[f].parent;
                }
                if looped {
                    out.push_str("<span class=\"error\">Template loop detected: [[");
                    out.push_str(name);
                    out.push_str("]]</span>");
                    return None;
                }
                if depth >= MAX_DEPTH {
                    out.push_str(
                        "<span class=\"error\">Template recursion depth limit exceeded</span>",
                    );
                    return None;
                }
                // The call's frame: its arguments, read in the frame it was written in.
                let mut frame = ArgFrame {
                    name: key,
                    parent: self.current,
                    ..ArgFrame::default()
                };
                for (name_nodes, arg) in arguments(&parts[1..], self.current) {
                    let mut name = String::new();
                    self.expand(&name_nodes, &mut name);
                    frame.args.insert(name.trim().to_string(), arg);
                }
                self.frames.push(frame);
                let saved = std::mem::replace(&mut self.current, self.frames.len() - 1);
                let nodes = preprocess(&text, Mode::Transclude, self.registry);
                let mut expanded = String::new();
                self.expand(&nodes, &mut expanded);
                self.current = saved;
                self.frames.pop();
                // Over the post-expand include size the call adds nothing more and stays
                // as written, as MediaWiki leaves a call it no longer includes.
                if self.included + expanded.len() > MAX_INCLUDE_SIZE {
                    write_source(node, out);
                    return None;
                }
                self.included += expanded.len();
                // Line markup at the start of an expansion still starts a line.
                if (expanded.starts_with(['*', '#', ':', ';']) || expanded.starts_with("{|"))
                    && !out.is_empty()
                    && !out.ends_with('\n')
                {
                    out.push('\n');
                }
                out.push_str(&expanded);
                Some(name.to_string())
            }
        }
    }
}

impl Expander<'_> {
    /// `{{int:key|arg|…}}`: the host's message with `$1`… replaced by the expanded
    /// arguments, itself expanded as transcluded text; left as written where the host has
    /// none or the key is empty.
    fn message(&mut self, node: &PNode, key: &str, args: &[Vec<PNode>], out: &mut String) {
        let Some(text) = (!key.is_empty()).then(|| self.host.message(key)).flatten() else {
            write_source(node, out);
            return;
        };
        let guard = format!("int:{key}");
        if self.stack.contains(&guard) || self.stack.len() >= MAX_DEPTH {
            write_source(node, out);
            return;
        }
        let mut text = text;
        let values: Vec<String> = args
            .iter()
            .map(|a| {
                let mut v = String::new();
                self.expand(a, &mut v);
                v
            })
            .collect();
        for (i, v) in values.iter().enumerate().rev() {
            text = text.replace(&format!("${}", i + 1), v);
        }
        self.stack.push(guard);
        let nodes = preprocess(&text, Mode::Transclude, self.registry);
        self.expand(&nodes, out);
        self.stack.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Host(HashMap<&'static str, &'static str>);

    impl ExpandHost for Host {
        fn transclude(&self, name: &str) -> Option<Transcluded> {
            let mut t = name.trim().replace('_', " ");
            if let Some(first) = t.get(..1) {
                t = first.to_uppercase() + &t[1..];
            }
            let title = format!("Template:{t}");
            Some(match self.0.get(t.as_str()) {
                Some(text) => Transcluded::Found((*text).to_string()),
                None => Transcluded::Missing(title),
            })
        }
    }

    fn host() -> Host {
        Host(HashMap::from([
            (
                "Cwbn",
                "<div>footer</div><noinclude>[[Category:Templates]]</noinclude>",
            ),
            ("Only", "outside<onlyinclude>inside</onlyinclude>after"),
            (
                "Inc",
                "<includeonly>shown</includeonly><noinclude>doc</noinclude>",
            ),
            ("List", "* a\n* b"),
            ("Loop", "x{{loop}}"),
            ("Arg", "[{{{1|one}}}] [{{{name}}}]"),
            ("Nested", "<{{cwbn}}>"),
        ]))
    }

    fn x(s: &str) -> String {
        expand_for_view(s, &host())
    }

    /// A lone `}` inside an open call is text (0042 §4: random input must terminate,
    /// 22 §4.9). `{{}` looped for ever before 0.1.1.
    #[test]
    fn lone_closing_brace() {
        assert_eq!(x("{{}"), "{{}");
        assert_eq!(x("{{a}"), "{{a}");
        assert_eq!(x("a{{}b}}c"), "a[[:Template:}b]]c");
        assert_eq!(x("{{{}"), "{{{}");
        // Every short text over the brace alphabet terminates.
        let pieces = ["{", "}", "[", "]", "|", "a", "\n"];
        let mut stack = vec![String::new()];
        while let Some(s) = stack.pop() {
            let _ = x(&s);
            if s.len() < 6 {
                for p in pieces {
                    stack.push(format!("{s}{p}"));
                }
            }
        }
    }

    #[test]
    fn transclusion() {
        assert_eq!(x("a {{cwbn}} b"), "a <div>footer</div> b");
        assert_eq!(x("{{only}}"), "inside");
        assert_eq!(x("{{inc}}"), "shown");
        assert_eq!(x("{{nested}}"), "<<div>footer</div>>");
        assert_eq!(x("{{nothere}}"), "[[:Template:Nothere]]");
    }

    #[test]
    fn viewing_the_page_itself() {
        assert_eq!(
            x("<includeonly>hidden</includeonly><noinclude>shown</noinclude>"),
            "shown"
        );
        assert_eq!(x("<onlyinclude>a</onlyinclude>b"), "ab");
        // Comments stay for the renderer, which drops them; their content is not expanded.
        assert_eq!(x("x<!-- {{cwbn}} -->y"), "x<!-- {{cwbn}} -->y");
    }

    #[test]
    fn left_as_written() {
        assert_eq!(
            x("{{cwbn|x}}"),
            "<div>footer</div>",
            "an argument the template does not read changes nothing"
        );
        assert_eq!(
            x("{{REVISIONUSER}} {{#if:a|b}} {{subst:cwbn}} {{lc:X}}"),
            "{{REVISIONUSER}} {{#if:a|b}} {{subst:cwbn}} {{lc:X}}"
        );
        assert_eq!(
            x("<nowiki>{{cwbn}}</nowiki> <pre>{{cwbn}}</pre>"),
            "<nowiki>{{cwbn}}</nowiki> <pre>{{cwbn}}</pre>"
        );
        assert_eq!(x("{{unclosed"), "{{unclosed");
        // A missing template called with arguments is a red link, as without them.
        assert_eq!(x("}} {{a|[[b|c]]}}"), "}} [[:Template:A]]");
    }

    #[test]
    fn arguments_without_a_frame() {
        assert_eq!(x("{{arg}}"), "[one] [{{{name}}}]");
        assert_eq!(x("{{{x|d}}}"), "d");
    }

    /// The templates of the frame tests: FamilySearch's shapes, and calls passing their
    /// arguments on.
    fn frames() -> Host {
        Host(HashMap::from([
            ("Arg", "[{{{1|one}}}] [{{{name}}}]"),
            (
                "RecordSearch",
                "[https://www.familysearch.org/search/collection/{{{1}}} {{{2|Collection {{{1}}}}}}]",
            ),
            (
                "FSC",
                "[https://www.familysearch.org/search/catalog/{{{1}}} {{{disp|{{{1}}}}}}]",
            ),
            ("Pass", "{{arg|{{{1}}}|name={{{n|none}}}}}"),
            ("Twice", "{{{1}}}{{{1}}}"),
            ("Show", "<{{{1}}}>"),
            ("Double", "{{twice|{{{1}}}}}"),
            (
                "Grow",
                "{{double|{{double|{{double|{{double|{{{1}}}}}}}}}}}",
            ),
        ]))
    }

    // 0042 §4; 11 §1.4: frames with numbered and named arguments, and defaults.
    #[test]
    fn frames_carry_numbered_and_named_arguments() {
        let e = |s: &str| expand_for_view(s, &frames());
        assert_eq!(e("{{arg|x|name=y}}"), "[x] [y]");
        assert_eq!(e("{{arg}}"), "[one] [{{{name}}}]", "defaults, as before");
        // A numbered argument keeps its whitespace; a named one is trimmed.
        assert_eq!(e("{{arg| x | name = y }}"), "[ x ] [y]");
        // Numbers count only the unnamed parts; `1=` names the first, and a later one wins.
        assert_eq!(e("{{arg|name=y|x}}"), "[x] [y]");
        assert_eq!(e("{{arg|1=a|b}}"), "[b] [{{{name}}}]");
        assert_eq!(e("{{arg|a|1=b}}"), "[b] [{{{name}}}]");
        // An empty argument is given: the default is for one not given at all.
        assert_eq!(e("{{arg||name=}}"), "[] []");
        // `=` inside a link or a call in the part does not name it.
        assert_eq!(e("{{arg|[[a|b=c]]}}"), "[[[a|b=c]]] [{{{name}}}]");
        assert_eq!(e("{{show|{{arg|name=z}}}}"), "<[one] [z]>");
    }

    // FamilySearch Research Wiki calls, as the demo's slice writes them (SCA-639).
    #[test]
    fn familysearch_calls_expand() {
        let e = |s: &str| expand_for_view(s, &frames());
        assert_eq!(
            e("{{RecordSearch|1804886|Ireland Tithe Applotment Books, 1814-1855}}"),
            "[https://www.familysearch.org/search/collection/1804886 Ireland Tithe Applotment Books, 1814-1855]"
        );
        assert_eq!(
            e("{{RecordSearch|1804886}}"),
            "[https://www.familysearch.org/search/collection/1804886 Collection 1804886]",
            "a default reading another argument"
        );
        assert_eq!(
            e("{{FSC|1144379|item|disp=Landed estates rentals, 1850-1885}}"),
            "[https://www.familysearch.org/search/catalog/1144379 Landed estates rentals, 1850-1885]"
        );
    }

    // An argument is expanded in the frame of the call that gave it, not the one reading it.
    #[test]
    fn arguments_are_read_in_the_caller_s_frame() {
        let e = |s: &str| expand_for_view(s, &frames());
        assert_eq!(e("{{pass|p}}"), "[p] [none]");
        assert_eq!(e("{{pass|p|n=q}}"), "[p] [q]");
        assert_eq!(
            e("{{pass}}"),
            "[{{{1}}}] [none]",
            "not given anywhere: as written"
        );
        assert_eq!(e("{{double|ab}}"), "abab");
        // A template in its own argument is no loop: the argument is read in the caller's
        // frame, where the template is not yet being expanded.
        assert_eq!(e("{{show|{{show|a}}}}"), "<<a>>");
    }

    // A tag whose extension parses its content as wikitext in the page's frame (Cite's
    // `<ref>`, by the registry's `wikitext`) has its calls expanded, and its arguments read;
    // any other extension tag's content stays as written (11 §2.1).
    #[test]
    fn wikitext_tags_are_expanded_inside() {
        let e = |s: &str| expand_for_view(s, &frames());
        assert_eq!(
            e("a<ref name=\"x\">{{FSC|1|disp=Book}}</ref> b"),
            "a<ref name=\"x\">[https://www.familysearch.org/search/catalog/1 Book]</ref> b"
        );
        assert_eq!(
            e("<ref>{{arg|{{{x|d}}}}}</ref>"),
            "<ref>[d] [{{{name}}}]</ref>"
        );
        assert_eq!(e("<poem>{{show|p}}</poem>"), "<poem><p></poem>");
        assert_eq!(
            e("<nowiki>{{show|p}}</nowiki><pre>{{show|p}}</pre>"),
            "<nowiki>{{show|p}}</nowiki><pre>{{show|p}}</pre>"
        );
        assert_eq!(
            e("<ref name=a/>{{show|p}}"),
            "<ref name=a/><p>",
            "self-closing"
        );
        assert_eq!(
            e("<ref>{{show|p}}"),
            "<ref><p>",
            "unclosed: text, then read on"
        );
        // In a template, a ref's calls read the template's arguments.
        let host = Host(HashMap::from([("Cite", "x<ref>{{{1}}}</ref>")]));
        assert_eq!(expand_for_view("{{cite|note}}", &host), "x<ref>note</ref>");
        // Mapped calls inside a ref keep their place in the page's text.
        let text = "ab<ref>{{show|p}}</ref>";
        let m = expand_for_view_mapped(text, &frames());
        assert_eq!(m.calls.len(), 1);
        assert_eq!(m.calls[0].at, text.find("{{show").unwrap());
    }

    // MediaWiki's post-expand include size: a call whose output would pass it is left as
    // written, and the page still renders. `grow` doubles its argument four times, to twice
    // the limit; a smaller argument is expanded.
    #[test]
    fn included_output_is_limited() {
        let seed = "x".repeat(MAX_INCLUDE_SIZE / 8);
        let page = format!("{{{{grow|{seed}}}}}");
        assert_eq!(expand_for_view(&page, &frames()), page);
        let page = format!("a {{{{grow|{}}}}} b", "x".repeat(1024));
        assert_eq!(
            expand_for_view(&page, &frames()),
            format!("a {} b", "x".repeat(16 * 1024))
        );
    }

    #[test]
    fn lists_start_a_line_and_loops_stop() {
        assert_eq!(x("text {{list}}"), "text \n* a\n* b");
        assert!(x("{{loop}}").contains("Template loop detected"));
    }

    #[test]
    fn braces() {
        assert_eq!(x("{{{cwbn}}}"), "{{{cwbn}}}");
    }

    struct Messages;

    impl ExpandHost for Messages {
        fn transclude(&self, name: &str) -> Option<Transcluded> {
            (name == "who").then(|| Transcluded::Found("Ann".into()))
        }
        fn message(&self, key: &str) -> Option<String> {
            match key {
                "welcome" => Some("Welcome, $1, to $2!".into()),
                "self" => Some("{{int:self}}".into()),
                "sig" => Some("by {{who}}".into()),
                _ => None,
            }
        }
    }

    #[test]
    fn int_reads_the_host_s_messages() {
        let e = |s: &str| expand_for_view(s, &Messages);
        assert_eq!(e("{{int:welcome|Bob|{{who}}}}"), "Welcome, Bob, to Ann!");
        assert_eq!(e("{{ INT: welcome |x}}"), "Welcome, x, to $2!");
        assert_eq!(e("{{int:sig}}"), "by Ann");
        assert_eq!(
            e("{{int:nope}}"),
            "{{int:nope}}",
            "left for the renderer's chip"
        );
        assert_eq!(e("{{int:}}"), "{{int:}}");
        assert_eq!(e("{{int:self}}"), "{{int:self}}", "no loop");
        // A host without messages leaves every call as written, as before.
        assert_eq!(
            expand_for_view("{{int:welcome}}", &host()),
            "{{int:welcome}}"
        );
    }

    // 0042 §4: the page's own calls are mapped to their output, so a renderer can mark
    // which template drew which block.
    #[test]
    fn the_page_s_own_calls_are_mapped_to_their_output() {
        let text = "Intro\n{{cwbn}}\nText {{ Nested }} {{missing}} {{#if:x|y}} {{list}}";
        let e = expand_for_view_mapped(text, &host());
        assert_eq!(e.text, expand_for_view(text, &host()));
        let names: Vec<&str> = e.calls.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            ["cwbn", "Nested", "list"],
            "found pages only, not the inner call"
        );
        assert_eq!(e.calls[0].at, text.find("{{cwbn").unwrap());
        assert_eq!(&e.text[e.calls[0].output.clone()], "<div>footer</div>");
        assert_eq!(e.calls[1].at, text.find("{{ Nested").unwrap());
        assert_eq!(&e.text[e.calls[1].output.clone()], "<<div>footer</div>>");
        // A list starts a line: the newline put before it is part of the call's output.
        assert_eq!(&e.text[e.calls[2].output.clone()], "\n* a\n* b");
        // Braces left open around a call: it starts after them.
        let e = expand_for_view_mapped("{{{{cwbn}}", &host());
        assert_eq!(e.calls.iter().map(|c| c.at).collect::<Vec<_>>(), [2]);
    }
}
