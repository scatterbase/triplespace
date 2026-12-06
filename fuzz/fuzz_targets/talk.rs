//! The talk-page splitter over arbitrary text (22 §4.9; 0090 §1–§4, §6–§7, §9): `convert`,
//! then `attribute` without a history and with one, must return without a panic, and what
//! they return must hold together: every post's lines lie in the page, a post answers
//! another post of its thread and never itself, a collapsing post covers posts that exist,
//! a fallback holds its section or page in one post, and no two DiscussionTools IDs on a
//! page are the same.
//!
//! The history is made from the text itself, since a fuzzer's bytes are one page: three
//! revisions, each a longer prefix of the page's lines, each by the first user who signed
//! in the lines it added, so that the paths where history agrees with a signature and
//! where it does not both run.

#![no_main]

use std::collections::HashSet;

use libfuzzer_sys::fuzz_target;
use scatter_talk::{
    attribute, convert, signatures, Blame, Conversion, Markup, Options, PostKind, Revision, Site,
    Stamp, ThreadOrigin,
};

fn check(conv: &Conversion, text: &str, attributed: bool) {
    let lines = text.split('\n').count();
    if let Some(h) = &conv.header {
        assert!(h.lines.start <= h.lines.end && h.lines.end <= lines);
    }
    if conv.fallback.is_some() {
        assert_eq!(conv.threads.len(), 1);
        assert_eq!(conv.threads[0].origin, ThreadOrigin::Page);
    }
    let mut ids = HashSet::new();
    for t in &conv.threads {
        assert!(!t.posts.is_empty());
        if t.fallback.is_some() {
            assert_eq!(t.posts.len(), 1);
        }
        if let Some(line) = t.heading_line {
            assert!(line < lines);
        }
        if let Some(dt) = &t.dt {
            assert!(ids.insert(dt.id.clone()), "heading ID twice: {}", dt.id);
        }
        for (i, p) in t.posts.iter().enumerate() {
            assert!(p.lines.start <= p.lines.end && p.lines.end <= lines);
            if let Some(parent) = p.parent {
                assert!(parent < t.posts.len() && parent != i);
            }
            if let PostKind::Collapse { first, last, .. } = &p.kind {
                assert!(first <= last && *last < t.posts.len());
            }
            if let Some(dt) = &p.dt {
                assert!(ids.insert(dt.id.clone()), "ID twice: {}", dt.id);
            }
            if attributed {
                assert!(p.attribution.is_some());
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (markup, site) = (Markup::embedded(), Site::english());
    let conv = convert(text, markup, &site, &Options::default());
    check(&conv, text, false);

    let mut plain = conv.clone();
    attribute(&mut plain, text, None, "Importer", markup, &site);
    check(&plain, text, true);

    let lines: Vec<&str> = text.split('\n').collect();
    let mut blame = Blame::new(markup, &site);
    let mut from = 0;
    for step in 1..=3u64 {
        let to = lines.len() * step as usize / 3;
        let actor = lines[from..to]
            .iter()
            .find_map(|l| signatures(l, markup, &site).into_iter().next())
            .map_or_else(|| format!("Editor {step}"), |s| s.user);
        let revision = Revision {
            id: step,
            actor,
            timestamp: Stamp::from_civil(2025, 6, step as i64, 12, 0).expect("a valid date"),
        };
        blame.push(revision, &lines[..to].join("\n"));
        from = to;
    }
    let mut blamed = conv;
    attribute(&mut blamed, text, Some(&blame), "Importer", markup, &site);
    check(&blamed, text, true);
});
