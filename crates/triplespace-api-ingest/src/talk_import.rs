//! The talk pages of an adopted or imported wiki, converted comment by comment into
//! threads (0090 §10; 0035 A13; 0008 §9): a talk page's revisions are replayed through a
//! line-level blame, its current text split into comments, each post attributed to the
//! account that wrote it (0090 §6–§7), and the planned records written through the one
//! thread writer as an import (14 §1.2).
//!
//! The adoption job writes entity and document page revisions, and the import job writes
//! document pages (`crates/scatter-ingest`); this runs once either has, before the job's
//! finish record (0104 A8; 0035 A18), as work its host hands the job, because the thread
//! writer lives above the ingester (22 §1.2). A talk page is converted once: a page whose
//! threads already carry its `imported_from.page` is skipped, wherever they are homed now,
//! so a re-run converts nothing twice and brings back nothing that was erased of the first
//! (0126 A67). A thread erased whole no longer says which page it came from, so a page whose
//! threads all were is one the tenant does not know. An import converts it as one not seen
//! before (0126 A67); an adoption leaves it where the thread was an earlier adoption's, and
//! says so (0035 A17).
//!
//! The home of a converted page is its subject's talk page: an actor target for `User
//! talk:Name` ([`Target::Actor`], 0019 §1), and the subject page's ID for every other talk
//! namespace. A subject the job did not write (a user with no account, a page it deferred)
//! leaves the talk page deferred, with the reason counted.
//!
//! Who a comment's author is depends on where the page came from ([`Authors`]): an
//! adopted wiki's accounts are the tenant's own, under its issuer (0035 §5); an imported
//! page's authors are a registered issuer's accounts where the source is one, and
//! `imported` surrogates otherwise (0007 §5), minted here as the import job mints them.

use std::collections::BTreeMap;

use mwdump::{Page, Revision as DumpRevision};
use scatter_actors::ActorKey;
use scatter_ingest::IngestStore;
use scatter_ingest::adopt::Author;
use scatter_ingest::import::surrogate;
use scatter_ingest::write::{Attestation, Request};
use scatter_log_postgres::{log, reads};
use scatter_projection::{Backend, Pipeline};
use scatter_talk::{
    Blame, Conversion, Markup, Options, Revision, Site, Stamp, Zone, attribute, convert,
};
use scatter_talk_import::{PlannedThread, Source, plan};
use scatter_threads::{Limits, PAYLOAD_THREAD, Target, Writer};
use scatter_titles::Namespaces;
use triplespace_projections::threads::{read_record, target_columns, text};
use triplespace_projections::{PgCx, queries};

use crate::PgIngest;
use crate::accounts::PAYLOAD_ERASE;
use crate::threads::{ThreadError, ThreadWrite, write};

/// Why a talk page could not be converted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TalkError {
    /// The thread writer refused.
    #[error(transparent)]
    Thread(#[from] ThreadError),
    /// The store refused.
    #[error(transparent)]
    Ingest(#[from] scatter_ingest::IngestError),
    /// The database refused.
    #[error("database: {0}")]
    Db(#[from] tokio_postgres::Error),
    /// The log refused.
    #[error(transparent)]
    Log(#[from] scatter_log::store::StoreError),
    /// A projection, or the unit of work, failed.
    #[error(transparent)]
    Projection(#[from] scatter_projection::ProjectionError),
    /// A record could not be read.
    #[error("{0}")]
    Record(String),
}

/// How the conversion of one talk page ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TalkOutcome {
    /// Converted: how many threads and posts were written.
    Converted {
        /// Threads created, the header included.
        threads: u64,
        /// Records written, `create`s included.
        posts: u64,
        /// The reason of each section, or of the page, that fell back to one post
        /// (0090 §4).
        fallbacks: Vec<&'static str>,
    },
    /// Already converted by an earlier run.
    Present {
        /// Whether the source has a later revision of it than the one converted.
        went_on: bool,
    },
    /// Not converted, and why.
    Deferred(String),
}

impl TalkOutcome {
    /// A page converted from the revision its threads say, of which the source has `current`
    /// now.
    fn present(converted: Option<u64>, current: u64) -> Self {
        Self::Present {
            went_on: converted.is_some_and(|revision| revision < current),
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// The counts of a run.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TalkCounts {
    /// Pages converted.
    pub pages: u64,
    /// Pages already present.
    pub present: u64,
    /// Those of them with a later revision than the one that was converted: what was said on
    /// the source since is not here, as no page is converted twice.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub went_on: u64,
    /// Threads created.
    pub threads: u64,
    /// Records written.
    pub posts: u64,
    /// Pages deferred, by reason.
    pub deferred: BTreeMap<String, u64>,
    /// Sections and pages that would not split and became one post, by reason (0090 §4).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fallbacks: BTreeMap<String, u64>,
}

impl TalkCounts {
    fn add(&mut self, outcome: &TalkOutcome) {
        match outcome {
            TalkOutcome::Converted {
                threads,
                posts,
                fallbacks,
            } => {
                self.pages += 1;
                self.threads += threads;
                self.posts += posts;
                for why in fallbacks {
                    *self.fallbacks.entry((*why).to_string()).or_default() += 1;
                }
            }
            TalkOutcome::Present { went_on } => {
                self.present += 1;
                self.went_on += u64::from(*went_on);
            }
            TalkOutcome::Deferred(why) => *self.deferred.entry(why.clone()).or_default() += 1,
        }
    }
}

/// What the operator of a conversion from a dump says of the source wiki (0090 §5, A8): a
/// dump's `<siteinfo>` has no timezone, no namespace aliases and no special-page aliases,
/// so these come from whoever starts the job. Each is optional: a conversion without them
/// reads unzoned timestamps as UTC and knows the dump's names and the English ones.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WikiNames {
    /// The wiki's timezone, a tz database name (`Europe/Berlin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Aliases of the User namespace (`Benutzerin`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user: Vec<String>,
    /// Aliases of the User talk namespace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_talk: Vec<String>,
    /// Aliases of the Special namespace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub special: Vec<String>,
    /// The wiki's names for `Special:Contributions` (`Beiträge`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributions: Vec<String>,
}

impl WikiNames {
    /// Whether the operator said nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == WikiNames::default()
    }
}

/// A source wiki as a conversion reads it: the site, for signatures, and the splitter's
/// options, whose DiscussionTools switch time is in the wiki's timezone (0090 §9).
#[derive(Debug, Clone)]
pub struct Wiki {
    /// The site (0090 §5).
    pub site: Site,
    /// The options of each conversion.
    pub options: Options,
}

impl Wiki {
    /// English names, UTC.
    #[must_use]
    pub fn english() -> Self {
        Wiki {
            site: Site::english(),
            options: Options::default(),
        }
    }
}

/// The timezone a name gives.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a timezone in the tz database (ts-unknown-timezone)")]
pub struct UnknownTimezone(pub String);

/// DiscussionTools' format switch, `$wgDiscussionToolsTimestampFormatSwitchTime`'s default:
/// midnight on this date, in the wiki's local time (0090 §9).
const DT_SWITCH: (i16, i8, i8) = (2022, 7, 12);

/// The last year a zone's transitions are read to. A zone with a daylight-saving rule has
/// transitions without end; its abbreviations are all seen long before.
const LAST_YEAR: i16 = 2037;

/// A timezone as the splitter takes one (0090 A8; 13 §5.16): the offset of a timestamp
/// that prints no zone, every abbreviation the zone has printed with its offset, and the
/// DiscussionTools switch time in the zone, as UTC.
///
/// The offset without a zone is the zone's standard time as it stands at the end of the
/// database's rules, since one number cannot follow daylight saving; MediaWiki's
/// signatures print their zone, so this is read only for older or hand-written ones. An
/// abbreviation that has meant several offsets means the latest.
///
/// # Errors
///
/// [`UnknownTimezone`] for a name the bundled tz database does not have.
pub fn zone_of(name: &str) -> Result<(Zone, Stamp), UnknownTimezone> {
    use jiff::tz::{Dst, TimeZone};
    let unknown = || UnknownTimezone(name.to_string());
    let tz = TimeZone::get(name.trim()).map_err(|_| unknown())?;
    let minutes = |o: jiff::tz::Offset| i64::from(o.seconds()) / 60;
    let end = jiff::civil::date(LAST_YEAR, 12, 31)
        .to_zoned_datetime(TimeZone::UTC)
        .map_err(|_| unknown())?
        .timestamp();
    let first = tz.to_offset_info(jiff::Timestamp::MIN);
    let mut abbreviations: Vec<(String, i64)> = Vec::new();
    let mut standard = (first.dst() != Dst::Yes).then(|| minutes(first.offset()));
    let mut latest = minutes(first.offset());
    let mut note = |abbreviation: &str, offset: i64| {
        // A zone the database names only by its offset (`+03`) prints nothing to match.
        if abbreviation.is_empty() || abbreviation.starts_with(['+', '-']) {
            return;
        }
        match abbreviations.iter_mut().find(|(n, _)| n == abbreviation) {
            Some(known) => known.1 = offset,
            None => abbreviations.push((abbreviation.to_string(), offset)),
        }
    };
    note(first.abbreviation(), minutes(first.offset()));
    for t in tz
        .following(jiff::Timestamp::MIN)
        .take_while(|t| t.timestamp() <= end)
    {
        let offset = minutes(t.offset());
        note(t.abbreviation(), offset);
        latest = offset;
        if t.dst() != Dst::Yes {
            standard = Some(offset);
        }
    }
    let (y, m, d) = DT_SWITCH;
    let switch = jiff::civil::date(y, m, d)
        .to_zoned_datetime(tz)
        .map_err(|_| unknown())?
        .timestamp()
        .as_second()
        .div_euclid(60);
    Ok((
        Zone {
            default_offset: standard.unwrap_or(latest),
            abbreviations,
        },
        Stamp(switch),
    ))
}

fn add_names(to: &mut Vec<String>, names: &[String]) {
    for name in names {
        let name = name.trim().replace('_', " ");
        if !name.is_empty() && !to.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            to.push(name);
        }
    }
}

impl Wiki {
    /// Adds what an operator or a live wiki says of the source to what is known: the
    /// timezone, with the switch time read in it, and the aliases.
    ///
    /// # Errors
    ///
    /// [`UnknownTimezone`].
    pub fn with(mut self, names: &WikiNames) -> Result<Self, UnknownTimezone> {
        if let Some(tz) = names.timezone.as_deref().filter(|t| !t.trim().is_empty()) {
            let (zone, switch) = zone_of(tz)?;
            self.site.zone = zone;
            self.options.dt_switch = switch;
        }
        add_names(&mut self.site.user, &names.user);
        add_names(&mut self.site.user_talk, &names.user_talk);
        add_names(&mut self.site.special, &names.special);
        add_names(&mut self.site.contributions, &names.contributions);
        Ok(self)
    }
}

/// What a live wiki's `meta=siteinfo` says of it (0090 §5, A8), from a response to
/// `siprop=general|namespaces|namespacealiases|specialpagealiases` in either format
/// version: `general.timezone`, the names and aliases of the User (2), User talk (3) and
/// Special (-1) namespaces, and the names of `Special:Contributions`. The content language
/// is `general.lang`, returned beside them.
#[must_use]
pub fn names_of_siteinfo(response: &serde_json::Value) -> (Option<String>, WikiNames) {
    let q = match response.get("query") {
        Some(q) => q,
        None => response,
    };
    let text = |v: &serde_json::Value| v.as_str().map(str::to_string);
    let mut names = WikiNames {
        timezone: text(&q["general"]["timezone"]),
        ..WikiNames::default()
    };
    let mut namespace = |id: i64, name: Option<String>| {
        let to = match id {
            2 => &mut names.user,
            3 => &mut names.user_talk,
            -1 => &mut names.special,
            _ => return,
        };
        to.extend(name.filter(|n| !n.is_empty()));
    };
    // Format version 1 keys the namespaces by number; version 2 lists them.
    let listed: Vec<&serde_json::Value> = match &q["namespaces"] {
        serde_json::Value::Object(o) => o.values().collect(),
        serde_json::Value::Array(a) => a.iter().collect(),
        _ => Vec::new(),
    };
    for n in listed {
        let Some(id) = n["id"].as_i64() else { continue };
        namespace(id, text(&n["name"]).or_else(|| text(&n["*"])));
        namespace(id, text(&n["canonical"]));
    }
    for a in q["namespacealiases"].as_array().into_iter().flatten() {
        let Some(id) = a["id"].as_i64() else { continue };
        namespace(id, text(&a["alias"]).or_else(|| text(&a["*"])));
    }
    for page in q["specialpagealiases"].as_array().into_iter().flatten() {
        if page["realname"].as_str() == Some("Contributions") {
            names.contributions.extend(
                page["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(text),
            );
        }
    }
    (text(&q["general"]["lang"]), names)
}

/// The wiki a live `meta=siteinfo` response describes ([`names_of_siteinfo`]): its
/// language, timezone, names and aliases, beside the English ones every wiki resolves.
///
/// # Errors
///
/// [`UnknownTimezone`], for a zone the bundled tz database does not have.
pub fn wiki_of_siteinfo(response: &serde_json::Value) -> Result<Wiki, UnknownTimezone> {
    let (lang, names) = names_of_siteinfo(response);
    let mut wiki = Wiki::english();
    if let Some(lang) = lang.filter(|l| !l.is_empty()) {
        wiki.site.lang = lang;
    }
    wiki.with(&names)
}

/// The site a dump describes, for its talk pages' signatures (0090 §5): its language and
/// namespace names from `<siteinfo>`, English's where the dump has none. Its timezone is
/// UTC and its aliases none until the operator names them ([`Wiki::with`]).
#[must_use]
pub fn site_of(info: Option<&mwdump::SiteInfo>) -> Wiki {
    Wiki {
        site: match info {
            Some(info) => Site::of_dump(
                info.lang.as_deref(),
                info.namespaces.iter().map(|n| (n.key, n.name.as_str())),
            ),
            None => Site::english(),
        },
        options: Options::default(),
    }
}

/// An export's pages, and the wiki its `<siteinfo>` describes ([`site_of`]).
///
/// # Errors
///
/// The reader's, at the first page that does not parse.
pub fn read_export(bytes: &[u8]) -> Result<(Vec<Page>, Wiki), mwdump::DumpError> {
    let mut dump = mwdump::DumpReader::new(bytes).pages();
    let pages = dump.by_ref().collect::<Result<Vec<_>, _>>()?;
    let wiki = site_of(dump.site_info());
    Ok((pages, wiki))
}

/// Whether a dump page is a talk page this run converts: a talk namespace whose model is
/// `triplespace-talk` here (0008 §9), carrying wikitext on the source.
#[must_use]
pub fn is_talk_page(page: &Page) -> bool {
    let Ok(ns) = i32::try_from(page.header.ns) else {
        return false;
    };
    let Some(namespace) = Namespaces::embedded().get(ns) else {
        return false;
    };
    namespace.default_model.as_deref() == Some("triplespace-talk")
        && page
            .revisions
            .last()
            .and_then(|r| r.model.as_deref())
            .is_none_or(|m| m == "wikitext")
}

/// Who the source's named authors are here.
#[derive(Debug, Clone)]
pub enum Authors<'a> {
    /// An adopted wiki's: the tenant's own accounts under its issuer, by the source's user
    /// ID; a name the survey did not see is credited to the job (0090 §6).
    Adopted {
        /// The tenant's issuer code.
        issuer: &'a str,
        /// The source's accounts, user ID → name.
        accounts: &'a BTreeMap<u64, String>,
    },
    /// An imported file's (0008 §9; 0007 §5): a registered issuer's accounts by the
    /// source's user ID where the source is one, else `imported` surrogates under the
    /// import's prefix, as the import job attributes its page revisions.
    Imported {
        /// The registered issuer the source is, if any.
        issuer: Option<&'a str>,
        /// The source's accounts as the file names them, name → user ID.
        accounts: &'a BTreeMap<String, u64>,
        /// The interwiki prefix an imported name carries: `imported` for an upload, the
        /// site alias otherwise.
        prefix: &'a str,
    },
}

impl Authors<'_> {
    /// The author a name resolves to.
    #[must_use]
    pub fn resolve(&self, name: &str) -> Author {
        match self {
            Authors::Adopted { issuer, accounts } => accounts
                .iter()
                .find(|(_, n)| n.as_str() == name)
                .map_or(Author::Job, |(id, _)| {
                    Author::Actor(ActorKey::numeric(issuer, *id).to_string())
                }),
            Authors::Imported {
                issuer,
                accounts,
                prefix,
            } => match (issuer, accounts.get(name)) {
                (Some(issuer), Some(id)) => {
                    Author::Actor(ActorKey::numeric(issuer, *id).to_string())
                }
                _ => Author::Surrogate {
                    kind: "imported".into(),
                    raw: format!("{prefix}>{name}"),
                },
            },
        }
    }
}

/// What the conversion needs of the job: the tenant, the source wiki, who its authors
/// are, and who runs it.
pub struct TalkContext<'a> {
    /// The tenant slug.
    pub tenant: &'a str,
    /// The source wiki's base URL or name, for `imported_from.repository`.
    pub source: &'a str,
    /// The source's authors.
    pub authors: Authors<'a>,
    /// The subsidiary running the job, whose posts are those nobody else can be credited for.
    pub actor: &'a str,
    /// The job ID, carried on every record's attestation.
    pub job: Option<u64>,
    /// The site, for signature parsing (0090 §5).
    pub site: &'a Site,
    /// The splitter's options, with the DiscussionTools switch time in the wiki's timezone
    /// (0090 §9).
    pub options: &'a Options,
}

/// The actor key of an author, minting a surrogate's record where it has none yet.
async fn actor_key(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    ctx: &TalkContext<'_>,
    author: Author,
    surrogates: &mut BTreeMap<(String, String), String>,
    now: u64,
) -> Result<Option<String>, TalkError> {
    Ok(match author {
        Author::Job => Some(ctx.actor.to_string()),
        Author::Actor(key) => Some(key),
        Author::Hidden => None,
        Author::Surrogate { kind, raw } => {
            let mut attestation = Attestation::by(ctx.actor);
            attestation.job = ctx.job;
            Some(
                surrogate(
                    store,
                    pipeline,
                    cx,
                    ctx.tenant,
                    (&kind, &raw),
                    surrogates,
                    &attestation,
                    now,
                )
                .await?,
            )
        }
    })
}

/// Whether a thread that an earlier run converted was erased whole here, as an adoption asks
/// for each talk page it does not know. An erased thread names neither its page nor its
/// job, but its header keeps when it was appended, and an adoption, and an import, appends
/// every record of a talk page between its start record and the event that closes it. A
/// thread begun here while such a job ran and erased since counts as the job's, which
/// leaves out a talk page too many and brings no erased text back. Where no such job came
/// before, there is none to look for. Otherwise the tenant's `pages` partition is read
/// once, and again only where an erasure followed.
///
/// 0035 §3 (A18).
#[derive(Debug, Default)]
struct ErasedThreads {
    any: bool,
    /// From when to when the tenant's earlier jobs of the kind ran, once they were asked
    /// for.
    spans: Option<Vec<(u64, u64)>>,
    /// The records before this offset were looked at.
    through: Option<u64>,
}

impl ErasedThreads {
    /// From when to when each earlier job of the kind ran, by its records' own times. A job
    /// that nothing closed has no end, since it may have died at any of its writes.
    async fn spans(
        store: &PgIngest,
        cx: &mut PgCx,
        ctx: &TalkContext<'_>,
    ) -> Result<Vec<(u64, u64)>, TalkError> {
        let jobs = queries::jobs::conversions(cx, ctx.tenant, ctx.job).await?;
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        let Some(events) = store.partition(cx, ctx.tenant, "log").await? else {
            return Ok(Vec::new());
        };
        let offsets: Vec<u64> = jobs
            .iter()
            .flat_map(|j| [Some(j.0), j.1])
            .flatten()
            .collect();
        let times = reads::times_at(cx, events, &offsets).await?;
        let time = |offset: u64| times.get(&offset).copied();
        Ok(jobs
            .into_iter()
            .map(|(start, end)| {
                let end = end.and_then(time).unwrap_or(i64::MAX.unsigned_abs());
                (time(start).unwrap_or(0), end)
            })
            .collect())
    }

    /// Whether there is one, `ctx.job` being the run that asks. The caller holds the
    /// partition, so that no erasure lands between the answer and the write it is for.
    async fn any(
        &mut self,
        store: &PgIngest,
        cx: &mut PgCx,
        ctx: &TalkContext<'_>,
    ) -> Result<bool, TalkError> {
        if self.any {
            return Ok(true);
        }
        let spans = match self.spans.take() {
            Some(spans) => spans,
            None => Self::spans(store, cx, ctx).await?,
        };
        let spans = self.spans.insert(spans);
        if spans.is_empty() {
            return Ok(false);
        }
        let Some(partition) = store.partition(cx, ctx.tenant, "pages").await? else {
            return Ok(false);
        };
        let erased_since = match self.through {
            Some(from) => reads::appended_since(cx, partition, PAYLOAD_ERASE, from).await?,
            None => true,
        };
        if erased_since {
            self.any = reads::erased_within(cx, partition, PAYLOAD_THREAD, spans).await?;
        }
        self.through = Some(log::size(cx, partition).await?);
        Ok(self.any)
    }
}

/// Converts one talk page and writes its threads. The caller commits.
///
/// # Errors
///
/// When the store refuses a write; the caller rolls back.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn convert_page(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    ctx: &TalkContext<'_>,
    page: &Page,
    surrogates: &mut BTreeMap<(String, String), String>,
    erased: &mut ErasedThreads,
    now: u64,
) -> Result<TalkOutcome, TalkError> {
    let markup = Markup::embedded();
    let Some(current) = page.latest() else {
        return Ok(TalkOutcome::Deferred("no revisions".into()));
    };
    if current.text_hidden {
        return Ok(TalkOutcome::Deferred(
            "the source hid the current text".into(),
        ));
    }
    if page.header.redirect.is_some() || is_redirect(&current.text) {
        // A talk page that redirects holds no discussion; threads live on the target,
        // which is converted on its own. Nothing is written for it.
        return Ok(TalkOutcome::Deferred("a redirect".into()));
    }
    let Some(home) = home_of(store, cx, ctx, page, surrogates).await? else {
        return Ok(TalkOutcome::Deferred(NO_SUBJECT.into()));
    };
    let title = &page.header.title;
    if let Home::Here(home) = &home {
        let (kind, id) = target_columns(home);
        let homed = queries::threads::on_target(cx, ctx.tenant, kind, &id).await?;
        let found = already_converted(store, cx, ctx.tenant, homed, title, None, current.id);
        if let Some(present) = found.await? {
            return Ok(present);
        }
    }

    // History: the blame over the dump's revisions, oldest first (0090 §7).
    let mut revisions: Vec<&DumpRevision> = page.revisions.iter().collect();
    revisions.sort_by_key(|r| r.id);
    let mut blame = Blame::new(markup, ctx.site);
    for r in &revisions {
        if r.text_hidden {
            continue;
        }
        let Some(stamp) = stamp_of(&r.timestamp) else {
            continue;
        };
        blame.push(
            Revision {
                id: r.id,
                actor: actor_name(r),
                timestamp: stamp,
            },
            &r.text,
        );
    }

    // The current text, split and attributed.
    let text = &current.text;
    let mut conv: Conversion = convert(text, markup, ctx.site, ctx.options);
    attribute(&mut conv, text, Some(&blame), "", markup, ctx.site);

    let source = Source {
        repository: Some(ctx.source.to_string()),
        page: page.header.title.clone(),
        revision: Some(current.id),
        archive: None,
        revision_time: stamp_of(&current.timestamp),
    };
    let planned = plan(&conv, &page.header.title, &source);
    // From here on nothing else writes a thread or an author of the tenant's: `actors`
    // first, as every unit of work that takes both (03 §9.10), though the first post may be
    // by an author who is here and a later one by one who is not. What another run
    // converted while this one read the page is seen now.
    for graph in ["actors", "pages"] {
        if let Some(partition) = store.partition(cx, ctx.tenant, graph).await? {
            store.lock_partition(cx, partition).await?;
        }
    }
    let home = match home {
        Home::Here(home) => home,
        Home::New(author) => {
            match actor_key(store, pipeline, cx, ctx, author, surrogates, now).await? {
                Some(key) => Target::Actor(key),
                None => return Ok(TalkOutcome::Deferred(NO_SUBJECT.into())),
            }
        }
    };
    let (kind, id) = target_columns(&home);
    let homed = queries::threads::on_target(cx, ctx.tenant, kind, &id).await?;
    let found = already_converted(store, cx, ctx.tenant, homed, title, None, current.id);
    if let Some(present) = found.await? {
        return Ok(present);
    }
    // Threads leave their home: one is moved, and a user whose name was erased has none
    // that the title leads to. The page was converted all the same, and is not written a
    // second time beside what was erased or hidden of the first (0126 A67). A comment's name
    // is its author and minute, which another wiki's page of this title may hold too, and
    // so may the page that had the title and was deleted: a thread is this page's where it
    // was made on this home, or on another page of the title and is still read.
    let names: Vec<String> = planned
        .iter()
        .flat_map(|t| &t.records)
        .filter_map(|r| r.imported_from.name.clone())
        .collect();
    let moved = queries::threads::of_comments(cx, ctx.tenant, &names).await?;
    for made in made_of(store, cx, ctx.tenant, moved, title).await? {
        let present = || TalkOutcome::present(made.revision, current.id);
        if made.home == home {
            return Ok(present());
        }
        if let (Target::Page(_), Target::Page(_)) = (&home, &made.home) {
            if queries::threads::stands(cx, ctx.tenant, made.thread).await? {
                return Ok(present());
            }
            // The page was deleted with it, and is no page to an import (0126 A77): the
            // discussion comes with the new one, but not where that would write an erased
            // text again.
            if made.erased {
                return Ok(TalkOutcome::Deferred(
                    "a text of its discussion was erased here, and its page deleted".into(),
                ));
            }
        }
    }
    if matches!(&home, Target::Actor(key) if key.as_str().starts_with("actor:")) {
        let nameless = queries::threads::on_nameless(cx, ctx.tenant, kind).await?;
        let from = Some(ctx.source);
        let found = already_converted(store, cx, ctx.tenant, nameless, title, from, current.id);
        if let Some(present) = found.await? {
            return Ok(present);
        }
    }
    // An adoption is run again to complete one, and what was erased here is not among what
    // it lacks (0035 A17). Which page an erased thread was made of is erased with it.
    if matches!(ctx.authors, Authors::Adopted { .. })
        && !planned.is_empty()
        && erased.any(store, cx, ctx).await?
    {
        return Ok(TalkOutcome::Deferred(
            "not seen before, or its threads were erased here: a thread that an earlier job made was erased whole, which no longer says its page".into(),
        ));
    }
    let (mut threads, mut posts) = (0u64, 0u64);
    for t in &planned {
        posts += write_thread(store, pipeline, cx, ctx, t, &home, surrogates, now).await?;
        threads += 1;
    }
    // Every fallback is counted by reason (0090 §4): the page's own, or each section's.
    let fallbacks = match conv.fallback {
        Some(why) => vec![why.reason()],
        None => conv
            .threads
            .iter()
            .filter_map(|t| t.fallback.map(scatter_talk::Fallback::reason))
            .collect(),
    };
    Ok(TalkOutcome::Converted {
        threads,
        posts,
        fallbacks,
    })
}

/// Writes one planned thread's records in order (0090 §8), returning how many.
#[allow(clippy::too_many_arguments)]
async fn write_thread(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    ctx: &TalkContext<'_>,
    t: &PlannedThread,
    home: &Target,
    surrogates: &mut BTreeMap<(String, String), String>,
    now: u64,
) -> Result<u64, TalkError> {
    let date = t.date.map(|d| {
        let (y, m, dd, _, _) = d.civil();
        format!("{y:04}-{m:02}-{dd:02}")
    });
    let (mut thread, mut revids) = (None, Vec::new());
    for (k, r) in t.records.iter().enumerate() {
        // The author: the account the attribution named, else the job (0090 §6).
        let author = r
            .author
            .as_deref()
            .filter(|n| !n.is_empty())
            .map_or(Author::Job, |name| ctx.authors.resolve(name));
        let actor = actor_key(store, pipeline, cx, ctx, author, surrogates, now)
            .await?
            .unwrap_or_else(|| ctx.actor.to_string());
        let mut attestation = Attestation::by(&actor);
        attestation.job = ctx.job;
        let request = Request::new(ctx.tenant, attestation, now);
        let w = ThreadWrite {
            thread,
            op: t.op(k, home, &revids),
            text: Some(r.text.clone()),
            writer: Writer::Import,
            limits: Limits::default(),
            date: date.clone(),
            signer: None,
        };
        let out = write(store, pipeline, cx, &request, w).await?;
        thread = Some(out.thread);
        revids.push(out.revid);
    }
    Ok(u64::try_from(t.records.len()).unwrap_or(u64::MAX))
}

/// Converts every talk page given, each in its own transaction. Pages are read from the
/// dump a second time, once the job has written the others, so that every subject page and
/// account the threads need is already there. A page whose write fails is deferred with the
/// error, which is also written to stderr, and the rest go on.
pub async fn convert_all(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    ctx: &TalkContext<'_>,
    pages: impl Iterator<Item = Page>,
    now: u64,
) -> Result<TalkCounts, TalkError> {
    let mut counts = TalkCounts::default();
    let mut surrogates = BTreeMap::new();
    let mut erased = ErasedThreads::default();
    for page in pages {
        let mut cx = Backend::begin(store).await?;
        // A surrogate minted for a page whose unit of work is rolled back was never
        // written: the map goes back to what it was, or a later page would attribute its
        // posts to an actor with no record.
        let before = surrogates.clone();
        let outcome = match convert_page(
            store,
            pipeline,
            &mut cx,
            ctx,
            &page,
            &mut surrogates,
            &mut erased,
            now,
        )
        .await
        {
            Ok(o) => o,
            Err(e) => {
                let _ = Backend::rollback(store, cx).await;
                surrogates = before;
                eprintln!(
                    "deferring talk page {} (`{}`): {e}",
                    page.header.id, page.header.title
                );
                counts.add(&TalkOutcome::Deferred(format!("the write failed: {e}")));
                continue;
            }
        };
        if matches!(
            outcome,
            TalkOutcome::Deferred(_) | TalkOutcome::Present { .. }
        ) {
            // Nothing is to be written, a surrogate minted to look for the page's home
            // among it.
            let _ = Backend::rollback(store, cx).await;
            surrogates = before;
            if let TalkOutcome::Deferred(why) = &outcome {
                eprintln!(
                    "deferring talk page {} (`{}`): {why}",
                    page.header.id, page.header.title
                );
            }
        } else {
            // A job whose file an erasure took writes no more from it (0126 A48).
            if let Some(job) = ctx.job
                && let Err(e) = crate::jobs::file_stands(cx.conn(), ctx.tenant, job).await
            {
                let _ = Backend::rollback(store, cx).await;
                return Err(e.into());
            }
            Backend::commit(store, cx).await?;
        }
        counts.add(&outcome);
    }
    Ok(counts)
}

/// Why a talk page without a home is left.
const NO_SUBJECT: &str = "its subject is not here (no account, or a deferred page)";

/// Where a talk page's threads go.
enum Home {
    /// A page or an account that is here.
    Here(Target),
    /// The account of an imported name that nothing here has yet.
    New(Author),
}

/// The home target of a talk page: the actor for a user talk page, the subject page's ID
/// otherwise; `None` when the subject is not here.
///
/// It writes nothing: a name not seen before is given its key once the conversion holds what
/// it writes to, since a first record dates all that follow it (03 §9.10; 0013 A137).
async fn home_of(
    store: &PgIngest,
    cx: &mut PgCx,
    ctx: &TalkContext<'_>,
    page: &Page,
    surrogates: &BTreeMap<(String, String), String>,
) -> Result<Option<Home>, TalkError> {
    let ns = i32::try_from(page.header.ns).unwrap_or(0);
    let namespaces = Namespaces::embedded();
    if namespaces.get(ns).is_none() {
        return Ok(None);
    }
    let subject_ns = ns - 1;
    let (_, name) = page
        .header
        .title
        .split_once(':')
        .unwrap_or(("", &page.header.title));
    if subject_ns == 2 {
        // User talk: the account's actor key, where the account is here; a subpage of
        // a user talk page has no home of its own.
        let root = name.split('/').next().unwrap_or(name);
        if name != root {
            return Ok(None);
        }
        let author = match &ctx.authors {
            Authors::Adopted { .. } => match ctx.authors.resolve(root) {
                Author::Job => return Ok(None),
                a => a,
            },
            Authors::Imported { .. } => ctx.authors.resolve(root),
        };
        let key = match author {
            Author::Job => ctx.actor.to_string(),
            Author::Actor(key) => key,
            Author::Hidden => return Ok(None),
            Author::Surrogate { kind, raw } => {
                let minted = surrogates.get(&(kind.clone(), raw.clone())).cloned();
                let key = match minted {
                    Some(key) => Some(key),
                    None => store.surrogate_actor(cx, ctx.tenant, &kind, &raw).await?,
                };
                match key {
                    Some(key) => key,
                    None => return Ok(Some(Home::New(Author::Surrogate { kind, raw }))),
                }
            }
        };
        let present = queries::actors::known(cx, ctx.tenant, key.as_str()).await?;
        return Ok(present.then_some(Home::Here(Target::Actor(key))));
    }
    // `view.page` holds a title without its namespace's name.
    if subject_ns != 0 && namespaces.get(subject_ns).is_none() {
        return Ok(None);
    }
    let subject_title = name.to_string();
    let page = queries::pages::live_id_recorded(cx, ctx.tenant, subject_ns, &subject_title).await?;
    Ok(page.map(|id| Home::Here(Target::Page(id))))
}

/// A thread an import made of a talk page.
struct Made {
    /// The thread's page ID.
    thread: i64,
    /// Where it was made, which a move since does not change.
    home: Target,
    /// The source's revision it was made of.
    revision: Option<u64>,
    /// Whether a record of it lost its content or its text to an erasure.
    erased: bool,
}

/// Those of `threads` that say they were imported from this talk page, as
/// [`already_converted`] reads it.
async fn made_of(
    store: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    threads: Vec<i64>,
    title: &str,
) -> Result<Vec<Made>, TalkError> {
    let mut out = Vec::new();
    let Some(partition) = store.partition(cx, tenant, "pages").await? else {
        return Ok(out);
    };
    for thread in threads {
        let records =
            scatter_log_postgres::log::read_by_key(cx, partition, &thread.to_string()).await?;
        let (mut made, mut erased) = (None, false);
        for (k, (_, record)) in records.iter().enumerate() {
            let Some(rec) = read_record(record).map_err(TalkError::Record)? else {
                erased = true;
                continue;
            };
            erased |= rec.has_text && text(record).is_none();
            if k == 0
                && let scatter_threads::ThreadOp::Create {
                    target,
                    imported_from: Some(from),
                    ..
                } = rec.op
                && from.page.as_deref() == Some(title)
            {
                made = Some((target, from.revision));
            }
        }
        out.extend(made.map(|(home, revision)| Made {
            thread,
            home,
            revision,
            erased,
        }));
    }
    Ok(out)
}

/// Whether one of `threads` says it was imported from this talk page: the
/// `imported_from.page` of its `create` record (0090 §8), which an erasure of the thread's
/// other parts leaves; and, where a `repository` is given, from there. Its page is then
/// [`TalkOutcome::Present`], `current` being the revision the source has of it now.
async fn already_converted(
    store: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    threads: Vec<i64>,
    title: &str,
    repository: Option<&str>,
    current: u64,
) -> Result<Option<TalkOutcome>, TalkError> {
    let Some(partition) = store.partition(cx, tenant, "pages").await? else {
        return Ok(None);
    };
    for thread in threads {
        let records =
            scatter_log_postgres::log::read_by_key(cx, partition, &thread.to_string()).await?;
        let Some((_, first)) = records.first() else {
            continue;
        };
        if let Some(rec) = read_record(first).map_err(TalkError::Record)?
            && let scatter_threads::ThreadOp::Create {
                imported_from: Some(from),
                ..
            } = &rec.op
            && from.page.as_deref() == Some(title)
            && repository.is_none_or(|r| from.repository.as_deref() == Some(r))
        {
            return Ok(Some(TalkOutcome::present(from.revision, current)));
        }
    }
    Ok(None)
}

/// Whether wikitext is a redirect: `#REDIRECT [[…]]`, in any case, with leading space.
fn is_redirect(text: &str) -> bool {
    let head: String = text.trim_start().chars().take(9).collect();
    head.eq_ignore_ascii_case("#redirect")
}

/// The actor name a dump revision carries: the account's name, the IP, or a marker for a
/// hidden one, as the blame compares signatures against it.
fn actor_name(r: &DumpRevision) -> String {
    if let Some((_, name)) = r.user_id.zip(r.user_name.as_ref()) {
        name.clone()
    } else if let Some(ip) = &r.ip {
        ip.clone()
    } else {
        String::new()
    }
}

/// A dump timestamp (`2026-09-20T14:02:11Z`) as a signature stamp, to the minute.
fn stamp_of(s: &str) -> Option<Stamp> {
    let micros = triplespace_projections::feed::parse_timestamp(s)?;
    Some(Stamp(i64::try_from(micros / 60_000_000).ok()?))
}

/// The accounts a dump names, name → user ID, from its revisions' contributors: what an
/// import's [`Authors::Imported`] resolves against.
#[must_use]
pub fn accounts_of<'a>(pages: impl Iterator<Item = &'a Page>) -> BTreeMap<String, u64> {
    let mut out: BTreeMap<String, u64> = BTreeMap::new();
    for page in pages {
        for r in &page.revisions {
            if let Some((id, name)) = r.user_id.zip(r.user_name.as_ref())
                && id > 0
            {
                out.entry(name.clone()).or_insert(id);
            }
        }
    }
    out
}

/// The same from a name → ID map built page by page, for a streaming pass.
pub fn observe_accounts(into: &mut BTreeMap<String, u64>, page: &Page) {
    for r in &page.revisions {
        if let Some((id, name)) = r.user_id.zip(r.user_name.as_ref())
            && id > 0
        {
            into.entry(name.clone()).or_insert(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0129 §2 (A3): the talk parser's reading of a signature's user and `UserName` are one
    /// normal form, so a signature matches its account however its spaces are written.
    #[test]
    fn a_signatures_user_and_an_accounts_name_normalize_alike() {
        for name in [
            "example user",
            "Example  User",
            "example__user",
            " _example _ user_ ",
            "élan  vital",
            "ǆemal",
            "ßtraße",
            "",
            "   ",
            "A",
            "tab\tname",
        ] {
            assert_eq!(
                scatter_talk::normalize_user(name),
                scatter_actors::UserName::normalize(name).as_str(),
                "{name:?}"
            );
        }
        assert_eq!(
            scatter_talk::normalize_user("example  user"),
            "Example user"
        );
    }

    /// 0090 §4: every fallback is counted in the job's report by reason, a section's and
    /// a page's alike, and a report with none says nothing of them.
    #[test]
    fn fallbacks_are_counted_by_reason() {
        let mut counts = TalkCounts::default();
        counts.add(&TalkOutcome::Converted {
            threads: 3,
            posts: 5,
            fallbacks: vec!["no-signature", "open-table"],
        });
        counts.add(&TalkOutcome::Converted {
            threads: 1,
            posts: 1,
            fallbacks: vec!["no-signature"],
        });
        assert_eq!(counts.pages, 2);
        assert_eq!(counts.fallbacks["no-signature"], 2);
        assert_eq!(counts.fallbacks["open-table"], 1);
        let json = serde_json::to_value(&counts).unwrap();
        assert_eq!(json["fallbacks"]["no-signature"], 2);
        let none = serde_json::to_value(TalkCounts::default()).unwrap();
        assert!(none.get("fallbacks").is_none());
        // A report stored before the counts existed still reads.
        let old: TalkCounts = serde_json::from_value(none).unwrap();
        assert!(old.fallbacks.is_empty());
    }

    /// 0090 A8; 13 §5.16: a zone's name gives the offset of an unzoned timestamp and every
    /// abbreviation the zone prints, and DiscussionTools' switch is midnight in the zone.
    #[test]
    fn a_zone_name_gives_offsets_abbreviations_and_the_switch() {
        let (berlin, switch) = zone_of("Europe/Berlin").unwrap();
        assert_eq!(berlin.default_offset, 60);
        let of = |z: &Zone, a: &str| z.abbreviations.iter().find(|(n, _)| n == a).map(|x| x.1);
        assert_eq!(of(&berlin, "CET"), Some(60));
        assert_eq!(of(&berlin, "CEST"), Some(120));
        // Midnight on 2022-07-12 in Berlin, in summer time, is 22:00 UTC the day before.
        assert_eq!(switch, Stamp::from_civil(2022, 7, 11, 22, 0).unwrap());

        let (utc, switch) = zone_of("UTC").unwrap();
        assert_eq!(utc.default_offset, 0);
        assert_eq!(switch, Options::default().dt_switch);

        // West of Greenwich, and a zone without daylight saving.
        let (la, switch) = zone_of("America/Los_Angeles").unwrap();
        assert_eq!(la.default_offset, -480);
        assert_eq!(of(&la, "PDT"), Some(-420));
        assert_eq!(switch, Stamp::from_civil(2022, 7, 12, 7, 0).unwrap());
        let (tokyo, _) = zone_of("Asia/Tokyo").unwrap();
        assert_eq!(tokyo.default_offset, 540);
        assert_eq!(of(&tokyo, "JST"), Some(540));

        assert_eq!(
            zone_of("Mars/Olympus").unwrap_err(),
            UnknownTimezone("Mars/Olympus".into())
        );
    }

    /// 0090 §5, A8: what the operator says joins what the dump says, and a signature that
    /// prints the wiki's zone, or none, is read at the zone's offset.
    #[test]
    fn the_operators_timezone_and_aliases_reach_the_splitter() {
        let names = WikiNames {
            timezone: Some("Europe/Berlin".into()),
            user: vec!["Benutzerin".into(), "user".into()],
            contributions: vec!["Beiträge".into()],
            ..WikiNames::default()
        };
        let plain = Wiki {
            site: Site::of_dump(Some("en"), [(2, "Benutzer")]),
            options: Options::default(),
        };
        let wiki = plain.clone().with(&names).unwrap();
        assert_eq!(wiki.site.user, ["User", "Benutzer", "Benutzerin"]);
        assert_eq!(
            wiki.site.contributions,
            ["Contributions", "Contribs", "Beiträge"]
        );
        assert_eq!(
            wiki.options.dt_switch,
            Stamp::from_civil(2022, 7, 11, 22, 0).unwrap()
        );
        let text = "== Zeit ==\n\
            Sommer. [[Benutzerin:Anna|Anna]] 14:02, 12 July 2022 (CEST)\n\
            :Winter. [[User:Bert|Bert]] 14:02, 12 January 2022 (CET)\n\
            :Ohne Zone. [[Special:Beiträge/Carl|Carl]] 14:02, 12 January 2022\n";
        let stamps = |w: &Wiki| -> Vec<(String, Stamp)> {
            convert(text, Markup::embedded(), &w.site, &w.options).threads[0]
                .posts
                .iter()
                .filter_map(|p| p.signature.as_ref())
                .filter_map(|s| Some((s.user.clone(), s.when?)))
                .collect()
        };
        let at = |month: i64, hour: i64| Stamp::from_civil(2022, month, 12, hour, 2).unwrap();
        assert_eq!(
            stamps(&wiki),
            [
                ("Anna".to_string(), at(7, 12)),
                ("Bert".to_string(), at(1, 13)),
                ("Carl".to_string(), at(1, 13)),
            ]
        );
        // Without the operator's word the zone is UTC and the aliases unknown: only the
        // canonical link is a signature, read at the time it prints.
        assert_eq!(stamps(&plain), [("Bert".to_string(), at(1, 14))]);
        assert!(
            plain
                .with(&WikiNames {
                    timezone: Some("Nowhere".into()),
                    ..WikiNames::default()
                })
                .is_err()
        );
    }

    /// 0090 §5, A8: a live wiki's `meta=siteinfo` gives the zone, the namespace names and
    /// aliases and the localized `Contributions`, in either format version.
    #[test]
    fn siteinfo_names_a_live_wiki() {
        let v2 = serde_json::json!({"query": {
            "general": {"lang": "de", "timezone": "Europe/Berlin", "timeoffset": 60},
            "namespaces": [
                {"id": -1, "name": "Spezial", "canonical": "Special"},
                {"id": 0, "name": ""},
                {"id": 2, "name": "Benutzer", "canonical": "User"},
                {"id": 3, "name": "Benutzer Diskussion", "canonical": "User talk"}
            ],
            "namespacealiases": [
                {"id": 2, "alias": "Benutzerin"},
                {"id": 3, "alias": "BD"},
                {"id": 4, "alias": "WP"}
            ],
            "specialpagealiases": [
                {"realname": "Contributions", "aliases": ["Beiträge", "Contributions", "Contribs"]},
                {"realname": "Search", "aliases": ["Suche"]}
            ]
        }});
        let v1 = serde_json::json!({"query": {
            "general": {"lang": "de", "timezone": "Europe/Berlin"},
            "namespaces": {
                "-1": {"id": -1, "*": "Spezial", "canonical": "Special"},
                "2": {"id": 2, "*": "Benutzer", "canonical": "User"},
                "3": {"id": 3, "*": "Benutzer Diskussion", "canonical": "User talk"}
            },
            "namespacealiases": [{"id": 2, "*": "Benutzerin"}, {"id": 3, "*": "BD"}],
            "specialpagealiases": [
                {"realname": "Contributions", "aliases": ["Beiträge", "Contributions", "Contribs"]}
            ]
        }});
        for response in [v2, v1] {
            let wiki = wiki_of_siteinfo(&response).unwrap();
            assert_eq!(wiki.site.lang, "de");
            assert_eq!(wiki.site.zone.default_offset, 60);
            assert_eq!(wiki.site.user, ["User", "Benutzer", "Benutzerin"]);
            assert_eq!(
                wiki.site.user_talk,
                ["User talk", "Benutzer Diskussion", "BD"]
            );
            assert_eq!(wiki.site.special, ["Special", "Spezial"]);
            assert_eq!(
                wiki.site.contributions,
                ["Contributions", "Contribs", "Beiträge"]
            );
        }
        // A wiki that reports no zone signs in UTC.
        let bare = wiki_of_siteinfo(&serde_json::json!({"query": {"general": {"lang": "en"}}}));
        assert_eq!(bare.unwrap().site.zone.default_offset, 0);
    }

    #[test]
    fn authors_resolve_by_origin() {
        let adopted: BTreeMap<u64, String> = [(7, "Harej".to_string())].into();
        let a = Authors::Adopted {
            issuer: "lb",
            accounts: &adopted,
        };
        assert_eq!(a.resolve("Harej"), Author::Actor("lb:7".into()));
        assert_eq!(a.resolve("Nobody"), Author::Job);
        let imported: BTreeMap<String, u64> = [("Harej".to_string(), 7)].into();
        let i = Authors::Imported {
            issuer: None,
            accounts: &imported,
            prefix: "enwiki",
        };
        assert_eq!(
            i.resolve("Harej"),
            Author::Surrogate {
                kind: "imported".into(),
                raw: "enwiki>Harej".into()
            }
        );
        let i = Authors::Imported {
            issuer: Some("enwiki"),
            accounts: &imported,
            prefix: "enwiki",
        };
        assert_eq!(i.resolve("Harej"), Author::Actor("enwiki:7".into()));
        assert_eq!(
            i.resolve("Nobody"),
            Author::Surrogate {
                kind: "imported".into(),
                raw: "enwiki>Nobody".into()
            }
        );
    }
}
