//! The layout of an L1 key (0119 §6; 03 §9.4): `c{epoch}:{tenant}:{key}`.
//!
//! `{epoch}` is the instance-wide cache epoch ([`crate::epoch`]), so a key written before
//! a projection rebuild never matches a body after it. `{tenant}` is the tenant's slug for
//! a tenant-specific value and empty for a shared one (`c7::e:Q42:…`), so that one pattern
//! finds an ID's keys across tenants. `{key}` is one of the keys of 03 §12.1. The keys of
//! 03 §12.3, which are not caches, carry neither prefix.

use std::fmt;

use scatter_wikibase_model::id::EntityId;
use sha2::{Digest as _, Sha256};
use triplespace_cache_control::Tag;

/// An L1 key (03 §9.12): `c{epoch}:{tenant}:{key}`, made only by its family's builder
/// below, from typed parts, or read back from the store by a scan. [`crate::L1`] reads
/// and writes under nothing else, so a key composed as a string by its caller does not
/// compile.
// implements 0127 §3 (A6)
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(String);

impl Key {
    /// The key as Valkey holds it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A key the store itself gave, by a scan.
    pub(crate) fn stored(key: String) -> Self {
        Self(key)
    }

    /// `c{epoch}:{tenant}:{family}` and then each part after a `:`; `tenant` `None` for a
    /// shared value.
    fn of(epoch: i64, tenant: Option<&str>, family: Family, parts: &[&str]) -> Self {
        let mut k = format!(
            "c{epoch}:{}:{}",
            tenant.unwrap_or_default(),
            family.prefix()
        );
        for part in parts {
            k.push(':');
            k.push_str(part);
        }
        Self(k)
    }

    /// `e:` on the shared view, for every tenant with no row of its own for the entity:
    /// `c{epoch}::e:{id}:{gen}:-:{ver}`.
    #[must_use]
    pub fn entity_shared(epoch: i64, id: &EntityId, generation: &Generation, ver: &Ver) -> Self {
        Self::of(
            epoch,
            None,
            Family::Entity,
            &[
                &escape(id.as_str()),
                &generation.0,
                &Vis::shared().0,
                &ver.0,
            ],
        )
    }

    /// `e:` on a tenant: `c{epoch}:{tenant}:e:{id}:{gen}:{vis}:{ver}`.
    #[must_use]
    pub fn entity(
        epoch: i64,
        tenant: &str,
        id: &EntityId,
        generation: &Generation,
        vis: &Vis,
        ver: &Ver,
    ) -> Self {
        Self::of(
            epoch,
            Some(tenant),
            Family::Entity,
            &[&escape(id.as_str()), &generation.0, &vis.0, &ver.0],
        )
    }

    /// `prov:`, always a tenant's: `…:prov:{id}:{gen}:{vis}:{ver}:{standing}`, `standing`
    /// hashing what can change with no new version.
    #[must_use]
    pub fn provenance(
        epoch: i64,
        tenant: &str,
        id: &EntityId,
        generation: &Generation,
        vis: &Vis,
        ver: &Ver,
        standing: &Hashed,
    ) -> Self {
        Self::of(
            epoch,
            Some(tenant),
            Family::Provenance,
            &[
                &escape(id.as_str()),
                &generation.0,
                &vis.0,
                &ver.0,
                &standing.0,
            ],
        )
    }

    /// `d:`, a record of an entity's history: `…:d:{partition}:{offset}:{id}:{gen}:{vis}`.
    /// A record never changes, so the key names no version.
    #[must_use]
    pub fn diff(
        epoch: i64,
        tenant: &str,
        record: (u64, u64),
        id: &EntityId,
        generation: &Generation,
        vis: &Vis,
    ) -> Self {
        Self::of(
            epoch,
            Some(tenant),
            Family::Diff,
            &[
                &record.0.to_string(),
                &record.1.to_string(),
                &escape(id.as_str()),
                &generation.0,
                &vis.0,
            ],
        )
    }

    /// `t:`, the shared row's terms in one language: `c{epoch}::t:{lang}:{id}:{gen}:-:{ver}`.
    #[must_use]
    pub fn terms(
        epoch: i64,
        lang: &Segment,
        id: &EntityId,
        generation: &Generation,
        ver: &Ver,
    ) -> Self {
        Self::of(
            epoch,
            None,
            Family::Terms,
            &[
                &lang.0,
                &escape(id.as_str()),
                &generation.0,
                &Vis::shared().0,
                &ver.0,
            ],
        )
    }

    /// `th:`, a thread by its page and latest revision: `…:th:{page}:{gen}:{vis}:{revid}`.
    #[must_use]
    pub fn thread(
        epoch: i64,
        tenant: &str,
        page: u64,
        generation: &Generation,
        vis: &Vis,
        revid: u64,
    ) -> Self {
        Self::of(
            epoch,
            Some(tenant),
            Family::Thread,
            &[&page.to_string(), &generation.0, &vis.0, &revid.to_string()],
        )
    }

    /// `tp:`, a talk page's listing of threads: `…:tp:{page}:{gen}:{vis}:{listing}`,
    /// `listing` the listing version as the database gave it.
    #[must_use]
    pub fn thread_listing(
        epoch: i64,
        tenant: &str,
        page: u64,
        generation: &Generation,
        vis: &Vis,
        listing: &Segment,
    ) -> Self {
        Self::of(
            epoch,
            Some(tenant),
            Family::ThreadListing,
            &[&page.to_string(), &generation.0, &vis.0, &listing.0],
        )
    }

    /// `sug:`, a suggestion list: `…:sug:{lang}:{kinds}:{vis}:{q}`. It names no subject and
    /// so no generation; `vis` is the reader's index ([`Vis::index`]).
    #[must_use]
    pub fn suggestions(
        epoch: i64,
        tenant: &str,
        lang: &Segment,
        kinds: &Segment,
        vis: &Vis,
        q: &Segment,
    ) -> Self {
        Self::of(
            epoch,
            Some(tenant),
            Family::Suggestions,
            &[&lang.0, &kinds.0, &vis.0, &q.0],
        )
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::ops::Deref for Key {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Vis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Free text as one segment of a key, whatever it holds: `%` and `:` percent-encoded
/// (`%25`, `%3A`), once, by this constructor, so that a `:` in free text never splits it
/// into two segments and two segment lists never make one key, then the glob
/// metacharacters [`escape`]d, so that a pattern over the key's other segments matches it
/// only as itself (03 §12.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment(String);

impl Segment {
    /// `text` as one segment.
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self(escape(&text.replace('%', "%25").replace(':', "%3A")))
    }

    /// The segment as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A hashed segment: 16 hex digits of the SHA-256 of its text and nothing else, the same
/// on every server and every Rust release, so that a key written by one server is the key
/// another reads (0119 A11; 03 §12.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashed(String);

impl Hashed {
    /// The hash of `text`.
    #[must_use]
    pub fn of(text: &str) -> Self {
        let digest = Sha256::digest(text.as_bytes());
        Self(digest[..8].iter().fold(String::new(), |mut out, b| {
            use fmt::Write as _;
            let _ = write!(out, "{b:02x}");
            out
        }))
    }

    /// The 16 hex digits.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The `{vis}` segment (03 §9.4): what the value under a key was computed for. It is made
/// by the viewer (09 §9.2; `l1_vis` of `triplespace-api-action`), from a visibility set or
/// a reader's index, and by nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vis(String);

impl Vis {
    /// The public form on a shared key, `-`: a shared row is under no tenant's namespace.
    #[must_use]
    pub fn shared() -> Self {
        Self("-".to_string())
    }

    /// The public form on a tenant's key, `-{epoch}`, under the tenant's visibility epoch, or
    /// its L0 epoch where the family's value holds more than its key names (03 §9.4).
    #[must_use]
    pub fn public(epoch: i64) -> Self {
        Self(format!("-{epoch}"))
    }

    /// A non-empty visibility set's: `v` and the hash of its sorted group names (`groups`,
    /// the set's own key) with `epoch`, where the key has one.
    #[must_use]
    pub fn set(groups: &str, epoch: Option<i64>) -> Self {
        let epoch = epoch.map_or(String::new(), |e| e.to_string());
        Self(format!("v{}", Hashed::of(&format!("{groups}|{epoch}")).0))
    }

    /// A reader's index's, for a list across many targets: `h` and the hash of the index
    /// with the tenant's L0 epoch, which moves when a target under it is hidden or erased
    /// (0119 A16, A17).
    #[must_use]
    pub fn index(index: &str, epoch: i64) -> Self {
        Self(format!("h{}", Hashed::of(&format!("{index}|{epoch}")).0))
    }

    /// The segment as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The `{gen}` segment (03 §9.4): the generation of the subject's row, which moves only on
/// an erasure or a hiding. It is made from the read of the subject's versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation(String);

impl Generation {
    /// One row's.
    #[must_use]
    pub fn row(generation: i32) -> Self {
        Self(generation.to_string())
    }

    /// The tenant's row's and the shared view's, `{tenant}.{shared}`, either empty where
    /// there is no such row.
    #[must_use]
    pub fn rows(own: Option<i32>, shared: Option<i32>) -> Self {
        Self(pair(own, shared))
    }
}

/// The `{ver}` segment (03 §9.3): the version of the subject's row, read with its
/// [`Generation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ver(String);

impl Ver {
    /// One row's.
    #[must_use]
    pub fn row(version: i64) -> Self {
        Self(version.to_string())
    }

    /// The tenant's row's and the shared view's, as [`Generation::rows`].
    #[must_use]
    pub fn rows(own: Option<i64>, shared: Option<i64>) -> Self {
        Self(pair(own, shared))
    }
}

fn pair<T: ToString>(own: Option<T>, shared: Option<T>) -> String {
    let part = |v: Option<T>| v.map(|v| v.to_string()).unwrap_or_default();
    format!("{}.{}", part(own), part(shared))
}

/// The families of 03 §12.1 that are caches. Every key begins with its family's prefix,
/// and what deletes a family's keys is `Family::deleted_by`, a match that names every
/// family: a new one does not compile until it says which tag deletes its keys, or that
/// none does and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// `e:`, an entity's composition.
    Entity,
    /// `t:`, an entity's terms in one language.
    Terms,
    /// `prov:`, an entity's provenance.
    Provenance,
    /// `p:`, a page's rendering.
    Page,
    /// `d:`, a structured diff.
    Diff,
    /// `sug:`, a suggestion list.
    Suggestions,
    /// `up:`, upstream edits fetched live.
    Upstream,
    /// `fp:`, a page repository's bundle.
    ForeignPage,
    /// `css:`, a sanitized stylesheet.
    Css,
    /// `post:`, a rendered post.
    Post,
    /// `th:`, a thread.
    Thread,
    /// `tp:`, a talk page's listing of threads.
    ThreadListing,
    /// `fi:`, a file's imageinfo.
    File,
    /// `rf:`, a foreign file's imageinfo.
    ForeignFile,
    /// `ld:`, a parsed data module.
    Data,
    /// `sc:`, a scope's member pages.
    Scope,
    /// `sp:`, a sprint page's counts.
    Sprint,
}

/// What deletes a family's keys in the purge of 03 §9.6 step 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deleter {
    /// The entity's tag, the ID being the key's first segment.
    Entity,
    /// The entity's tag, the ID following one segment (`t:{lang}:{id}`).
    EntityAfterOne,
    /// The page's tag, the page ID being the first segment.
    Page,
    /// The record's tag, its partition and offset being the first two; and the tag of
    /// the entity the key names after them (0119 A14).
    Record,
    /// The tenant's `suggest:` tag, which deletes every key of the family on the tenant.
    Suggest,
    /// No tag: the reason, for the reader.
    None(&'static str),
}

impl Family {
    /// Every family.
    pub const ALL: [Self; 17] = [
        Self::Entity,
        Self::Terms,
        Self::Provenance,
        Self::Page,
        Self::Diff,
        Self::Suggestions,
        Self::Upstream,
        Self::ForeignPage,
        Self::Css,
        Self::Post,
        Self::Thread,
        Self::ThreadListing,
        Self::File,
        Self::ForeignFile,
        Self::Data,
        Self::Scope,
        Self::Sprint,
    ];

    /// The family's prefix, without its `:`.
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Entity => "e",
            Self::Terms => "t",
            Self::Provenance => "prov",
            Self::Page => "p",
            Self::Diff => "d",
            Self::Suggestions => "sug",
            Self::Upstream => "up",
            Self::ForeignPage => "fp",
            Self::Css => "css",
            Self::Post => "post",
            Self::Thread => "th",
            Self::ThreadListing => "tp",
            Self::File => "fi",
            Self::ForeignFile => "rf",
            Self::Data => "ld",
            Self::Scope => "sc",
            Self::Sprint => "sp",
        }
    }

    /// What deletes the family's keys.
    const fn deleted_by(self) -> Deleter {
        match self {
            Self::Entity | Self::Provenance => Deleter::Entity,
            Self::Terms => Deleter::EntityAfterOne,
            Self::Page
            | Self::Css
            | Self::Thread
            | Self::ThreadListing
            | Self::File
            | Self::Scope
            | Self::Sprint => Deleter::Page,
            Self::Diff => Deleter::Record,
            Self::Suggestions => Deleter::Suggest,
            Self::Upstream | Self::ForeignPage | Self::ForeignFile => {
                Deleter::None("upstream content, which nothing here erases or hides")
            }
            Self::Post => Deleter::None("not kept yet (0119 A9)"),
            Self::Data => Deleter::None("not written yet; its generation moves with its page's"),
        }
    }
}

/// The pattern that finds `key`'s prefix under `epoch` for every tenant and the shared
/// value: `c{epoch}:*:{prefix}*`, for `SCAN … MATCH` (03 §9.6 step 2). Glob metacharacters
/// in `prefix` are escaped, so an ID matches only itself.
#[must_use]
pub fn every_tenant(epoch: i64, prefix: &str) -> String {
    format!("c{epoch}:*:{}*", escape(prefix))
}

/// `s` with the glob metacharacters of `MATCH` (`*`, `?`, `[`, `]`, `\`) escaped.
#[must_use]
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Whether `key` matches the glob `pattern` as `MATCH` reads it, for the patterns this
/// crate writes: `*`, `?` and `\`-escapes (no classes). Used to match one scan's keys
/// against a batch of patterns in the process (03 §9.6 step 2).
#[must_use]
pub fn matches(pattern: &str, key: &str) -> bool {
    fn go(p: &[u8], k: &[u8]) -> bool {
        match p.split_first() {
            None => k.is_empty(),
            Some((b'*', rest)) => (0..=k.len()).any(|i| go(rest, &k[i..])),
            Some((b'?', rest)) => !k.is_empty() && go(rest, &k[1..]),
            Some((b'\\', rest)) if !rest.is_empty() => {
                k.first() == Some(&rest[0]) && go(&rest[1..], &k[1..])
            }
            Some((c, rest)) => k.first() == Some(c) && go(rest, &k[1..]),
        }
    }
    go(pattern.as_bytes(), key.as_bytes())
}

/// The patterns of the keys a purge-queue tag deletes, under `epoch` and every tenant
/// segment (03 §9.6 step 2; 0127 §3), derived from the families: the match names every
/// variant of [`Tag`], so a new kind of tag does not compile until it says what it
/// deletes, and each family says which of them deletes its keys ([`Family`]).
///
/// - an entity's tag deletes the ID's `e:`, `t:` and `prov:` keys, and the `d:` keys of
///   its changes, which name it after the record: the diff of a change holds the state
///   before it as well, so a record's own tag does not reach every entry that holds what
///   the record said (0119 A14);
/// - a page's, every key that begins with the page's ID, a file's `fi:` keys among them:
///   hiding or erasing a version of a file queues its page's tag, as deleting or
///   restricting the page does (0119 A19);
/// - a record's, its `d:` keys;
/// - `suggest:{tenant}`, the tenant's `sug:` keys, which name no entity or page. An erasure
///   that reaches one queues it, and so does a restriction on one, so that what it took or
///   hid leaves memory: the L0 epoch in the keys, which either moved, has made them
///   unreachable (0119 A16, A17).
///
/// A tenant's, a namespace's, a graph's or a set's tag deletes nothing here, since an epoch
/// or the generations it bumped have already made every entry under it unreachable; a
/// file's and a blob's are for the proxy, and what queues them for a version queues its
/// page's too; an actor's names no key of L1, and neither does a statement's, a property's
/// or a takedown's, whose restriction bumped what holds it.
#[must_use]
pub fn purge_patterns_of(epoch: i64, tag: &Tag) -> Vec<String> {
    // What the tag deletes, and the segments that name its subject in a key.
    let (deleter, subject) = match tag {
        Tag::Entity(id) => (Deleter::Entity, escape(id)),
        Tag::Page(id) => (Deleter::Page, id.to_string()),
        Tag::Record { partition, offset } => (Deleter::Record, format!("{partition}:{offset}")),
        Tag::Suggest(tenant) => (Deleter::Suggest, escape(tenant)),
        Tag::Tenant(_)
        | Tag::Ns(_)
        | Tag::Graph(_)
        | Tag::Set(_)
        | Tag::Blob { .. }
        | Tag::File { .. }
        | Tag::Actor(_)
        | Tag::Statement(_)
        | Tag::Property(_)
        | Tag::Takedown(_)
        | Tag::Dump { .. } => return Vec::new(),
    };
    Family::ALL
        .into_iter()
        .filter_map(|family| {
            let prefix = family.prefix();
            let by = family.deleted_by();
            // An entity's tag deletes the families keyed by the ID wherever it stands:
            // after a language (`t:`), and after a record's two segments (`d:`), whose
            // keys a record's tag deletes too.
            let after_one = by == Deleter::EntityAfterOne && deleter == Deleter::Entity;
            let after_record = by == Deleter::Record && deleter == Deleter::Entity;
            if by != deleter && !after_one && !after_record {
                return None;
            }
            Some(match by {
                Deleter::Suggest => format!("c{epoch}:{subject}:{prefix}:*"),
                Deleter::EntityAfterOne => format!("c{epoch}:*:{prefix}:*:{subject}:*"),
                Deleter::Record if after_record => {
                    format!("c{epoch}:*:{prefix}:*:*:{subject}:*")
                }
                _ => format!("c{epoch}:*:{prefix}:{subject}:*"),
            })
        })
        .collect()
}

/// [`purge_patterns_of`] for a tag as the purge queue holds it. A row that is no tag
/// ([`Tag::parse`]) deletes nothing.
#[must_use]
pub fn purge_patterns(epoch: i64, tag: &str) -> Vec<String> {
    Tag::parse(tag).map_or_else(Vec::new, |tag| purge_patterns_of(epoch, &tag))
}

#[cfg(test)]
mod tests {
    use super::{
        Deleter, Family, Generation, Hashed, Key, Segment, Ver, Vis, escape, every_tenant, matches,
        purge_patterns,
    };
    use scatter_wikibase_model::id::EntityId;

    fn segment(s: &str) -> String {
        Segment::new(s).as_str().to_string()
    }

    // 0119 §6; 0127 §3: the epoch, then the tenant, empty for a shared value, then the
    // family and its typed parts.
    #[test]
    fn a_family_builds_its_key() {
        let q42 = EntityId::parse("Q42").unwrap();
        let shared = Key::entity_shared(7, &q42, &Generation::row(0), &Ver::row(3));
        assert_eq!(shared.as_str(), "c7::e:Q42:0:-:3");
        let own = Key::entity(
            7,
            "lb",
            &q42,
            &Generation::rows(Some(1), None),
            &Vis::public(2),
            &Ver::rows(Some(20), None),
        );
        assert_eq!(own.as_str(), "c7:lb:e:Q42:1.:-2:20.");
        let terms = Key::terms(
            7,
            &Segment::new("nds"),
            &q42,
            &Generation::row(1),
            &Ver::row(20),
        );
        assert_eq!(terms.as_str(), "c7::t:nds:Q42:1:-:20");
        let diff = Key::diff(
            7,
            "lb",
            (12, 345),
            &q42,
            &Generation::rows(Some(0), None),
            &Vis::public(2),
        );
        assert_eq!(diff.as_str(), "c7:lb:d:12:345:Q42:0.:-2");
        let thread = Key::thread(7, "lb", 17, &Generation::row(0), &Vis::public(3), 99);
        assert_eq!(thread.as_str(), "c7:lb:th:17:0:-3:99");
        let sug = Key::suggestions(
            7,
            "lb",
            &Segment::new("en|de"),
            &Segment::new("all.4"),
            &Vis::public(3),
            &Segment::new("a:b"),
        );
        assert_eq!(sug.as_str(), "c7:lb:sug:en|de:all.4:-3:a%3Ab");
        // A hash is 16 hex digits and the same wherever it is made (0119 A11).
        assert_eq!(Hashed::of("x").as_str(), "2d711642b726b044");
        assert!(Vis::set("board,staff", Some(7)).as_str().starts_with('v'));
        assert_ne!(Vis::set("staff", Some(7)), Vis::set("staff", Some(8)));
    }

    // 0127 §3: every key a builder makes is deleted by the tag its family names, so the
    // purge's mapping and the builders cannot part; and every deleter has a family.
    #[test]
    fn a_built_key_is_deleted_by_its_familys_tag() {
        let q42 = EntityId::parse("Q42").unwrap();
        let (g, v, vis) = (Generation::row(0), Ver::row(3), Vis::public(2));
        let deleted = |tag: &str, key: &Key| {
            purge_patterns(7, tag)
                .iter()
                .any(|p| matches(p, key.as_str()))
        };
        assert!(deleted("entity:Q42", &Key::entity_shared(7, &q42, &g, &v)));
        assert!(deleted(
            "entity:Q42",
            &Key::entity(7, "lb", &q42, &g, &vis, &v)
        ));
        assert!(deleted(
            "entity:Q42",
            &Key::provenance(7, "lb", &q42, &g, &vis, &v, &Hashed::of("s"))
        ));
        assert!(deleted(
            "entity:Q42",
            &Key::terms(7, &Segment::new("en"), &q42, &g, &v)
        ));
        assert!(deleted(
            "record:12:345",
            &Key::diff(7, "lb", (12, 345), &q42, &g, &vis)
        ));
        assert!(deleted(
            "entity:Q42",
            &Key::diff(7, "lb", (12, 345), &q42, &g, &vis)
        ));
        assert!(deleted("page:17", &Key::thread(7, "lb", 17, &g, &vis, 9)));
        assert!(deleted(
            "page:17",
            &Key::thread_listing(7, "lb", 17, &g, &vis, &Segment::new("9"))
        ));
        let s = Segment::new("en");
        assert!(deleted(
            "suggest:lb",
            &Key::suggestions(7, "lb", &s, &s, &vis, &s)
        ));
        assert!(!deleted(
            "entity:Q4",
            &Key::entity(7, "lb", &q42, &g, &vis, &v)
        ));
        for deleter in [
            Deleter::Entity,
            Deleter::EntityAfterOne,
            Deleter::Page,
            Deleter::Record,
            Deleter::Suggest,
        ] {
            assert!(
                Family::ALL.iter().any(|f| f.deleted_by() == deleter),
                "{deleter:?} deletes no family"
            );
        }
    }

    // 03 §9.6 step 2: one pattern finds an ID's keys under every tenant and the shared
    // value, and no other ID's.
    #[test]
    fn a_pattern_finds_every_tenants_keys_and_only_them() {
        let p = every_tenant(7, "e:Q42:");
        assert!(matches(&p, "c7:lb:e:Q42:0:3"));
        assert!(matches(&p, "c7::e:Q42:1:9"));
        assert!(!matches(&p, "c7:lb:e:Q420:0:3"));
        assert!(!matches(&p, "c6:lb:e:Q42:0:3"));
        assert!(!matches(&p, "c7:lb:t:en:Q42:0:3"));
    }

    #[test]
    fn metacharacters_are_escaped() {
        assert_eq!(escape("a*b?[c]\\"), "a\\*b\\?\\[c\\]\\\\");
        let p = every_tenant(1, "sug:en:item:Q*");
        assert!(matches(&p, "c1::sug:en:item:Q*x"));
        assert!(!matches(&p, "c1::sug:en:item:Qx"));
    }

    // 03 §12.1: a segment holding `:` stays one segment, so free text in the middle of a
    // key cannot make it collide with another segment list's key.
    #[test]
    fn a_segment_holds_its_colons() {
        assert_eq!(segment("en"), "en");
        assert_eq!(segment("a:b"), "a%3Ab");
        assert_eq!(segment("50%:*"), "50%25%3A\\*");
        let join = |parts: &[&str]| {
            parts
                .iter()
                .map(|p| segment(p))
                .collect::<Vec<_>>()
                .join(":")
        };
        assert_ne!(join(&["a:b", "c"]), join(&["a", "b:c"]));
        assert_ne!(join(&["a%3Ab"]), join(&["a:b"]));
    }

    // 03 §9.6 step 2: each tag deletes its keys under the current epoch and every tenant
    // segment, and nothing beyond them; a tenant's or a namespace's tag deletes nothing.
    #[test]
    fn purge_tags_match_their_keys() {
        let deletes = |tag: &str, key: &str| purge_patterns(7, tag).iter().any(|p| matches(p, key));
        assert!(deletes("entity:Q42", "c7:lb:e:Q42:0:-3:17"));
        assert!(deletes("entity:Q42", "c7::e:Q42:0:-:17"));
        assert!(deletes("entity:Q42", "c7:lb:t:en:Q42:0:-3:17"));
        assert!(deletes("entity:Q42", "c7:lb:prov:Q42:1:-3:17"));
        assert!(!deletes("entity:Q42", "c7:lb:e:Q420:0:-3:17"));
        assert!(!deletes("entity:Q42", "c6:lb:e:Q42:0:-3:17"));
        assert!(deletes("page:17", "c7:lb:p:17:0:-3:5:1:1:en"));
        assert!(deletes("page:17", "c7:lb:tp:17:0:-3:99"));
        assert!(!deletes("page:17", "c7:lb:p:170:0:-3:5:1:1:en"));
        assert!(deletes("record:12:345", "c7:lb:d:12:345:0:-3"));
        assert!(!deletes("record:12:345", "c7:lb:d:12:3456:0:-3"));
        // 0119 A14: an entity's tag deletes the diffs of its changes, whichever record
        // each is of, and no other entity's.
        assert!(deletes("entity:Q42", "c7:lb:d:12:345:Q42:0.:-3"));
        assert!(deletes("entity:Q42", "c7:lb:d:12:346:Q42:0.:-3"));
        assert!(!deletes("entity:Q42", "c7:lb:d:12:345:Q420:0.:-3"));
        assert!(!deletes("entity:Q4", "c7:lb:d:12:345:Q42:0.:-3"));
        // 0119 A19: a file's keys go with its page's tag, which whatever takes a version
        // or the page queues, and with no tag of the file's or its bytes' own.
        assert!(deletes("page:17", "c7:lb:fi:17:0:-3:345"));
        assert!(!deletes("page:17", "c7:lb:fi:170:0:-3:345"));
        assert!(purge_patterns(7, "file:lb:17").is_empty());
        assert!(purge_patterns(7, "blob:lb:ab").is_empty());
        // An erasure's `suggest:` tag deletes the tenant's suggestion lists, and only its.
        assert!(deletes("suggest:lb", "c7:lb:sug:en:all.4:-3:Lib"));
        assert!(!deletes("suggest:lb", "c7:lbx:sug:en:all.4:-3:Lib"));
        assert!(!deletes("suggest:lb", "c7:lb:e:Q42:0:-3:17"));
        assert!(!deletes("suggest:lb", "c6:lb:sug:en:all.4:-3:Lib"));
        assert!(purge_patterns(7, "tenant:lb").is_empty());
        assert!(purge_patterns(7, "ns:4").is_empty());
        // 0127 §3: the mapping is a match on the tag's variant, and a row that is no tag
        // deletes nothing.
        assert!(purge_patterns(7, "statement:Q42$1").is_empty());
        assert!(purge_patterns(7, "page:seventeen").is_empty());
        assert_eq!(
            purge_patterns(7, "record:12:345"),
            super::purge_patterns_of(
                7,
                &triplespace_cache_control::Tag::Record {
                    partition: 12,
                    offset: 345
                }
            )
        );
        // An ID's glob metacharacters match only themselves.
        assert!(!deletes("entity:Q*", "c7:lb:e:Q42:0:-3:17"));
    }
}
