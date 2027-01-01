//! Change feeds (0020 §1–2; 16 §4.1–4.2): activity rows filtered by a target set.
//!
//! A [`Feed`] is a target set, filters, a direction and a cursor. Recent changes is the
//! everything set; contributions is the actor set; an entity's or page's history is the
//! one-target set. **Every list of changes the API or the site shows is one of these**:
//! `list=recentchanges`, `list=usercontribs`, `list=logevents`, `GET /activity` and the
//! pages that read them all call [`query`], so a history, a watchlist and the downstream
//! feed cannot drift apart.
//!
//! The rows come from `view.activity` alone, ordered by `(time, partition, offset)`, the
//! display order of 16 §4.1, with a keyset [`Cursor`] for the next page. The actor's name
//! and status come from `view.actor`, the target's title from `view.page` or its entity
//! type from `view.entity`, and the target's label from `view.term` in the languages
//! asked for; each is one `LATERAL` lookup per row, bounded by the page size. A deleted
//! entity's label is given to nobody: the events about it that stay name it by its ID
//! (09 §6.2; 0126 A50).
//!
//! The *watched* set is [`TargetSet::Watched`], expanded by [`crate::watched`].
//!
//! An entity's history is [`TargetSet::Cluster`]: the entity with the other members of its
//! identity cluster (16 §4.2; 19 §3.3), which the caller reads from
//! [`crate::identity::members`].
//!
//! The stream delivery (16 §4.4) is [`since`]: the rows of a feed past a vector of
//! per-partition high-water marks ([`Marks`]), in commit order within each partition.
//!
//! What is not here yet, and where the design puts it: the *related* set (16 §4.2),
//! `view.entity_history` for a mirrored entity's upstream events, and the Atom delivery
//! (16 §4.4). Each is a further target set or delivery over this query.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use scatter_log_postgres::PgClient;
use scatter_log_postgres::ids::{from_db, partition_to_db};
use serde_json::Value;
use tokio_postgres::types::ToSql;

use crate::shown::ShownActor;

pub use crate::acl_read::Hidden;
pub use crate::common::target_kind;

/// The most rows one page may hold.
pub const MAX_LIMIT: usize = 500;

/// Which records a feed covers (16 §4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetSet {
    /// Every local record: recent changes.
    Everything,
    /// One target, by [`target_kind`] and ID: a history.
    Target {
        /// The target kind.
        kind: i16,
        /// The entity ID, page ID, actor key, job ID or `{partition}:{offset}`.
        id: String,
    },
    /// An entity with the other members of its identity cluster: an entity's history
    /// (16 §4.2; 19 §3.3). Each row keeps the member it is keyed to as its target, and,
    /// like a single target's history, a deleted member's rows.
    Cluster {
        /// The entity the history is of.
        id: String,
        /// The other members of its cluster; none when it is in no cluster.
        members: Vec<String>,
    },
    /// Records attested by one actor: contributions.
    Actor(String),
    /// A page with the threads attached to it, home or listing, when it is a talk page or
    /// a board: its composite history (16 §6.1; 14 §3.7). A thread attached now brings
    /// its whole history, and one that moved away or was detached takes its rows with it,
    /// all but the event of its leaving: a `thread/detach` naming the page, or a
    /// `move/move` whose `from_talk` is it (14 §1.3). A deleted thread's rows are left out
    /// likewise, all but its `delete` events, which are public (09 §5.2; 0019 A40).
    /// For any other page, its own rows.
    Talk(u64),
    /// What a title's log holds (`list=logevents&letitle=`; 16 §4.2): the rows of the
    /// page that has the title, as [`Self::Talk`] gives them, and every move that took a
    /// page away from the title, which is on the moved page and so under its new title
    /// (10 §2.5). MediaWiki files a move under the title moved from, and its clients look
    /// there (0051 A11).
    Titled {
        /// The page that has the title now, or the newest deleted one that had it.
        page: Option<u64>,
        /// The title, prefixed as a move's `ts-from-title` is.
        from: String,
    },
    /// A watch set, expanded by [`crate::watched::expand`] (16 §4.2–4.3): the rows of these
    /// entities and of these pages.
    Watched {
        /// Entity IDs.
        entities: Vec<String>,
        /// Page IDs, as text.
        pages: Vec<String>,
    },
}

/// The rows of a page with the threads attached to it ([`TargetSet::Talk`]); `$n` is the
/// page ID, as text.
const TALK_ROWS: &str = "(a.target_id = $n OR a.target_id IN (
                   SELECT ta.thread_id::text FROM view.thread_attachment ta
                   JOIN view.page tp ON tp.tenant = ta.tenant AND tp.page_id = ta.thread_id
                   WHERE ta.tenant = a.tenant AND ta.talk_page_id = $n::bigint AND NOT tp.deleted)
                   OR (a.log_type = 'delete' AND a.target_id IN (
                   SELECT ta.thread_id::text FROM view.thread_attachment ta
                   WHERE ta.tenant = a.tenant AND ta.talk_page_id = $n::bigint))
                   OR (a.log_type = 'thread' AND a.log_action = 'detach' AND a.params->>'talk' = $n)
                   OR (a.log_type = 'move' AND a.params->>'from_talk' = $n))";

/// The moves that took a page away from a title ([`TargetSet::Titled`]); `$n` is the title.
const MOVED_FROM: &str = "(a.log_type = 'move' AND a.params->>'ts-from-title' = $n)";

/// Which way the rows run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    /// Newest first (MediaWiki's `older`).
    #[default]
    Older,
    /// Oldest first (MediaWiki's `newer`).
    Newer,
}

/// The row kinds of `view.activity`.
pub const KINDS: [&str; 5] = ["edit", "sync", "log", "job", "erased"];

/// A three-way switch on a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Flag {
    /// Rows with the flag set.
    Only,
    /// Rows without it.
    Not,
    /// Either.
    #[default]
    Any,
}

impl Flag {
    /// From MediaWiki's `show=x|!x` lists: `Only` when `x` is named, `Not` when `!x` is,
    /// `Any` otherwise. Both at once is MediaWiki's `show` error, which the caller
    /// reports; here `Only` wins.
    #[must_use]
    pub fn from_show(show: &[String], name: &str) -> Self {
        let yes = show.iter().any(|s| s == name);
        let no = show.iter().any(|s| s.strip_prefix('!') == Some(name));
        match (yes, no) {
            (true, _) => Self::Only,
            (false, true) => Self::Not,
            (false, false) => Self::Any,
        }
    }
}

/// The filters of 16 §4.1.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    /// Leave a deleted target's change rows out of a single target's history too, as a
    /// list leaves them out (16 §4.1; 0020 A26): for a caller that reads a history by its
    /// target alone and has not decided that the viewer may read deleted revisions.
    /// A history's rows of a deleted page or entity are the deletion group's to read (09
    /// §6.2); its log events, the deletion's among them, stay for everyone.
    pub live_only: bool,
    /// Row kinds ([`KINDS`]); every kind when empty. Recent changes leaves `sync` out by
    /// default (16 §4.2), a history keeps it.
    pub kinds: Vec<String>,
    /// Only rows from these graphs (`local`, `mirror/wikidata`, …): a history's source
    /// switch (19 §3.5). Every graph when empty.
    pub sources: Vec<String>,
    /// Only the row with this revision ID.
    pub revid: Option<u64>,
    /// Only rows by this actor key.
    pub actor: Option<String>,
    /// No rows by this actor key.
    pub exclude_actor: Option<String>,
    /// No rows by the reader's own key: what is new to them leaves out what they did.
    /// It asks nothing about another account, so it is not among the accounts a feed is
    /// asked for by.
    pub exclude_own: Option<String>,
    /// Only rows carrying this tag.
    pub tag: Option<String>,
    /// Only rows of this job.
    pub job: Option<u64>,
    /// Only targets of these kinds ([`target_kind`]).
    pub target_kinds: Vec<i16>,
    /// Only entity targets of these types (`item`, `property`, `domain`, …), the API's
    /// namespace filter; `None` for the target's type means the row is not an entity's.
    pub entity_types: Vec<String>,
    /// With `kinds`: also the `edit` rows that are log events too, carrying a log type
    /// and a log ID, as a thread `create` or `pin` does (16 §6.1). The log sets it.
    pub log_events: bool,
    /// Only log events of this type (`log` and `job` rows).
    pub log_type: Option<String>,
    /// … and this action.
    pub log_action: Option<String>,
    /// Only the `settings/change` events that changed this setting or switch: one
    /// setting's history (0085 §4; 19 §2.8).
    pub setting: Option<String>,
    /// The `bot` tag.
    pub bot: Flag,
    /// The `minor` tag.
    pub minor: Flag,
    /// The `new` flag: a `create` or `adopt`.
    pub new: Flag,
    /// Patrolled.
    pub patrolled: Flag,
    /// Rows at or after this time, µs since the epoch.
    pub since: Option<u64>,
    /// Rows at or before this time, µs since the epoch.
    pub until: Option<u64>,
    /// Only rows whose change touched one of these parts (16 §4.1): a local change
    /// set's labels, descriptions, aliases, sitelinks or statements, each optionally
    /// by its key (a language, a site, a property). A row that records no parts,
    /// such as a page edit or a log event, matches none.
    pub changed: Vec<Changed>,
}

/// The parts of an entity a change set's summary names (`claims:P31 labels:en,fr`), as
/// the activity projection writes them.
pub const CHANGED_PARTS: [&str; 8] = [
    "claims",
    "statements",
    "labels",
    "descriptions",
    "aliases",
    "sitelinks",
    "references",
    "qualifiers",
];

/// A part a change touched, and optionally its key: `labels`, `labels:en`, `claims:P31`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// One of [`CHANGED_PARTS`].
    pub part: String,
    /// The language, site or property.
    pub key: Option<String>,
}

impl Changed {
    /// From `part` or `part:key`; `None` for an unknown part or a key that is not a
    /// code or an ID.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let (part, key) = match s.split_once(':') {
            Some((p, k)) => (p, Some(k)),
            None => (s, None),
        };
        if !CHANGED_PARTS.contains(&part) {
            return None;
        }
        let ok = |k: &str| {
            !k.is_empty()
                && k.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        match key {
            Some(k) if !ok(k) => None,
            _ => Some(Self {
                part: part.to_string(),
                key: key.map(str::to_string),
            }),
        }
    }

    /// The regular expression that finds the part, and the key among its
    /// comma-separated keys, in a summary's arguments. The key holds no
    /// metacharacter ([`Self::parse`]).
    fn pattern(&self) -> String {
        match &self.key {
            Some(k) => format!("(^| ){}:([^ ]*,)?{k}(,| |$)", self.part),
            None => format!("(^| ){}:", self.part),
        }
    }
}

/// Where a page starts: the sort key of the last row returned, exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// µs since the epoch.
    pub time: u64,
    /// The partition.
    pub partition: u64,
    /// The offset.
    pub offset: u64,
}

impl Cursor {
    /// The token a client sends back: `{time}|{partition}|{offset}`, the shape of
    /// MediaWiki's `rccontinue` (compat §2.6), which clients return unchanged.
    #[must_use]
    pub fn token(&self) -> String {
        format!("{}|{}|{}", self.time, self.partition, self.offset)
    }

    /// Parses a token; `None` for one this did not issue.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        let mut parts = token.split('|');
        let time = parts.next()?.parse().ok()?;
        let partition = parts.next()?.parse().ok()?;
        let offset = parts.next()?.parse().ok()?;
        parts.next().is_none().then_some(Self {
            time,
            partition,
            offset,
        })
    }
}

/// One feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feed {
    /// The target set.
    pub set: TargetSet,
    /// The filters.
    pub filters: Filters,
    /// The direction.
    pub direction: Direction,
    /// Where to continue from.
    pub cursor: Option<Cursor>,
    /// Rows per page, at most [`MAX_LIMIT`].
    pub limit: usize,
    /// The languages a target's label is wanted in, best first.
    pub languages: Vec<String>,
}

impl Feed {
    /// The everything set, newest first, with recent changes' defaults.
    #[must_use]
    pub fn everything(limit: usize) -> Self {
        Self {
            set: TargetSet::Everything,
            filters: Filters::default(),
            direction: Direction::Older,
            cursor: None,
            limit,
            languages: vec!["en".into()],
        }
    }
}

/// The target of a row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Target {
    /// The kind ([`target_kind`]).
    pub kind: Option<i16>,
    /// The ID.
    pub id: Option<String>,
    /// The cluster member the record is keyed to, or the revision ID of a record target.
    pub member: Option<String>,
    /// An entity target's type.
    pub entity_type: Option<String>,
    /// An entity target's page ID.
    pub page_id: Option<u64>,
    /// A page target's namespace and title.
    pub page: Option<(i32, String)>,
    /// An entity target's label in the best of the languages asked for.
    pub label: Option<(String, String)>,
}

/// One activity row (16 §3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Row {
    /// When the event happened, µs since the epoch.
    pub time: u64,
    /// The record.
    pub partition: u64,
    /// The record.
    pub offset: u64,
    /// `edit`, `sync`, `log`, `job` or `erased`.
    pub kind: String,
    /// The graph: `local`, `pages`, `mirror/wikidata`, `log`, …
    pub source: String,
    /// The revision ID.
    pub revid: Option<u64>,
    /// The log ID, for a log event.
    pub logid: Option<u64>,
    /// The target.
    pub target: Target,
    /// The actor as the viewer may see it (09 §9.9): hidden where its account is, with no
    /// key then; `None` when the attestation was erased.
    pub actor: Option<ShownActor>,
    /// The operator, for a subsidiary's row, as the viewer may see them (09 §9.9): hidden
    /// where the operator's account is, with no key then.
    pub operator: Option<ShownActor>,
    /// The account the row's job was run on behalf of (07 §4.6), as the viewer may see
    /// them.
    pub requested_by: Option<ShownActor>,
    /// The job.
    pub job: Option<u64>,
    /// The summary's operation.
    pub summary_op: Option<String>,
    /// The summary's arguments.
    pub summary_args: Option<String>,
    /// The user's comment.
    pub comment: Option<String>,
    /// Change tags.
    pub tags: Vec<String>,
    /// The minor flag.
    pub minor: bool,
    /// The bot flag.
    pub bot: bool,
    /// The new flag.
    pub new: bool,
    /// The latest revision of its page or entity: MediaWiki's `top` (0117 §5).
    pub top: bool,
    /// The size after.
    pub size: Option<i32>,
    /// The size change.
    pub delta: Option<i32>,
    /// The visibility bitmask (0023 §5).
    pub visibility: i16,
    /// For a page's move, the bits that say whether the text it kept can be read: those of
    /// the record that holds the text, where its text is hidden or erased (0006 A78), and 0
    /// otherwise. They are kept apart from the row's own, since the move is a log event
    /// too, whose content is its titles.
    pub text_visibility: i16,
    /// For a page's move, the offset of the record that holds the text it kept, in the
    /// row's own partition: the one whose hiding says who may still read that text (0126
    /// A63).
    pub text_offset: Option<u64>,
    /// Patrolled.
    pub patrolled: bool,
    /// A log event's type.
    pub log_type: Option<String>,
    /// … and action.
    pub log_action: Option<String>,
    /// A log event's parameters.
    pub params: Option<Value>,
    /// A sync's change summary.
    pub changes: Option<Value>,
}

impl Row {
    /// The visibility bits of the revision's text: the row's own, and for a move those of
    /// the record that holds the text it kept (0006 A78).
    #[must_use]
    pub fn text_bits(&self) -> i16 {
        self.visibility | self.text_visibility
    }

    /// The sort key, for the cursor of the next page.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        Cursor {
            time: self.time,
            partition: self.partition,
            offset: self.offset,
        }
    }
}

/// One page of a feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    /// The rows, in the feed's direction.
    pub rows: Vec<Row>,
    /// Where the next page starts, when there is one.
    pub next: Option<Cursor>,
}

pub use crate::acl_read::Viewer;

/// One parameter of a built query.
pub type Param = Box<dyn ToSql + Sync + Send>;

/// The SQL that keeps, of the `view.activity` rows `a`, those whose target no
/// confidential restriction hides from a viewer (0056 §5; 09 §5.3): the one statement of
/// the row rules, which every feed applies in its `WHERE` and an export bundle's reader
/// selects per row, so that a row absent from recent changes is absent from the bundle
/// too (0006 A31; 0103 §1). A page's row is hidden with the page or its namespace, an
/// entity's with the entity, its namespace (by its type) or the graph holding it, the
/// event of a revision deletion or of the erasure of a record with what the record is
/// about (`params.of`), a namespace or set ACL's event with the target, and every row of a
/// restricted graph's partition. A page or an entity that an erasure took whole has no
/// row to look up, and is hidden by where it stood ([`crate::gone`]; 0126 A83): a
/// namespace is asked here and not in the index, so that a page erased between the two
/// reads is not shown for having left the one and not reached the other.
///
/// `None` when nothing is hidden. Otherwise a boolean expression over `a` alone, the
/// page's namespace and the entity's type looked up, with its parameters appended to
/// `params` and numbered after them. A row no rule matches is kept, whatever is null in
/// it: an event with no target kind is hidden only by its ACL key.
#[must_use]
pub fn visible_targets(hidden: &Hidden, params: &mut Vec<Param>) -> Option<String> {
    if hidden.tenant {
        return Some("false".into());
    }
    if hidden.is_empty() {
        return None;
    }
    let page = target_kind::PAGE;
    let record = target_kind::RECORD;
    let entity = target_kind::ENTITY;
    let of_kind = "a.params->'of'->>'kind'";
    let of_id = "a.params->'of'->>'id'";
    // A page of one of the namespaces `$n` names, by an ID expression.
    let page_in = |id: &str, n: &str| {
        format!(
            "(EXISTS (SELECT 1 FROM view.page x WHERE x.tenant = a.tenant
                      AND x.page_id = CASE WHEN {id} ~ '^[0-9]+$' THEN ({id})::bigint END
                      AND x.ns = ANY({n})) OR {})",
            crate::gone::page_in(id, "a.tenant", n)
        )
    };
    // An entity of one of the types `$n` names, by an ID expression.
    let entity_of = |id: &str, n: &str| crate::acl_read::of_type(id, "a.tenant", n);
    let mut rules: Vec<String> = Vec::new();
    if hidden.all_pages {
        rules.push(format!(
            "a.target_kind = {page} OR (a.target_kind = {record} AND {of_kind} = '{page}')"
        ));
    } else {
        if !hidden.pages.is_empty() {
            let ids: Vec<String> = hidden.pages.iter().map(u64::to_string).collect();
            let n = param(params, Box::new(ids));
            rules.push(format!(
                "(a.target_kind = {page} AND a.target_id = ANY({n}))
                 OR (a.target_kind = {record} AND {of_kind} = '{page}' AND {of_id} = ANY({n}))"
            ));
        }
        if !hidden.namespaces.is_empty() {
            let n = param(params, Box::new(hidden.namespace_list()));
            rules.push(format!(
                "(a.target_kind = {page} AND {})
                 OR (a.target_kind = {record} AND {of_kind} = '{page}' AND {})",
                page_in("a.target_id", &n),
                page_in(of_id, &n)
            ));
        }
    }
    if !hidden.acl_keys.is_empty() {
        let keys: Vec<String> = hidden.acl_keys.iter().cloned().collect();
        let n = param(params, Box::new(keys));
        rules.push(format!("a.target_kind IS NULL AND a.target_id = ANY({n})"));
    }
    if !hidden.entities.is_empty() {
        let n = param(params, Box::new(hidden.entity_ids()));
        rules.push(format!(
            "(a.target_kind = {entity} AND a.target_id = ANY({n}))
             OR (a.target_kind = {record} AND {of_kind} = '{entity}' AND {of_id} = ANY({n}))"
        ));
    }
    let types = hidden.entity_types();
    if !types.is_empty() {
        let n = param(params, Box::new(types));
        rules.push(format!(
            "(a.target_kind = {entity} AND {})
             OR (a.target_kind = {record} AND {of_kind} = '{entity}' AND {})",
            entity_of("a.target_id", &n),
            entity_of(of_id, &n)
        ));
    }
    if !hidden.graphs.is_empty() {
        let graphs: Vec<String> = hidden.graphs.iter().cloned().collect();
        let n = param(params, Box::new(graphs));
        rules.push(scatter_log_postgres::registry::named("a.partition", &n));
        // And every row of an entity one of them holds a record of, whichever graph the
        // row's own record is in: the entity is absent, as its chain reads (09 §9.2).
        rules.push(format!(
            "(a.target_kind = {entity} AND {})
             OR (a.target_kind = {record} AND {of_kind} = '{entity}' AND {})",
            crate::acl_read::held_in("a.target_id", "a.tenant", &n),
            crate::acl_read::held_in(of_id, "a.tenant", &n)
        ));
    }
    // A null in a rule (no target kind, no `of`) is "not matched", never "hidden".
    let hidden_by: Vec<String> = rules
        .iter()
        .map(|r| format!("coalesce(({r}), false)"))
        .collect();
    Some(format!("NOT ({})", hidden_by.join("\n OR ")))
}

/// Appends a parameter to a built query and names it (`$n`).
fn param(params: &mut Vec<Param>, p: Param) -> String {
    params.push(p);
    format!("${}", params.len())
}

/// The SQL that keeps, of the rows `a`, the suppression events the viewer may see: a
/// suppression's event is for the group it names, as MediaWiki's suppression log is for
/// oversighters (09 §6.5); for a retirement, the group of the ACL it retired. It is for no
/// one whose reading of what is suppressed a block or the request's credential takes away
/// ([`scatter_actors::evaluate::HiddenReads`]). Any other row is kept. A boolean expression
/// over `a` alone, with its one parameter appended to `params`; null for a suppression that
/// names no group, which a `WHERE` drops and a reader must `coalesce`.
#[must_use]
pub fn visible_suppressions(viewer: &Viewer, params: &mut Vec<Param>) -> String {
    let named = "coalesce(a.params->'restrictions'->'read'->>'group', a.params->'previous'->'read'->>'group')";
    let withheld = viewer.who.hidden_reads != scatter_actors::evaluate::HiddenReads::AsItsGroups;
    if viewer.every && !withheld {
        // Every group but the excluded ones not also named.
        let excluded: Vec<String> = viewer
            .excluded
            .iter()
            .filter(|g| !viewer.groups.contains(g))
            .cloned()
            .collect();
        params.push(Box::new(excluded));
        format!(
            "(a.log_type IS DISTINCT FROM 'suppress' OR {named} <> ALL(${}))",
            params.len()
        )
    } else {
        let groups = if withheld {
            Vec::new()
        } else {
            viewer.groups.clone()
        };
        params.push(Box::new(groups));
        format!(
            "(a.log_type IS DISTINCT FROM 'suppress' OR {named} = ANY(${}))",
            params.len()
        )
    }
}

fn micros(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

fn time_of(micros: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_micros(micros)
}

/// The query for a feed: the SQL and its parameters.
struct Built {
    sql: String,
    params: Vec<Param>,
}

/// The rows a stream reads next: for each partition, the offsets after `lo` up to `hi`.
struct Window {
    partitions: Vec<i64>,
    lo: Vec<i64>,
    hi: Vec<i64>,
}

/// Builds the query. With a [`Window`], the rows inside it in commit order, by partition
/// and offset, whatever the feed's direction and cursor; the window joins on the primary
/// key, so a stream reads only what was written since it last looked. Every condition is a parameter, never interpolated text, so the
/// statement cache (`PgClient::statement`) holds one entry per filter shape. A page's
/// row is found by its key, `page_id = target_id::bigint` behind a digits guard (a
/// `page_id::text` comparison would scan every page per row). A tenant's feed covers its own rows and the instance's (`tenant = ''`): the shared mirror
/// partitions' syncs, which a history wants, and the instance log's job events, which
/// is how a mirror sync appears in recent changes (16 §4.2).
///
/// The two are read as two branches, each `a.tenant = …` with its own `ORDER BY … LIMIT`,
/// merged by `UNION ALL` under the same order and limit. One `a.tenant IN ($1, '')`
/// condition would keep Postgres from reading `activity_time` (or `activity_actor`,
/// `activity_target`) in order and stopping at the limit: it would join and sort every
/// row of the tenant to return one page, seconds on a wiki of 600 000 entities however
/// quiet it is. Each branch stops at the limit, so the joins run for at most twice the
/// page. Both branches share the parameters, so the statement keeps one shape per filter
/// set. A tenant of `''` is read as one branch, or each row would be read twice.
#[cfg(test)]
fn build(tenant: &str, feed: &Feed, viewer: &Viewer) -> Built {
    build_in(tenant, feed, viewer, None)
}

#[allow(clippy::too_many_lines)]
fn build_in(tenant: &str, feed: &Feed, viewer: &Viewer, window: Option<&Window>) -> Built {
    let mut params: Vec<Param> = vec![Box::new(tenant.to_string())];
    // The conditions after `a.tenant = …`, shared by both branches.
    let mut sql = String::new();
    let mut head = String::from(
        "SELECT a.time, a.partition, a.\"offset\", a.kind, a.source, a.revid, a.logid,
                a.target_kind, a.target_id, a.target_member, a.actor_key, a.operator,
                a.requested_by, a.job_id, a.summary_op, a.summary_args, a.comment, a.tags,
                a.minor, a.bot, a.new, a.size, a.delta, a.visibility, a.patrolled,
                a.log_type, a.log_action, a.params, a.changes,
                ac.name, ac.kind, ac.iri, ac.status,
                e.type, e.page_id, p.ns, p.title, t.lang, t.text, ac.raw AS actor_raw,
                coalesce(p.latest_offset, e.local_offset) = a.\"offset\" AS top,
                CASE WHEN a.log_type = 'move' AND a.target_kind = 2 AND a.revid IS NOT NULL THEN
                  (SELECT ARRAY[r.text_offset, x.visibility] FROM view.entity_revision r
                   JOIN view.activity x ON x.tenant = r.tenant AND x.partition = r.partition
                                       AND x.\"offset\" = r.text_offset
                   WHERE r.tenant = a.tenant AND r.revid = a.revid) END AS text_held
         FROM view.activity a
         LEFT JOIN LATERAL (
           SELECT x.name, x.kind, x.iri, x.status, x.raw FROM view.actor x
           WHERE x.actor_key = a.actor_key AND x.tenant IN (a.tenant, '')
           ORDER BY (x.tenant = a.tenant) DESC LIMIT 1) ac ON true
         LEFT JOIN LATERAL (
           SELECT x.type, x.page_id, x.local_offset, x.deleted FROM view.entity x
           WHERE a.target_kind = 1 AND x.id = a.target_id AND x.tenant IN (a.tenant, '')
           ORDER BY (x.tenant = a.tenant) DESC LIMIT 1) e ON true
         LEFT JOIN LATERAL (
           SELECT x.ns, x.title, x.latest_offset FROM view.page x
           WHERE a.target_kind = 2 AND x.tenant = a.tenant
             AND x.page_id = CASE WHEN a.target_id ~ '^[0-9]+$' THEN a.target_id::bigint END
           LIMIT 1) p ON true
         LEFT JOIN LATERAL (
           SELECT x.lang, x.text FROM view.term x
           WHERE a.target_kind = 1 AND x.entity_id = a.target_id AND x.tenant IN (a.tenant, '')
             AND x.kind = 1 AND x.lang = ANY($2) AND NOT coalesce(e.deleted, false)
           ORDER BY array_position($2, x.lang), (x.tenant = a.tenant) DESC LIMIT 1) t ON true",
    );
    params.push(Box::new(feed.languages.clone()));
    if let Some(w) = window {
        params.push(Box::new(w.partitions.clone()));
        params.push(Box::new(w.lo.clone()));
        params.push(Box::new(w.hi.clone()));
        let n = params.len();
        let _ = write!(
            head,
            "
         JOIN unnest(${}::bigint[], ${}::bigint[], ${n}::bigint[]) AS w(p, lo, hi)
           ON a.partition = w.p AND a.\"offset\" > w.lo AND a.\"offset\" <= w.hi",
            n - 2,
            n - 1
        );
    }
    let mut push = |sql: &mut String, clause: &str, p: Param| {
        params.push(p);
        let _ = write!(
            sql,
            " AND {}",
            clause.replace("$n", &format!("${}", params.len()))
        );
    };
    match &feed.set {
        TargetSet::Everything => {}
        TargetSet::Target { kind, id } => {
            push(&mut sql, "a.target_kind = $n", Box::new(*kind));
            push(&mut sql, "a.target_id = $n", Box::new(id.clone()));
        }
        TargetSet::Cluster { id, members } => {
            push(
                &mut sql,
                "a.target_kind = $n",
                Box::new(target_kind::ENTITY),
            );
            let ids: Vec<String> = std::iter::once(id).chain(members).cloned().collect();
            push(&mut sql, "a.target_id = ANY($n)", Box::new(ids));
        }
        TargetSet::Actor(key) => push(&mut sql, BY_ACTOR, Box::new(key.clone())),
        TargetSet::Talk(id) => {
            push(&mut sql, "a.target_kind = $n", Box::new(target_kind::PAGE));
            push(&mut sql, TALK_ROWS, Box::new(id.to_string()));
        }
        TargetSet::Titled { page: None, from } => {
            push(&mut sql, MOVED_FROM, Box::new(from.clone()));
        }
        TargetSet::Titled {
            page: Some(id),
            from,
        } => {
            // Two values in one parameter, so the clause stays one `push`.
            let both = vec![id.to_string(), from.clone()];
            let clause = format!(
                "((a.target_kind = {} AND {}) OR {})",
                target_kind::PAGE,
                TALK_ROWS.replace("$n", "($n::text[])[1]"),
                MOVED_FROM.replace("$n", "($n::text[])[2]")
            );
            push(&mut sql, &clause, Box::new(both));
        }
        TargetSet::Watched { entities, pages } => {
            // One parameter for both lists, so the clause stays one `push`: entities as
            // `e:{id}` and pages as `p:{id}`.
            let keys: Vec<String> = entities
                .iter()
                .map(|e| format!("e:{e}"))
                .chain(pages.iter().map(|p| format!("p:{p}")))
                .collect();
            push(
                &mut sql,
                "((a.target_kind = 1 AND ('e:' || a.target_id) = ANY($n))
                  OR (a.target_kind = 2 AND ('p:' || a.target_id) = ANY($n)))",
                Box::new(keys),
            );
        }
    }
    // A deleted page's or local entity's changes leave the lists, recent changes,
    // contributions and watchlists, for everyone, as MediaWiki moves a deleted page's
    // revisions out of `recentchanges`; its log events, the deletion's included, stay. A
    // single target's history keeps them: `prop=deletedrevisions` reads it there, for the
    // deletion group (0023 §8). Read-time, so an undeletion brings them back (16 §4.1;
    // 0020 §1, A19).
    let f = &feed.filters;
    if f.live_only
        || !matches!(
            feed.set,
            TargetSet::Target { .. }
                | TargetSet::Cluster { .. }
                | TargetSet::Talk(_)
                | TargetSet::Titled { .. }
        )
    {
        sql.push_str(DELETED_TARGETS_LEFT_OUT);
    }
    if !f.kinds.is_empty() && f.log_events {
        push(
            &mut sql,
            "(a.kind = ANY($n) OR (a.log_type IS NOT NULL AND a.logid IS NOT NULL))",
            Box::new(f.kinds.clone()),
        );
    } else if !f.kinds.is_empty() {
        push(&mut sql, "a.kind = ANY($n)", Box::new(f.kinds.clone()));
    }
    if !f.sources.is_empty() {
        push(&mut sql, "a.source = ANY($n)", Box::new(f.sources.clone()));
    }
    if let Some(r) = f.revid {
        push(
            &mut sql,
            "a.revid = $n",
            Box::new(i64::try_from(r).unwrap_or(i64::MAX)),
        );
    }
    if let Some(a) = &f.actor {
        push(&mut sql, BY_ACTOR, Box::new(a.clone()));
    }
    for a in [&f.exclude_actor, &f.exclude_own].into_iter().flatten() {
        push(&mut sql, NOT_BY_ACTOR, Box::new(a.clone()));
    }
    if let Some(t) = &f.tag {
        push(&mut sql, "$n = ANY(a.tags)", Box::new(t.clone()));
    }
    if !f.changed.is_empty() {
        let pattern = f
            .changed
            .iter()
            .map(Changed::pattern)
            .collect::<Vec<_>>()
            .join("|");
        push(&mut sql, "a.summary_args ~ $n", Box::new(pattern));
    }
    if let Some(j) = f.job {
        push(
            &mut sql,
            "a.job_id = $n",
            Box::new(i64::try_from(j).unwrap_or(i64::MAX)),
        );
    }
    if !f.target_kinds.is_empty() {
        push(
            &mut sql,
            "a.target_kind = ANY($n)",
            Box::new(f.target_kinds.clone()),
        );
    }
    if !f.entity_types.is_empty() {
        push(
            &mut sql,
            "e.type = ANY($n)",
            Box::new(f.entity_types.clone()),
        );
    }
    if let Some(t) = &f.log_type {
        push(&mut sql, "a.log_type = $n", Box::new(t.clone()));
    }
    if let Some(t) = &f.log_action {
        push(&mut sql, "a.log_action = $n", Box::new(t.clone()));
    }
    if let Some(key) = &f.setting {
        // The event's `changes` name each key set or unset (16 §2.3).
        push(
            &mut sql,
            "(a.log_type = 'settings' AND a.params->'changes' @> \
             jsonb_build_array(jsonb_build_object('key', $n::text)))",
            Box::new(key.clone()),
        );
    }
    for (flag, expr) in [
        (f.bot, "(a.bot OR 'bot' = ANY(a.tags))"),
        (f.minor, "(a.minor OR 'minor' = ANY(a.tags))"),
        (f.new, "a.new"),
        (f.patrolled, "a.patrolled"),
    ] {
        match flag {
            Flag::Only => {
                let _ = write!(sql, " AND coalesce({expr}, false)");
            }
            Flag::Not => {
                let _ = write!(sql, " AND NOT coalesce({expr}, false)");
            }
            Flag::Any => {}
        }
    }
    if let Some(s) = f.since {
        push(&mut sql, "a.time >= $n", Box::new(time_of(s)));
    }
    if let Some(u) = f.until {
        push(&mut sql, "a.time <= $n", Box::new(time_of(u)));
    }
    // What the viewer may see of the rows (0006 A31): the suppression events of its
    // groups, and no row on a target a confidential restriction hides from it.
    let suppressions = visible_suppressions(viewer, &mut params);
    let _ = write!(sql, " AND {suppressions}");
    if let Some(targets) = visible_targets(&viewer.hidden, &mut params) {
        let _ = write!(sql, " AND {targets}");
    }
    if let Some(c) = feed.cursor.filter(|_| window.is_none()) {
        let cmp = match feed.direction {
            Direction::Older => "<",
            Direction::Newer => ">",
        };
        params.push(Box::new(time_of(c.time)));
        params.push(Box::new(partition_to_db(c.partition)));
        params.push(Box::new(i64::try_from(c.offset).unwrap_or(i64::MAX)));
        let n = params.len();
        let _ = write!(
            sql,
            " AND (a.time, a.partition, a.\"offset\") {cmp} (${}, ${}, ${n})",
            n - 2,
            n - 1
        );
    }
    let order = match feed.direction {
        Direction::Older => "DESC",
        Direction::Newer => "ASC",
    };
    let limit = params.len() + 1;
    params.push(Box::new(
        i64::try_from(feed.limit.clamp(1, MAX_LIMIT) + 1).unwrap_or(i64::MAX),
    ));
    let (inner, outer) = if window.is_some() {
        (
            "a.partition, a.\"offset\"".to_string(),
            "partition, \"offset\"".to_string(),
        )
    } else {
        (
            format!("a.time {order}, a.partition {order}, a.\"offset\" {order}"),
            format!("time {order}, partition {order}, \"offset\" {order}"),
        )
    };
    let branch = |tenant: &str| {
        format!("({head} WHERE a.tenant = {tenant}{sql} ORDER BY {inner} LIMIT ${limit})")
    };
    let sql = if tenant.is_empty() {
        branch("$1")
    } else {
        format!(
            "{} UNION ALL {} ORDER BY {outer} LIMIT ${limit}",
            branch("$1"),
            branch("''")
        )
    };
    Built { sql, params }
}

/// Of the visibility bits of the record that holds a move's text, those about the text:
/// none while it can be read.
fn of_text(of: i16) -> i16 {
    use crate::activity::erased;
    use crate::moderation::bits;
    if of & bits::CONTENT == 0 {
        return 0;
    }
    of & (bits::CONTENT | bits::SUPPRESSED | erased::CONTENT)
}

fn row_of(r: &tokio_postgres::Row) -> Result<Row, String> {
    let u = |v: Option<i64>| -> Result<Option<u64>, String> {
        v.map(|n| from_db(n).map_err(|e| e.to_string())).transpose()
    };
    let status: Option<String> = r.get(32);
    // A move's: the offset of the record that holds its text, and that record's bits.
    let (text_offset, text_visibility) = match r.get::<_, Option<Vec<i64>>>("text_held").as_deref()
    {
        Some(&[offset, bits]) => (u(Some(offset))?, of_text(i16::try_from(bits).unwrap_or(0))),
        _ => (None, 0),
    };
    let target_kind: Option<i16> = r.get(7);
    let page_id: Option<i64> = r.get(34);
    let ns: Option<i32> = r.get(35);
    let title: Option<String> = r.get(36);
    let lang: Option<String> = r.get(37);
    let text: Option<String> = r.get(38);
    Ok(Row {
        time: micros(r.get(0)),
        partition: scatter_log_postgres::ids::partition_from_db(r.get(1)),
        offset: from_db(r.get(2)).map_err(|e| e.to_string())?,
        kind: r.get(3),
        source: r.get(4),
        revid: u(r.get(5))?,
        // Every record of a tenant's own partitions takes a log ID (0006 A24), but only a
        // log event's is a log entry's ID, as `rc_logid` is 0 on an edit in MediaWiki.
        logid: if r.get::<_, Option<String>>(25).is_some() {
            u(r.get(6))?
        } else {
            None
        },
        target: Target {
            kind: target_kind,
            id: r.get(8),
            member: r.get(9),
            entity_type: r.get(33),
            page_id: u(page_id)?,
            page: match (ns, title) {
                (Some(ns), Some(title)) => Some((ns, title)),
                _ => None,
            },
            label: match (text, lang) {
                (Some(text), Some(lang)) => Some((text, lang)),
                _ => None,
            },
        },
        // An account hidden for everyone is nobody; one an ACL hides from this viewer is
        // decided in `run`, which asks the viewer.
        actor: r.get::<_, Option<String>>(10).map(|key| {
            if status.as_deref() == Some("hidden") {
                ShownActor::hidden()
            } else {
                ShownActor::of_row(key, r.get(29), r.get("actor_raw"), r.get(30), r.get(31))
            }
        }),
        // Named, and hidden where the viewer may not see them, in `run`.
        operator: r
            .get::<_, Option<String>>(11)
            .map(|key| ShownActor::of_row(key, None, None, None, None)),
        requested_by: r
            .get::<_, Option<String>>(12)
            .map(|key| ShownActor::of_row(key, None, None, None, None)),
        job: u(r.get(13))?,
        summary_op: r.get(14),
        summary_args: r.get(15),
        comment: r.get(16),
        tags: r.get(17),
        minor: r.get::<_, Option<bool>>(18).unwrap_or(false)
            || r.get::<_, Vec<String>>(17).iter().any(|t| t == "minor"),
        bot: r.get::<_, Option<bool>>(19).unwrap_or(false)
            || r.get::<_, Vec<String>>(17).iter().any(|t| t == "bot"),
        new: r.get::<_, Option<bool>>(20).unwrap_or(false),
        top: r.get::<_, Option<bool>>("top").unwrap_or(false),
        size: r.get(21),
        delta: r.get(22),
        visibility: r.get(23),
        text_visibility,
        text_offset,
        patrolled: r.get(24),
        log_type: r.get(25),
        log_action: r.get(26),
        params: r.get(27),
        changes: r.get(28),
    })
}

/// The rows that are an account's to a reader: those it performed whose record's user is
/// not hidden (0023 §5; [`crate::moderation::bits::USER`]). A row whose user is hidden
/// names no actor to anyone ([`withhold`]), so a feed asked for by its actor does not
/// hold it either: it would say whose the row is, as the name would (16 §4.1; 0020 A27).
const BY_ACTOR: &str = "(a.actor_key = $n AND a.visibility & 4 = 0)";

/// The rows a feed keeps when it leaves an account's out: a row whose user is hidden
/// stays, since a feed without it would say whose it is ([`BY_ACTOR`]; 0020 A27).
const NOT_BY_ACTOR: &str = "(a.actor_key IS NULL OR a.actor_key <> $n OR a.visibility & 4 <> 0)";

/// The clause that leaves a deleted target's changes out of a list (see [`query`]): a row
/// that is a change (`edit`, `sync`, `erased`) whose page or local entity is deleted now,
/// or whose page is a thread homed on a deleted talk page or board, which goes with its
/// home in a list as at its own address (09 §4.4, §9.2;
/// [`crate::acl_read::HOME_STANDS`]). The page ID is cast only for a page target, inside
/// `CASE`, since SQL does not promise to evaluate the target kind's test first.
const DELETED_TARGETS_LEFT_OUT: &str = "
     AND NOT (a.kind IN ('edit', 'sync', 'erased') AND (
          EXISTS (SELECT 1 FROM view.page dp
                  WHERE a.target_kind = 2 AND dp.tenant = a.tenant AND dp.deleted
                    AND dp.page_id = CASE WHEN a.target_kind = 2 THEN a.target_id::bigint END)
       OR EXISTS (SELECT 1 FROM view.thread ht
                  LEFT JOIN view.page hp
                    ON hp.tenant = ht.tenant AND hp.page_id = ht.talk_page_id
                  LEFT JOIN view.gone hg ON hp.page_id IS NULL AND hg.tenant = ht.tenant
                    AND hg.kind = 2 AND hg.id = ht.talk_page_id::text
                  WHERE a.target_kind = 2 AND ht.tenant = a.tenant
                    AND ht.page_id = CASE WHEN a.target_kind = 2 THEN a.target_id::bigint END
                    AND ht.talk_page_id <> ht.page_id AND coalesce(hp.deleted, hg.deleted))
       OR EXISTS (SELECT 1 FROM view.entity de
                  WHERE a.target_kind = 1 AND de.tenant = a.tenant AND de.id = a.target_id
                    AND de.deleted)))";

/// Reads one page of a feed on a tenant, for a viewer.
pub async fn query<C: PgClient>(
    client: &C,
    tenant: &str,
    feed: &Feed,
    viewer: &Viewer,
) -> Result<Page, String> {
    let (out, more) = run(client, tenant, feed, viewer, None).await?;
    let next = more.then(|| out.last().map(Row::cursor)).flatten();
    Ok(Page { rows: out, next })
}

/// Runs a feed's query, in a stream's window when there is one: the page's rows, with
/// hidden usernames withheld, and whether more rows follow.
async fn run<C: PgClient>(
    client: &C,
    tenant: &str,
    feed: &Feed,
    viewer: &Viewer,
    window: Option<&Window>,
) -> Result<(Vec<Row>, bool), String> {
    // The accounts the feed is asked for by, decided before any row is read. A feed of
    // an account hidden from the viewer, or of the events about one, answers as one
    // asked for by no account: it is empty, as it is for a key that is no account's
    // (0128 A6, A10).
    let mut asked = asked_actors(feed);
    asked.extend(feed.filters.exclude_actor.clone());
    let unseen = hidden_among(client, tenant, viewer, &asked).await?;
    if asked_actors(feed).iter().any(|k| unseen.contains(k)) {
        return Ok((Vec::new(), false));
    }
    let run_as = as_run(feed, &unseen);
    let feed = &*run_as;
    let built = build_in(tenant, feed, viewer, window);
    let refs: Vec<&(dyn ToSql + Sync)> = built
        .params
        .iter()
        .map(|p| p.as_ref() as &(dyn ToSql + Sync))
        .collect();
    let rows = client
        .query(&built.sql, &refs)
        .await
        .map_err(|e| e.to_string())?;
    let limit = feed.limit.clamp(1, MAX_LIMIT);
    let mut out = Vec::with_capacity(rows.len().min(limit));
    for r in rows.iter().take(limit) {
        out.push(row_of(r)?);
    }
    // Hidden usernames (09 §6.3, §9.9): attributed to nobody for those outside the group,
    // as performers and as the accounts a rights or block event is about.
    let mut keys: Vec<String> = out
        .iter()
        .filter_map(|r| r.actor.as_ref()?.key().map(str::to_string))
        .collect();
    let about: Vec<String> = out
        .iter()
        .filter(|r| r.target.kind == Some(target_kind::ACTOR))
        .filter_map(|r| r.target.id.clone())
        .collect();
    // The operators of the subsidiaries' rows and the accounts their jobs were run for,
    // each an actor as any other is.
    let operators: Vec<String> = out
        .iter()
        .flat_map(|r| [r.operator.as_ref(), r.requested_by.as_ref()])
        .filter_map(|a| a?.key().map(str::to_string))
        .collect();
    keys.extend(about.iter().cloned());
    keys.extend(operators.iter().cloned());
    // What an event's parameters name may be an account too: a job's operator, the
    // account a nuke was of, the account a hidden event was about (0128 A10).
    for r in &out {
        if let Some(p) = &r.params {
            strings_of(p, &mut keys);
        }
    }
    keys.sort();
    keys.dedup();
    let hidden = hidden_among(client, tenant, viewer, &keys).await?;
    // The names of the accounts the events are about, for `User:{name}` titles, and of
    // the operators; a hidden one's is not used.
    let beside: Vec<String> = about.iter().chain(&operators).cloned().collect();
    let names = names_of(client, tenant, &beside).await?;
    for r in &mut out {
        withhold(r, &hidden, &names);
    }
    Ok((out, rows.len() > limit))
}

/// The accounts among `keys` that are hidden from the viewer: those an ACL of the tenant
/// or of the instance hides from them and, of those with no row here or on the instance,
/// which may be another tenant's, those that tenant hides, which are shown to nobody
/// outside it, in a feed as in any other answer (09 §9.9; 0128 A11).
async fn hidden_among<C: PgClient>(
    client: &C,
    tenant: &str,
    viewer: &Viewer,
    keys: &[String],
) -> Result<std::collections::HashSet<String>, String> {
    if keys.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let at = scatter_actors::Timestamp(micros(SystemTime::now()));
    let mut hidden = crate::acl_read::hidden_actors(client, tenant, keys, &viewer.who, at).await?;
    let here: std::collections::HashSet<String> =
        crate::queries::actors::names_here_or_shared(client, tenant, keys)
            .await
            .map_err(|e| crate::common::describe(&e))?
            .into_iter()
            .map(|row| row.0)
            .collect();
    let elsewhere: Vec<String> = keys
        .iter()
        .filter(|k| !hidden.contains(*k) && !here.contains(*k))
        .cloned()
        .collect();
    hidden.extend(crate::acl_read::hidden_elsewhere(client, tenant, &elsewhere, at).await?);
    Ok(hidden)
}

/// The feed as it is run for a viewer from whom the accounts of `unseen` are hidden. One
/// that leaves such an account's rows out leaves nothing out, as one that leaves out a
/// key that is no account's does: a feed without the rows would say which rows are the
/// account's, and an empty one that the key is a hidden account's (09 §9.9; 0128 A13).
fn as_run<'a>(
    feed: &'a Feed,
    unseen: &std::collections::HashSet<String>,
) -> std::borrow::Cow<'a, Feed> {
    match &feed.filters.exclude_actor {
        Some(k) if unseen.contains(k) => {
            let mut whole = feed.clone();
            whole.filters.exclude_actor = None;
            std::borrow::Cow::Owned(whole)
        }
        _ => std::borrow::Cow::Borrowed(feed),
    }
}

/// The names of these accounts on the tenant, else on the instance, for those that have
/// one.
async fn names_of<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
) -> Result<std::collections::HashMap<String, String>, String> {
    if keys.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    Ok(client
        .query(
            // The instance's row first, so that the tenant's own, read after it, is the
            // one kept.
            "SELECT actor_key, name FROM view.actor
             WHERE tenant IN ($1, '') AND actor_key = ANY($2) AND name IS NOT NULL
             ORDER BY tenant",
            &[&tenant, &keys],
        )
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
        .collect())
}

/// Withholds from a row what its viewer may not see of the accounts it names, those in
/// `hidden`, and names the others it names beside its own actor (09 §6.3, §9.9).
fn withhold(
    r: &mut Row,
    hidden: &std::collections::HashSet<String>,
    names: &std::collections::HashMap<String, String>,
) {
    // A record whose own actor is hidden (0023 §5) and an account an ACL hides from this
    // viewer are the same to a serializer: an actor with no key (0128 A6).
    let by_hidden = r
        .actor
        .as_ref()
        .and_then(ShownActor::key)
        .is_some_and(|k| hidden.contains(k));
    if by_hidden || (r.actor.is_some() && r.visibility & crate::moderation::bits::USER != 0) {
        r.actor = Some(ShownActor::hidden());
    }
    // The operator of a subsidiary's row and the account its job was run for: named, or
    // hidden with no key, as the row's own actor is (09 §9.9; 0128 A9).
    for beside in [&mut r.operator, &mut r.requested_by] {
        if let Some(k) = beside
            .as_ref()
            .and_then(ShownActor::key)
            .map(str::to_string)
        {
            *beside = Some(if hidden.contains(&k) {
                ShownActor::hidden()
            } else {
                ShownActor::of_row(k.clone(), names.get(&k).cloned(), None, None, None)
            });
        }
    }
    // No parameter names a hidden account either: a job's operator and the account it
    // was run on, and what a hidden event was about (`of`), are as the row's own (0128
    // A10).
    if let Some(p) = &mut r.params {
        scrub(p, hidden);
    }
    if r.target.kind == Some(target_kind::ACTOR)
        && let Some(k) = r.target.id.clone()
    {
        // A hidden account's events name no target and carry no comment: its key leads
        // to the account as its name does, and a block's reason or a rights change's
        // says of the person what the name would (09 §6.3; 0023 A26; 0128 A6).
        if hidden.contains(&k) {
            r.visibility |= crate::moderation::bits::COMMENT;
            r.comment = None;
            r.summary_args = None;
            r.target.id = None;
            r.target.label = None;
        } else if let Some(n) = names.get(&k) {
            r.target.label = Some((n.clone(), String::new()));
        }
    }
}

impl Row {
    /// The key of the row's actor, where the viewer may see who it is; `None` for a hidden
    /// actor and for an erased attestation.
    #[must_use]
    pub fn actor_key(&self) -> Option<&str> {
        self.actor.as_ref().and_then(ShownActor::key)
    }

    /// Whether the row's actor is withheld from the viewer: its account is hidden from
    /// them, or the record's own actor is (0023 §5).
    #[must_use]
    pub fn actor_hidden(&self) -> bool {
        self.visibility & crate::moderation::bits::USER != 0
            || self.actor.as_ref().is_some_and(ShownActor::is_hidden)
    }
}

/// The accounts a feed is of: its target set's, as the performer or as the target, and
/// the one its filter keeps (0128 A10). The one a filter leaves out is [`as_run`]'s.
fn asked_actors(feed: &Feed) -> Vec<String> {
    let mut keys = Vec::new();
    match &feed.set {
        TargetSet::Actor(k) => keys.push(k.clone()),
        TargetSet::Target { kind, id } if *kind == target_kind::ACTOR => keys.push(id.clone()),
        _ => {}
    }
    keys.extend(feed.filters.actor.clone());
    keys
}

/// Every string in `v`, at any depth, onto `out`.
fn strings_of(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|v| strings_of(v, out)),
        Value::Object(m) => m.values().for_each(|v| strings_of(v, out)),
        _ => {}
    }
}

/// Takes out of `v`, at any depth, each string that is the key of an account in
/// `hidden`: null in its place.
fn scrub(v: &mut Value, hidden: &std::collections::HashSet<String>) {
    match v {
        Value::String(s) if hidden.contains(s.as_str()) => *v = Value::Null,
        Value::Array(a) => a.iter_mut().for_each(|v| scrub(v, hidden)),
        Value::Object(m) => m.values_mut().for_each(|v| scrub(v, hidden)),
        _ => {}
    }
}

/// Where a stream has read to (16 §4.4): for each partition, the highest offset it has
/// passed, `-1` when none. A partition it does not name is read from its start.
pub type Marks = BTreeMap<u64, i64>;

/// The marks as a stream's event ID carries them: `{"partition": offset, …}`.
#[must_use]
pub fn marks_token(marks: &Marks) -> String {
    let fields: Vec<String> = marks.iter().map(|(p, o)| format!("\"{p}\":{o}")).collect();
    format!("{{{}}}", fields.join(","))
}

/// Parses an event ID; `None` for one a stream did not issue.
#[must_use]
pub fn parse_marks(token: &str) -> Option<Marks> {
    let v: Value = serde_json::from_str(token).ok()?;
    let mut marks = Marks::new();
    for (p, o) in v.as_object()? {
        marks.insert(p.parse().ok()?, o.as_i64().filter(|o| *o >= -1)?);
    }
    Some(marks)
}

/// For each partition `tenant` reads, its own and the instance's, the highest offset of
/// an activity row past its mark in `from`; a partition with no such row keeps its mark,
/// and one `from` does not name starts at `-1`.
async fn tops<C: PgClient>(client: &C, tenant: &str, from: &Marks) -> Result<Marks, String> {
    let partitions: Vec<i64> = scatter_log_postgres::registry::read_by(client, tenant)
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(|r| scatter_log_postgres::ids::partition_to_db(r.partition))
        .collect();
    let lo: Vec<i64> = partitions
        .iter()
        .map(|p| {
            from.get(&scatter_log_postgres::ids::partition_from_db(*p))
                .copied()
                .unwrap_or(-1)
        })
        .collect();
    // Two index-only probes of the primary key per partition.
    let rows = client
        .query(
            "SELECT m.p, m.o, greatest(
                      (SELECT max(a.\"offset\") FROM view.activity a
                        WHERE a.tenant = $1 AND a.partition = m.p AND a.\"offset\" > m.o),
                      (SELECT max(a.\"offset\") FROM view.activity a
                        WHERE a.tenant = '' AND a.partition = m.p AND a.\"offset\" > m.o))
               FROM unnest($2::bigint[], $3::bigint[]) AS m(p, o)",
            &[&tenant, &partitions, &lo],
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .map(|r| {
            let top: Option<i64> = r.get(2);
            (
                scatter_log_postgres::ids::partition_from_db(r.get(0)),
                top.unwrap_or_else(|| r.get(1)),
            )
        })
        .collect())
}

/// Where a stream that starts now starts: the newest activity row of each partition the
/// tenant reads.
///
/// # Errors
///
/// The database's.
pub async fn marks_now<C: PgClient>(client: &C, tenant: &str) -> Result<Marks, String> {
    tops(client, tenant, &Marks::new()).await
}

/// The rows of a feed written since `marks`, for a stream (16 §4.4): at most the feed's
/// limit, in commit order within each partition, with the marks to read from next. The
/// feed's direction and cursor do not apply. The marks pass every row read, the ones the
/// feed's filters left out included, so an idle or narrow stream does not read them
/// again; when the page is full they stop at the last row returned of each partition.
///
/// # Errors
///
/// The database's.
pub async fn since<C: PgClient>(
    client: &C,
    tenant: &str,
    feed: &Feed,
    viewer: &Viewer,
    marks: &Marks,
) -> Result<(Vec<Row>, Marks), String> {
    let tops = tops(client, tenant, marks).await?;
    let moved: Vec<(u64, i64, i64)> = tops
        .iter()
        .map(|(p, hi)| (*p, marks.get(p).copied().unwrap_or(-1), *hi))
        .filter(|(_, lo, hi)| hi > lo)
        .collect();
    if moved.is_empty() {
        return Ok((Vec::new(), tops));
    }
    let window = Window {
        partitions: moved.iter().map(|m| partition_to_db(m.0)).collect(),
        lo: moved.iter().map(|m| m.1).collect(),
        hi: moved.iter().map(|m| m.2).collect(),
    };
    let (rows, more) = run(client, tenant, feed, viewer, Some(&window)).await?;
    if !more {
        return Ok((rows, tops));
    }
    // A full page: only what was returned is passed.
    let mut next = tops;
    for (p, lo, _) in &moved {
        next.insert(*p, *lo);
    }
    for r in &rows {
        next.insert(r.partition, i64::try_from(r.offset).unwrap_or(i64::MAX));
    }
    Ok((rows, next))
}

/// Parses a timestamp as MediaWiki's API takes them (compat §2.4): ISO 8601 with a `Z`
/// or an offset, or the 14-digit `YYYYMMDDHHMMSS`. Returns µs since the epoch.
#[must_use]
pub fn parse_timestamp(s: &str) -> Option<u64> {
    let s = s.trim();
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    if s.len() == 14 && digits.len() == 14 {
        return civil(&digits, 0);
    }
    // 2026-09-25T00:43:32Z, 2026-09-25T00:43:32.123Z, 2026-09-25T00:43:32+02:00,
    // 2026-09-25 00:43:32
    let (main, zone) = if let Some(i) = s.find(['Z', 'z']) {
        (&s[..i], 0i64)
    } else if let Some(i) = s.get(10..).unwrap_or("").rfind(['+', '-']) {
        let (m, z) = s.split_at(10 + i);
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let zd: Vec<i64> = z[1..].split(':').map(|p| p.parse().unwrap_or(0)).collect();
        let hh = zd.first().copied().unwrap_or(0);
        let mm = zd.get(1).copied().unwrap_or(0);
        (m, sign * (hh * 3600 + mm * 60))
    } else {
        (s, 0)
    };
    let (main, frac) = main.split_once('.').unwrap_or((main, ""));
    let d: String = main.chars().filter(char::is_ascii_digit).collect();
    if d.len() < 8 {
        return None;
    }
    let mut padded = d;
    while padded.len() < 14 {
        padded.push('0');
    }
    let frac_micros: u64 = {
        let mut f: String = frac.chars().filter(char::is_ascii_digit).collect();
        f.truncate(6);
        while f.len() < 6 {
            f.push('0');
        }
        f.parse().unwrap_or(0)
    };
    civil(&padded, -zone).map(|m| m + frac_micros)
}

/// µs since the epoch of `YYYYMMDDHHMMSS`, shifted by `shift` seconds.
fn civil(d: &str, shift: i64) -> Option<u64> {
    let n = |a: usize, b: usize| d.get(a..b)?.parse::<i64>().ok();
    let (y, m, day) = (n(0, 4)?, n(4, 6)?, n(6, 8)?);
    let (hh, mm, ss) = (n(8, 10)?, n(10, 12)?, n(12, 14)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Howard Hinnant's days-from-civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hh * 3600 + mm * 60 + ss + shift;
    u64::try_from(secs).ok().map(|s| s * 1_000_000)
}

/// MediaWiki's 14-digit timestamp from µs since the epoch.
#[must_use]
pub fn mw_timestamp(micros: u64) -> String {
    let iso = iso8601(micros);
    iso.chars().filter(char::is_ascii_digit).collect()
}

/// `YYYY-MM-DDTHH:MM:SSZ` from µs since the epoch.
#[must_use]
pub fn iso8601(micros: u64) -> String {
    let secs = micros / 1_000_000;
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0128 A10, A13; 09 §9.9: a hidden account's key is in no parameter of an event, at
    // any depth; a feed that names it as its target is of it, and one that leaves its
    // rows out is run with nothing left out.
    #[test]
    fn a_hidden_account_is_in_no_parameter_and_no_filter() {
        let hidden: std::collections::HashSet<String> =
            std::iter::once("iss:7".to_string()).collect();
        let mut params = serde_json::json!({
            "args": {"operator": "iss:7", "target": "iss:7", "limit": 5},
            "of": {"kind": target_kind::ACTOR, "id": "iss:7"},
            "others": ["iss:8", "iss:7"],
        });
        let mut found = Vec::new();
        strings_of(&params, &mut found);
        assert!(found.contains(&"iss:7".to_string()) && found.contains(&"iss:8".to_string()));
        scrub(&mut params, &hidden);
        assert!(!params.to_string().contains("iss:7"), "{params}");
        assert_eq!(params["others"][0], "iss:8");
        assert_eq!(params["args"]["limit"], 5);

        // 0128 A13: a feed that leaves a hidden account's rows out is of no account, and
        // is run with nothing left out; one that leaves out an account the viewer may
        // see is run as asked.
        let mut feed = Feed::everything(1);
        feed.filters.exclude_actor = Some("iss:7".into());
        assert!(asked_actors(&feed).is_empty());
        assert_eq!(as_run(&feed, &hidden).filters.exclude_actor, None);
        assert_eq!(*as_run(&feed, &std::collections::HashSet::new()), feed);
        feed.filters.exclude_actor = Some("iss:8".into());
        assert_eq!(*as_run(&feed, &hidden), feed);
        let mut feed = Feed::everything(1);
        feed.set = TargetSet::Target {
            kind: target_kind::ACTOR,
            id: "iss:7".into(),
        };
        assert_eq!(asked_actors(&feed), ["iss:7"]);
        // The reader's own exclusion asks about no account.
        let mut feed = Feed::everything(1);
        feed.filters.exclude_own = Some("iss:7".into());
        assert!(asked_actors(&feed).is_empty());
    }

    // 16 §4.1; 0020 A21: `changed` names a part of a change set's summary, optionally
    // by key, and finds it among the summary's parts and their comma-separated keys.
    #[test]
    fn changed_parts_parse_and_match() {
        assert_eq!(
            Changed::parse("labels"),
            Some(Changed {
                part: "labels".into(),
                key: None
            })
        );
        assert_eq!(
            Changed::parse("claims:P31").unwrap().key.as_deref(),
            Some("P31")
        );
        assert_eq!(Changed::parse("everything"), None);
        assert_eq!(Changed::parse("labels:"), None);
        assert_eq!(Changed::parse("labels:en|.*"), None, "a key is a code");
        assert_eq!(
            Changed::parse("labels:en").unwrap().pattern(),
            "(^| )labels:([^ ]*,)?en(,| |$)"
        );
        assert_eq!(
            Changed::parse("sitelinks").unwrap().pattern(),
            "(^| )sitelinks:"
        );
    }

    // 16 §4.1; 0020 §1 (A19, A26): a list leaves out the change rows of a deleted page,
    // of a thread whose home is deleted and of a deleted entity; a single target's
    // history keeps them, unless its caller asks for the live ones only.
    #[test]
    fn a_single_targets_history_keeps_a_deleted_targets_changes_unless_asked() {
        let sql = |feed: &Feed| build_in("librarybase", feed, &Viewer::default(), None).sql;
        assert!(sql(&Feed::everything(50)).contains(DELETED_TARGETS_LEFT_OUT));
        for (kind, id) in [(target_kind::PAGE, "7"), (target_kind::ENTITY, "Q7")] {
            let mut feed = Feed::everything(50);
            feed.set = TargetSet::Target {
                kind,
                id: id.into(),
            };
            let kept = sql(&feed);
            assert!(!kept.contains(DELETED_TARGETS_LEFT_OUT), "{kept}");
            feed.filters.live_only = true;
            let left_out = sql(&feed);
            assert!(left_out.contains(DELETED_TARGETS_LEFT_OUT), "{left_out}");
            // The clause leaves out change rows alone: a log event, the deletion's
            // among them, is of none of its kinds.
            assert!(
                DELETED_TARGETS_LEFT_OUT.contains("a.kind IN ('edit', 'sync', 'erased')"),
                "{DELETED_TARGETS_LEFT_OUT}"
            );
        }
    }

    // 16 §4.1; 0020 §1 (A27); 0023 §5: a feed asked for by its actor, as its set or as a
    // filter, has no row whose user is hidden, and one that leaves an account's rows out
    // keeps such a row.
    #[test]
    fn a_row_whose_user_is_hidden_is_no_accounts() {
        assert_eq!(
            crate::moderation::bits::USER,
            4,
            "the bit the clauses spell"
        );
        let sql = |feed: &Feed| build_in("librarybase", feed, &Viewer::default(), None).sql;
        let mut of = Feed::everything(50);
        of.set = TargetSet::Actor("iss:7".into());
        let mut by = Feed::everything(50);
        by.filters.actor = Some("iss:7".into());
        for feed in [&of, &by] {
            let s = sql(feed);
            assert!(
                s.contains("a.actor_key = $") && s.contains("a.visibility & 4 = 0"),
                "{s}"
            );
        }
        let mut without = Feed::everything(50);
        without.filters.exclude_actor = Some("iss:7".into());
        let s = sql(&without);
        assert!(s.contains("OR a.visibility & 4 <> 0)"), "{s}");
        assert!(!sql(&Feed::everything(50)).contains("a.visibility & 4"));
    }

    // 16 §4.4 (0020 A23): a stream's event ID is the vector of per-partition marks.
    #[test]
    fn marks_round_trip() {
        let marks: Marks = [(u64::MAX, 41), (7, -1)].into_iter().collect();
        let token = marks_token(&marks);
        assert_eq!(token, "{\"7\":-1,\"18446744073709551615\":41}");
        assert_eq!(parse_marks(&token), Some(marks));
        assert_eq!(parse_marks("{}"), Some(Marks::new()));
        assert_eq!(parse_marks("{\"x\":1}"), None);
        assert_eq!(parse_marks("{\"1\":-2}"), None);
        assert_eq!(parse_marks("1|2|3"), None);
    }

    // 16 §4.4: a stream's query reads its window by the primary key, in commit order,
    // under the feed's filters and without its cursor.
    #[test]
    fn a_window_is_read_in_commit_order() {
        let mut feed = Feed::everything(50);
        feed.filters.kinds = vec!["edit".into()];
        feed.cursor = Some(Cursor {
            time: 5,
            partition: 2,
            offset: 3,
        });
        let w = Window {
            partitions: vec![2],
            lo: vec![10],
            hi: vec![12],
        };
        let b = build_in("librarybase", &feed, &Viewer::default(), Some(&w));
        assert!(
            b.sql
                .contains("JOIN unnest($3::bigint[], $4::bigint[], $5::bigint[]) AS w(p, lo, hi)"),
            "{}",
            b.sql
        );
        assert!(b.sql.contains("a.kind = ANY($6)"), "{}", b.sql);
        assert!(
            b.sql.contains("ORDER BY a.partition, a.\"offset\" LIMIT"),
            "{}",
            b.sql
        );
        assert!(
            b.sql.contains(" ORDER BY partition, \"offset\" LIMIT"),
            "{}",
            b.sql
        );
        assert!(
            !b.sql.contains("(a.time, a.partition"),
            "no cursor: {}",
            b.sql
        );
    }

    #[test]
    fn cursors_round_trip() {
        let c = Cursor {
            time: 1_700_000_000_000_000,
            partition: 0x1002,
            offset: 42,
        };
        assert_eq!(Cursor::parse(&c.token()), Some(c));
        assert_eq!(Cursor::parse("x"), None);
        assert_eq!(Cursor::parse("1|2"), None);
        assert_eq!(Cursor::parse("1|2|3|4"), None);
    }

    #[test]
    fn timestamps_parse_both_shapes() {
        let t = parse_timestamp("2026-09-25T00:43:32Z").unwrap();
        assert_eq!(iso8601(t), "2026-09-25T00:43:32Z");
        assert_eq!(mw_timestamp(t), "20260925004332");
        assert_eq!(parse_timestamp("20260925004332"), Some(t));
        assert_eq!(parse_timestamp("2026-09-25 00:43:32"), Some(t));
        assert_eq!(
            parse_timestamp("2026-09-25T02:43:32+02:00"),
            Some(t),
            "an offset is applied"
        );
        assert_eq!(parse_timestamp("2026-09-25T00:43:32.5Z"), Some(t + 500_000));
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_timestamp("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_timestamp("nope"), None);
    }

    #[test]
    fn flags_from_show() {
        let show = vec!["bot".to_string(), "!minor".to_string()];
        assert_eq!(Flag::from_show(&show, "bot"), Flag::Only);
        assert_eq!(Flag::from_show(&show, "minor"), Flag::Not);
        assert_eq!(Flag::from_show(&show, "new"), Flag::Any);
    }

    #[test]
    fn the_query_parameterizes_every_filter() {
        let mut feed = Feed::everything(50);
        feed.filters.kinds = vec!["edit".into()];
        feed.filters.actor = Some("librarybase:7".into());
        feed.filters.tag = Some("bot".into());
        feed.filters.bot = Flag::Not;
        feed.filters.since = Some(1);
        feed.cursor = Some(Cursor {
            time: 5,
            partition: 2,
            offset: 3,
        });
        let b = build("librarybase", &feed, &Viewer::default());
        assert!(!b.sql.contains("librarybase:7"), "no interpolated values");
        assert!(b.sql.contains("a.kind = ANY($3)"));
        assert!(
            b.sql
                .contains("NOT coalesce((a.bot OR 'bot' = ANY(a.tags)), false)")
        );
        assert!(b.sql.contains("< ($8, $9, $10)"), "{}", b.sql);
        assert!(b.sql.ends_with("LIMIT $11"));
        assert_eq!(b.params.len(), 11);
        feed.direction = Direction::Newer;
        let b = build("librarybase", &feed, &Viewer::default());
        assert!(b.sql.contains("> ($8, $9, $10)"));
        assert!(b.sql.contains("ORDER BY a.time ASC"));
    }

    // 16 §4.2; 19 §3.3 (0020 A22): an entity's history is the entity and its cluster's
    // other members in one condition, and keeps a deleted member's rows.
    #[test]
    fn a_cluster_is_one_condition_over_its_members() {
        let mut feed = Feed::everything(50);
        feed.set = TargetSet::Cluster {
            id: "Q6".into(),
            members: vec!["WDQ42".into()],
        };
        let b = build("librarybase", &feed, &Viewer::default());
        assert!(
            b.sql
                .contains("a.target_kind = $3 AND a.target_id = ANY($4)"),
            "{}",
            b.sql
        );
        assert!(!b.sql.contains("de.deleted"), "{}", b.sql);
        assert!(!b.sql.contains("WDQ42"), "no interpolated values");
    }

    #[test]
    fn the_tenant_and_the_instance_are_read_as_two_limited_branches() {
        let feed = Feed::everything(50);
        let b = build("librarybase", &feed, &Viewer::default());
        assert!(!b.sql.contains("IN ($1, '')"), "{}", b.sql);
        assert_eq!(b.sql.matches(" UNION ALL ").count(), 1, "{}", b.sql);
        assert!(b.sql.contains("WHERE a.tenant = $1"), "{}", b.sql);
        assert!(b.sql.contains("WHERE a.tenant = ''"), "{}", b.sql);
        let limit = format!("LIMIT ${}", b.params.len());
        assert_eq!(b.sql.matches(&limit).count(), 3, "{}", b.sql);
        let one = build("", &feed, &Viewer::default());
        assert!(!one.sql.contains("UNION"), "{}", one.sql);
        assert!(one.sql.contains("WHERE a.tenant = $1"), "{}", one.sql);
    }

    #[test]
    fn hidden_targets_are_left_out() {
        let feed = Feed::everything(50);
        let none = build("librarybase", &feed, &Viewer::default());
        let mut viewer = Viewer::default();
        viewer.hidden.pages.insert(7);
        viewer.hidden.namespaces.insert(4);
        let b = build("librarybase", &feed, &viewer);
        assert!(
            b.sql
                .contains("(a.target_kind = 2 AND a.target_id = ANY($4))"),
            "{}",
            b.sql
        );
        assert!(b.sql.contains("AND x.ns = ANY($5))"), "{}", b.sql);
        assert_eq!(b.params.len(), none.params.len() + 2);
        viewer.hidden.tenant = true;
        let b = build("librarybase", &feed, &viewer);
        assert!(b.sql.contains(" AND false"));
        assert_eq!(b.params.len(), none.params.len());
    }

    /// The one statement of the row rules (0006 A31): nothing when nothing is hidden,
    /// `false` for a private tenant, and otherwise every rule that applies, each null-safe,
    /// with its parameters numbered after the caller's.
    #[test]
    fn visible_targets_states_each_rule_once() {
        let mut params: Vec<Param> = vec![Box::new("x")];
        assert_eq!(visible_targets(&Hidden::default(), &mut params), None);
        let private = Hidden {
            tenant: true,
            ..Hidden::default()
        };
        assert_eq!(
            visible_targets(&private, &mut params).as_deref(),
            Some("false")
        );
        assert_eq!(params.len(), 1);
        let mut h = Hidden {
            all_pages: true,
            ..Hidden::default()
        };
        h.entities.insert("Q5".into());
        h.acl_keys.insert("acl:set:8".into());
        h.graphs.insert("mirror/wikidata".into());
        h.namespaces.insert(122);
        let sql = visible_targets(&h, &mut params).unwrap();
        assert_eq!(params.len(), 5, "keys, entities, types and graphs: {sql}");
        assert!(sql.starts_with("NOT (coalesce(("), "{sql}");
        assert!(
            sql.contains(
                "a.target_kind = 2 OR (a.target_kind = 5 AND a.params->'of'->>'kind' = '2')"
            ),
            "all pages hidden: {sql}"
        );
        assert!(
            !sql.contains("x.ns = ANY"),
            "no page rule under all_pages: {sql}"
        );
        assert!(
            sql.contains("a.target_kind IS NULL AND a.target_id = ANY($2)"),
            "{sql}"
        );
        assert!(
            sql.contains("a.target_kind = 1 AND a.target_id = ANY($3)"),
            "{sql}"
        );
        assert!(
            sql.contains("FROM view.entity x") && sql.contains(" = ANY($4)"),
            "an entity namespace, by type: {sql}"
        );
        assert!(sql.contains("named_p.name = ANY($5)"), "{sql}");
    }
}
