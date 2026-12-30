//! The import of a MediaWiki XML export into a running tenant (0008 §9, A48; 10 §6;
//! 21 §4.3), as `triplespace import` and `action=import` both run it: the pages of the
//! file read into what the job takes ([`read_page`]), the template census with the
//! expander's registry and the tenant's title index ([`census`]), the job itself over
//! Postgres ([`import_pages`], with [`PgImportHost`] answering which titles exist), and
//! the talk pages converted after it ([`crate::talk_import`]).
//!
//! A page is accepted when its namespace holds pages and allows its content model, with
//! the registry's own namespaces, as the adoption job accepts them (0008 A41; 0042 A19):
//! the MediaWiki namespace's messages come as Interface pages (0095 A1), talk pages become
//! threads, pages in reserved namespaces are deferred, and entity pages are refused
//! (0008 A48). The first revision of a page is a `create` under the page's current title,
//! since an export lists a page's revisions under its current title; each later one is an
//! `edit`, with the model when it changed; the parts the source hid are left out and
//! named in `withheld`.

use std::collections::{BTreeMap, BTreeSet};

use mwdump::{Page, Revision, sha1_base36};
use scatter_actors::acl::{ReadDecision, check_on, read_decision};
use scatter_actors::evaluate::Effective;
use scatter_actors::time::Timestamp;
use scatter_ingest::adopt::Author;
use scatter_ingest::import::census::{Census, PageClass, Status, TextUses};
use scatter_ingest::import::{
    AtWrite, HeldPage, HeldRevision, Import, ImportHost, ImportOutcome, ImportPage, ImportRevision,
    run_import_then,
};
use scatter_ingest::write::Attestation;
use scatter_ingest::{IngestError, IngestStore as _};
use scatter_pages::{PageOp, validate, withheld};
use scatter_projection::Pipeline;
use scatter_titles::Namespaces;
use scatter_wikitext_expand::census as scanner;
use triplespace_projections::PgCx;
use triplespace_projections::acl_read;
use triplespace_projections::common::Partitions;
use triplespace_projections::pages::{PAYLOAD as PAYLOAD_PAGE, PageRecord, shown_time};
use triplespace_projections::queries::entities::{Earlier, PutBack, to_put_back};

use crate::PgIngest;
use crate::talk_import::Authors;

/// The registered issuer a source wiki is (0008 A50): a registered, non-template issuer
/// with numeric actors whose code is `source`, whose providers include `source` (a site
/// alias doubles as a provider slug, `enwiki`), or, given the source's host, whose users
/// API or actor IRIs are at that host. `None` for a wiki the registry does not know, whose
/// authors become `imported` surrogates.
#[must_use]
pub fn issuer_for(source: &str, host: Option<&str>) -> Option<String> {
    use scatter_actors::issuer::{ActorModel, Issuer, IssuerRegistry};
    let usable = |i: &Issuer| !i.template && !i.builtin && i.actor_model == ActorModel::Numeric;
    let reg = IssuerRegistry::default_registry();
    if let Some(i) = reg.by_code(source).filter(|i| usable(i)) {
        return Some(i.code.clone());
    }
    if let Some(i) = reg
        .issuers()
        .iter()
        .find(|i| usable(i) && i.providers.iter().any(|p| p == source))
    {
        return Some(i.code.clone());
    }
    let host = host?;
    let host_of = |url: &str| -> Option<String> {
        let rest = url.split("://").nth(1)?;
        Some(rest.split('/').next()?.to_ascii_lowercase())
    };
    reg.issuers()
        .iter()
        .find(|i| {
            usable(i)
                && [i.users_api.as_deref(), i.iri.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|u| host_of(u).as_deref() == Some(&host.to_ascii_lowercase()))
        })
        .map(|i| i.code.clone())
}

/// Writes an actor record for each of a registered issuer's accounts the file names, where
/// the tenant has none yet (0008 A50), so that the history shows their names: `{issuer}:{id}`
/// with the name the file gives, as adoption records the adopted wiki's accounts (0035 §5).
pub async fn ensure_accounts(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    tenant: &str,
    issuer: &str,
    accounts: &BTreeMap<String, u64>,
    attestation: &Attestation,
    now: u64,
) -> Result<u64, IngestError> {
    use scatter_actors::actor::ActorRecord;
    use scatter_actors::key::ActorKey;
    use scatter_ingest::store::Sequence;
    use scatter_ingest::write::append_projected;
    use scatter_projection::{Backend as _, Budget};
    let mut cx = store.begin().await?;
    let Some(actors) = store.partition(&mut cx, tenant, "actors").await? else {
        store.rollback(cx).await?;
        return Ok(0);
    };
    let mut written = 0u64;
    for (name, id) in accounts {
        let key = ActorKey::numeric(issuer, *id).to_string();
        if store.latest_for_key(&mut cx, actors, &key).await?.is_some() {
            continue;
        }
        let content = serde_json::to_value(ActorRecord::registered(name))
            .map_err(|e| IngestError::Store(e.to_string()))?;
        let draft = scatter_log::store::Draft {
            appended_at: now,
            payload_type: triplespace_projections::actors::payload::ACTOR.into(),
            key: Some(key),
            revid: None,
            logid: Some(store.next_id(&mut cx, tenant, &Sequence::Log).await?),
            page_id: None,
            body: scatter_log::body::Body::core(
                &scatter_log::cbor::Value::from_json(&content),
                &scatter_log::cbor::Value::Null,
                &attestation.to_value(),
            )
            .map_err(|e| IngestError::Store(e.to_string()))?,
        };
        append_projected(store, pipeline, &mut cx, actors, draft, Budget::NONE).await?;
        written += 1;
    }
    store.commit(cx).await?;
    Ok(written)
}

/// The content models of entity pages, which only adoption brings (0008 A48).
pub const ENTITY_MODELS: &[&str] = &["wikibase-item", "wikibase-property", "wikibase-lexeme"];

/// What the import will do with a dump page (10 §6).
#[must_use]
pub fn classify(page: &Page) -> PageClass {
    let model = page
        .revisions
        .last()
        .and_then(|r| r.model.as_deref())
        .unwrap_or("wikitext");
    if ENTITY_MODELS.contains(&model) {
        return PageClass::Entity;
    }
    if crate::talk_import::is_talk_page(page) {
        return PageClass::Talk;
    }
    let Ok(ns) = i32::try_from(page.header.ns) else {
        return PageClass::Deferred(format!("namespace {} is out of range", page.header.ns));
    };
    let Some(namespace) = Namespaces::embedded().get(ns) else {
        return PageClass::Deferred(format!("namespace {ns} is not registered here"));
    };
    if namespace.kind != scatter_titles::Kind::Pages {
        return PageClass::Deferred(format!("`{}` holds no pages here", namespace.canonical));
    }
    let model = page
        .revisions
        .last()
        .and_then(|r| r.model.clone())
        .unwrap_or_else(|| namespace.new_page_model(&page.header.title));
    if ns == scatter_titles::INTERFACE {
        if let Some(why) = not_a_message(page, &model) {
            return PageClass::Ignored(why);
        }
        return PageClass::Page;
    }
    if !namespace.allows_model(&model) {
        return PageClass::Deferred(format!(
            "`{}` pages are not `{model}` here",
            namespace.canonical
        ));
    }
    PageClass::Page
}

/// Why a MediaWiki-namespace page is not a message the instance can use: a revision of a
/// model other than `wikitext` or `text`.
fn not_a_message(page: &Page, model: &str) -> Option<String> {
    page.revisions
        .iter()
        .map(|r| r.model.as_deref().unwrap_or(model))
        .find(|m| !matches!(*m, "wikitext" | "text"))
        .map(|other| format!("`MediaWiki` pages of model `{other}`"))
}

/// The parts of a revision the source hid, as `withheld` names them.
fn hidden_parts(r: &Revision) -> Vec<String> {
    [
        (r.text_hidden, withheld::TEXT),
        (r.comment_hidden, withheld::COMMENT),
        (r.user_hidden, withheld::ATTESTATION),
    ]
    .into_iter()
    .filter(|(hidden, _)| *hidden)
    .map(|(_, part)| part.to_string())
    .collect()
}

/// The author of a dump revision (0007 §5): hidden, an IP's `anonymous` surrogate, or a
/// named account as [`Authors`] resolves it.
#[must_use]
pub fn author_of(r: &Revision, authors: &Authors<'_>) -> Author {
    if r.user_hidden {
        return Author::Hidden;
    }
    // A registered user is one the dump names and numbers both.
    match (r.user_id.zip(r.user_name.as_ref()), &r.ip) {
        (Some((_, name)), _) => authors.resolve(name),
        (None, Some(ip)) => Author::Surrogate {
            kind: "anonymous".into(),
            raw: ip.clone(),
        },
        (None, None) => Author::Hidden,
    }
}

/// A page's title without its namespace prefix.
fn local_title(page: &Page) -> String {
    if page.header.ns == 0 {
        return page.header.title.clone();
    }
    page.header
        .title
        .split_once(':')
        .map_or_else(|| page.header.title.clone(), |(_, t)| t.to_string())
}

/// Reads a dump page the census classed [`PageClass::Page`] as what the job takes;
/// `Err` names why it cannot be imported, for the rejects.
pub fn read_page(page: &Page, authors: &Authors<'_>) -> Result<ImportPage, String> {
    let ns = i32::try_from(page.header.ns)
        .map_err(|_| format!("namespace {} is out of range", page.header.ns))?;
    let interface = ns == scatter_titles::INTERFACE;
    let namespace = Namespaces::embedded()
        .get(ns)
        .ok_or_else(|| format!("namespace {ns} is not registered here"))?;
    let title = local_title(page);
    let default_model = namespace.new_page_model(&title);
    let mut revisions = Vec::with_capacity(page.revisions.len());
    for r in &page.revisions {
        let model = if interface {
            "text".to_string()
        } else {
            r.model.clone().unwrap_or_else(|| default_model.clone())
        };
        let op = if revisions.is_empty() {
            PageOp::Create {
                ns,
                title: title.clone(),
                model: model.clone(),
                minor: r.minor,
                source: None,
            }
        } else {
            PageOp::Edit {
                model: Some(model.clone()),
                minor: r.minor,
                source: None,
            }
        };
        validate(&op, Some("")).map_err(|e| format!("revision {}: {e}", r.id))?;
        let time = triplespace_projections::feed::parse_timestamp(&r.timestamp)
            .ok_or_else(|| format!("revision {} has no timestamp", r.id))?;
        let text = (!r.text_hidden).then(|| r.text.clone());
        let sha1 = match &text {
            Some(t) => r
                .sha1
                .clone()
                .filter(|s| s.len() == 31)
                .unwrap_or_else(|| sha1_base36(t)),
            None => String::new(),
        };
        revisions.push(ImportRevision {
            source_revid: r.id,
            source_parentid: r.parent_id,
            source_time: r.timestamp.clone(),
            time,
            model,
            text,
            sha1,
            minor: r.minor,
            comment: if r.comment_hidden {
                None
            } else {
                r.comment.clone()
            },
            withheld: hidden_parts(r),
            author: author_of(r, authors),
        });
    }
    Ok(ImportPage {
        ns,
        title,
        revisions,
    })
}

/// The scanner the census runs: `scatter-wikitext-expand`'s, over its registry.
#[must_use]
pub fn scan(text: &str) -> TextUses {
    let u = scanner::scan(text);
    let status = |s: scanner::Status| match s {
        scanner::Status::Implemented => Status::Implemented,
        scanner::Status::Chip => Status::Chip,
        scanner::Status::Ignored => Status::Ignored,
        scanner::Status::Unregistered => Status::Unregistered,
    };
    TextUses {
        templates: u.templates,
        modules: u.modules,
        functions: u
            .functions
            .into_iter()
            .map(|(k, s)| (k, status(s)))
            .collect(),
        tags: u.tags.into_iter().map(|(k, s)| (k, status(s))).collect(),
    }
}

/// The census of a file's pages, before the job (10 §6): the pure census over the
/// classified pages, then the titles that already exist here from the tenant's title
/// index.
pub async fn census<'a, C: Partitions>(
    db: &C,
    tenant: &str,
    pages: impl IntoIterator<Item = &'a Page>,
) -> Result<Census, tokio_postgres::Error> {
    let mut c =
        scatter_ingest::import::census::census(pages.into_iter().map(|p| (p, classify(p))), &scan);
    let namespaces: Vec<i32> = c
        .titles
        .iter()
        .filter_map(|(ns, _)| i32::try_from(*ns).ok())
        .collect();
    let titles: Vec<String> = c
        .titles
        .iter()
        .map(|(ns, title)| {
            if *ns == 0 {
                title.clone()
            } else {
                title
                    .split_once(':')
                    .map_or_else(|| title.clone(), |(_, t)| t.to_string())
            }
        })
        .collect();
    if !titles.is_empty() {
        let rows =
            triplespace_projections::queries::pages::held_among(db, tenant, &namespaces, &titles)
                .await?;
        let names = Namespaces::embedded();
        c.existing = rows
            .into_iter()
            .map(|(ns, title)| match names.get(ns) {
                Some(n) if ns != 0 => format!("{}:{title}", n.canonical),
                _ => title,
            })
            .collect();
    }
    Ok(c)
}

/// How a title stands for someone importing onto it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// They may write there.
    Open,
    /// They may write there, and not give a page another content model.
    Modelled,
    /// They may not edit the page, or create one at the title.
    Refused,
    /// A page is there that a confidential restriction keeps from them.
    Absent,
}

impl Standing {
    /// Whether they may write there at all.
    fn writable(self) -> bool {
        matches!(self, Self::Open | Self::Modelled)
    }
}

/// What the importer may not import onto (0008 §9.4, A56), said the same way whatever the
/// cause, so that a refusal does not tell a confidential page from a protected one.
pub const REFUSED: &str = "you may not edit or create it";

/// How the title stands for `who` (10 §6): an import writes a page as an edit does, so it
/// needs `edit` on the page's chain, or `edit` and `createpage` on the title's while no
/// page holds it, `editinterface` too for a page of the interface, and a page they may not
/// read is not theirs to write (09 §5.3). Whether they may give the page another content
/// model, which needs `editcontentmodel` as an edit that does so does, is told apart: only
/// the job finds whether the file would (0008 A63).
async fn standing<C: Partitions>(
    db: &C,
    tenant: &str,
    who: &Effective,
    ns: i32,
    title: &str,
    at: Timestamp,
) -> Result<Standing, String> {
    let page = triplespace_projections::queries::pages::unreserved_id(db, tenant, ns, title)
        .await
        .map_err(|e| e.to_string())?
        .and_then(|id| u64::try_from(id).ok());
    let (chain, scope, mut needs) = if let Some(id) = page {
        let chain = acl_read::page_chain(db, tenant, id).await?;
        if read_decision(who, &chain, at) == ReadDecision::Absent {
            return Ok(Standing::Absent);
        }
        let scope = if who.scoped.is_empty() {
            Vec::new()
        } else {
            acl_read::page_scope(db, tenant, id).await?
        };
        (chain, scope, vec!["edit"])
    } else {
        let reserved = acl_read::reservation(db, tenant, ns, title).await?;
        let chain = acl_read::title_chain(db, tenant, ns, title, reserved).await?;
        let scope = if who.scoped.is_empty() {
            Vec::new()
        } else {
            acl_read::title_scope(db, tenant, ns, title, reserved).await?
        };
        (chain, scope, vec!["edit", "createpage"])
    };
    if ns == scatter_titles::INTERFACE {
        needs.push("editinterface");
    }
    let may = |right: &str| check_on(right, who, &scope, &chain, at).is_ok();
    Ok(if !needs.into_iter().all(may) {
        Standing::Refused
    } else if may("editcontentmodel") {
        Standing::Open
    } else {
        Standing::Modelled
    })
}

/// How each page of a file stands for `who`, by its place in the file: a document page by
/// its own title, a talk page by its own and, where its subject is kept from them, by
/// its subject's, since a confidential page's talk page goes with it (09 §5.2).
async fn standings<C: Partitions>(
    db: &C,
    tenant: &str,
    who: &Effective,
    pages: &[Page],
    now: u64,
) -> Result<Vec<Standing>, String> {
    let at = Timestamp(now);
    let mut out = Vec::with_capacity(pages.len());
    for page in pages {
        let talk = crate::talk_import::is_talk_page(page);
        let Ok(ns) = i32::try_from(page.header.ns) else {
            out.push(Standing::Open);
            continue;
        };
        if !talk && !matches!(classify(page), PageClass::Page) {
            out.push(Standing::Open);
            continue;
        }
        let title = local_title(page);
        let mut s = standing(db, tenant, who, ns, &title, at).await?;
        if talk
            && s.writable()
            && standing(db, tenant, who, ns - 1, &title, at).await? == Standing::Absent
        {
            s = Standing::Absent;
        }
        out.push(s);
    }
    Ok(out)
}

/// What of a file its importer may write (0008 §9.4, A56).
struct Writable {
    /// The pages they may write.
    pages: Vec<Page>,
    /// Those they may not, by their place in the file with the reason, for the rejects.
    refused: Vec<(usize, String)>,
    /// Those of [`Self::pages`] they may not give another content model, by namespace and
    /// title (A63).
    keep_model: BTreeSet<(i32, String)>,
}

/// A file's pages as `actor` may write them.
async fn writable<C: Partitions + tokio_postgres::GenericClient>(
    db: &C,
    tenant: &str,
    actor: &str,
    authority: &crate::authority::Authority,
    pages: Vec<Page>,
    now: u64,
) -> Result<Writable, IngestError> {
    // As a Nuke does: an actor with no account on the tenant runs nothing.
    let who = crate::authority::submitter(db, tenant, actor, authority).await?;
    let stand = standings(db, tenant, &who, &pages, now)
        .await
        .map_err(IngestError::Store)?;
    let mut refused: Vec<(usize, String)> = Vec::new();
    let mut keep_model = BTreeSet::new();
    let pages: Vec<Page> = pages
        .into_iter()
        .zip(stand)
        .enumerate()
        .filter_map(|(i, (page, s))| {
            if s.writable() {
                if s == Standing::Modelled
                    && let Ok(ns) = i32::try_from(page.header.ns)
                {
                    keep_model.insert((ns, local_title(&page)));
                }
                Some(page)
            } else {
                refused.push((i + 1, format!("`{}`: {REFUSED}", page.header.title)));
                None
            }
        })
        .collect();
    Ok(Writable {
        pages,
        refused,
        keep_model,
    })
}

/// The pages left out for their importer as the job's rejected lines (0008 A58).
fn refused_lines(refused: Vec<(usize, String)>) -> Vec<scatter_ingest::Reject> {
    refused
        .into_iter()
        .map(|(line, reason)| scatter_ingest::Reject {
            line,
            match_key: None,
            reason,
        })
        .collect()
}

/// [`census`] as `who` may see it (0008 §9.4, A56): a title that exists only for those a
/// confidential restriction admits is not among `existing` for anyone else.
///
/// # Errors
///
/// The database's.
pub async fn census_for<C: Partitions>(
    db: &C,
    tenant: &str,
    who: &Effective,
    pages: &[Page],
    now: u64,
) -> Result<Census, String> {
    let mut c = census(db, tenant, pages.iter())
        .await
        .map_err(|e| e.to_string())?;
    let names = Namespaces::embedded();
    let stand = standings(db, tenant, who, pages, now).await?;
    let absent: std::collections::BTreeSet<String> = pages
        .iter()
        .zip(&stand)
        .filter(|(_, s)| **s == Standing::Absent)
        .filter_map(|(p, _)| {
            let ns = i32::try_from(p.header.ns).ok()?;
            let title = local_title(p);
            Some(match names.get(ns) {
                Some(n) if ns != 0 => format!("{}:{title}", n.canonical),
                _ => title,
            })
        })
        .collect();
    c.existing.retain(|t| !absent.contains(t));
    Ok(c)
}

/// The tenant's title index, for the job: the page a title names and the timestamps and
/// text hashes of its revisions, read from its records.
///
/// For a job of the queue it also refuses once an erasure has taken the job's file
/// (0126 A48): it is asked in the unit of work that writes the page, and looks at the
/// job's row after it has read the page, so a run that no longer finds an erased
/// revision present does not write it back from the copy of the file it keeps.
#[derive(Debug, Clone, Copy, Default)]
pub struct PgImportHost {
    /// The job of the queue this import runs as, if it is one.
    pub job: Option<u64>,
}

impl ImportHost<PgIngest> for PgImportHost {
    async fn existing(
        &self,
        store: &PgIngest,
        cx: &mut PgCx,
        tenant: &str,
        ns: i32,
        title: &str,
    ) -> Result<Option<HeldPage>, IngestError> {
        let held = held(store, cx, tenant, ns, title).await?;
        if let Some(job) = self.job {
            crate::jobs::file_stands(cx.conn(), tenant, job).await?;
        }
        Ok(held)
    }

    async fn erased_before(
        &self,
        store: &PgIngest,
        cx: &mut PgCx,
        tenant: &str,
        ns: i32,
        title: &str,
    ) -> Result<Vec<u64>, IngestError> {
        let gone = triplespace_projections::queries::pages::deleted_under(cx, tenant, ns, title)
            .await
            .map_err(|e| IngestError::Store(e.to_string()))?;
        let Some(partition) = store.partition(cx, tenant, "pages").await? else {
            return Ok(Vec::new());
        };
        let mut times = Vec::new();
        for page_id in gone {
            let page = revisions_of(cx, partition, u64::try_from(page_id).unwrap_or_default());
            times.extend(
                page.await?
                    .revisions
                    .iter()
                    .filter(|r| r.erased)
                    .map(|r| r.time),
            );
        }
        Ok(times)
    }

    async fn at_write(
        &self,
        store: &PgIngest,
        cx: &mut PgCx,
        tenant: &str,
        page: &HeldPage,
    ) -> Result<AtWrite, IngestError> {
        let Some(partition) = store.partition(cx, tenant, "pages").await? else {
            return Ok(AtWrite::Changed);
        };
        // An erasure takes this lock and appends no record under the page's key: a page
        // whose text went is told by the text, which the newest record alone does not say.
        store.lock_partition(cx, partition).await?;
        let key = page.page_id.to_string();
        let newest = store.latest_for_key(cx, partition, &key).await?;
        if newest.map(|(offset, _)| offset) != Some(page.newest) {
            return Ok(AtWrite::Changed);
        }
        let latest = to_put_back(
            cx,
            tenant,
            &key,
            scatter_log_postgres::ids::partition_to_db(partition),
            Earlier::Newest,
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
        Ok(match (latest, &page.current_text) {
            (PutBack::Hidden, _) => AtWrite::Hidden,
            (PutBack::Shown(text), Some(read)) if text == read.as_bytes() => AtWrite::Unchanged,
            (PutBack::NotHeld | PutBack::Absent, None) => AtWrite::Unchanged,
            _ => AtWrite::Changed,
        })
    }
}

/// The page `title` names, with its revisions.
async fn held(
    store: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<Option<HeldPage>, IngestError> {
    let db = |e: tokio_postgres::Error| IngestError::Store(e.to_string());
    let Some((page_id, model)) =
        triplespace_projections::queries::pages::live_with_model(cx, tenant, ns, title)
            .await
            .map_err(db)?
    else {
        return Ok(None);
    };
    let page_id = u64::try_from(page_id).unwrap_or_default();
    let Some(partition) = store.partition(cx, tenant, "pages").await? else {
        return Ok(None);
    };
    let mut page = revisions_of(cx, partition, page_id).await?;
    if page.model.is_empty() {
        page.model = model.unwrap_or_default();
    }
    Ok(Some(page))
}

/// A page's revisions, read from its records: its texts, and its moves, each with the text
/// it left the page with, as an export writes it.
async fn revisions_of(
    cx: &mut PgCx,
    partition: u64,
    page_id: u64,
) -> Result<HeldPage, IngestError> {
    let records =
        scatter_log_postgres::log::read_by_key(cx, partition, &page_id.to_string()).await?;
    let mut held = HeldPage {
        page_id,
        model: String::new(),
        revisions: Vec::new(),
        current_text: None,
        newest: records
            .last()
            .map(|(offset, _)| *offset)
            .unwrap_or_default(),
    };
    let (mut sha1, mut erased) = (String::new(), false);
    // A File: page's uploads are under its key too, and are neither revisions of its text
    // nor page records (12 §1.3).
    for (_, record) in records
        .iter()
        .filter(|(_, r)| r.header().payload_type == PAYLOAD_PAGE)
    {
        let page = PageRecord::read(record).map_err(IngestError::Store)?;
        let Some(op) = page.op else { continue };
        if let PageOp::Create { model, .. }
        | PageOp::Edit {
            model: Some(model), ..
        } = &op
        {
            held.model.clone_from(model);
        }
        if !matches!(op, PageOp::Move { .. }) {
            sha1 = page.text.as_deref().map(sha1_base36).unwrap_or_default();
            erased = record
                .body()
                .part(scatter_pages::TEXT_PART)
                .is_some_and(scatter_log::body::Part::is_erased);
            held.current_text = page.text;
        }
        held.revisions.push(HeldRevision {
            time: shown_time(record.header(), &op),
            sha1: sha1.clone(),
            erased,
        });
    }
    Ok(held)
}

/// What a run of the job over a file came to, beside the job's own outcome.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Read {
    /// Pages read for the job.
    pub pages: u64,
    /// Pages left out before the job, by reason: the census's deferred and ignored, and
    /// those the reader could not take.
    pub left_out: BTreeMap<String, u64>,
    /// Entity pages refused.
    pub entities: u64,
}

/// Runs the import job over a file's pages (10 §6 steps 1–2): each page the census
/// classes as a document page is read and written; talk pages are left for
/// [`crate::talk_import::convert_all`], and entity pages are refused. The job finishes
/// with its pages: a caller with talk pages to convert under the job uses
/// [`import_pages_then`].
#[allow(clippy::too_many_arguments)]
pub async fn import_pages(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    tenant: &str,
    attestation: Attestation,
    import: Import,
    authors: &Authors<'_>,
    pages: impl IntoIterator<Item = Page>,
    now: u64,
) -> Result<(ImportOutcome, Read), IngestError> {
    import_pages_then(
        store,
        pipeline,
        tenant,
        attestation,
        import,
        authors,
        pages,
        now,
        async |_| Ok(serde_json::Map::new()),
    )
    .await
}

/// [`import_pages`], with `after` run under the job once its pages are written and
/// before its finish record, which takes what `after` returns; if it fails, the job
/// fails (0104 A8; `scatter_ingest::import::run_import_then`).
#[allow(clippy::too_many_arguments)]
pub async fn import_pages_then(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    tenant: &str,
    attestation: Attestation,
    mut import: Import,
    authors: &Authors<'_>,
    pages: impl IntoIterator<Item = Page>,
    now: u64,
    after: impl AsyncFnOnce(u64) -> Result<serde_json::Map<String, serde_json::Value>, IngestError>,
) -> Result<(ImportOutcome, Read), IngestError> {
    let mut read = Read::default();
    let mut unreadable: Vec<(usize, String)> = Vec::new();
    let items: Vec<ImportPage> = pages
        .into_iter()
        .enumerate()
        .filter_map(|(i, page)| match classify(&page) {
            PageClass::Page => match read_page(&page, authors) {
                Ok(p) => {
                    read.pages += 1;
                    Some(p)
                }
                Err(why) => {
                    unreadable.push((i + 1, format!("`{}`: {why}", page.header.title)));
                    *read.left_out.entry(why).or_default() += 1;
                    None
                }
            },
            PageClass::Talk => None,
            PageClass::Entity => {
                read.entities += 1;
                None
            }
            PageClass::Deferred(why) | PageClass::Ignored(why) => {
                *read.left_out.entry(why).or_default() += 1;
                None
            }
        })
        .collect();
    // What could not be read is the job's to record, with what its importer may not write
    // (0008 A58).
    import.left_out.extend(
        unreadable
            .into_iter()
            .map(|(line, reason)| scatter_ingest::Reject {
                line,
                match_key: None,
                reason,
            }),
    );
    let outcome = run_import_then(
        store,
        pipeline,
        &PgImportHost { job: import.job_id },
        tenant,
        attestation,
        import,
        items,
        now,
        after,
    )
    .await?;
    Ok((outcome, read))
}

#[cfg(test)]
mod tests {
    use super::*;
    use scatter_log::cbor::Value;

    fn revision(id: u64, parent: Option<u64>, text: &str) -> Revision {
        let mut r = Revision::default();
        r.id = id;
        r.parent_id = parent;
        r.timestamp = format!("2026-01-0{id}T00:00:00Z");
        r.user_id = Some(7);
        r.user_name = Some("Harej".into());
        r.model = Some("wikitext".into());
        r.text = text.into();
        r.comment = Some(format!("edit {id}"));
        r
    }

    fn page(ns: i64, title: &str, revisions: Vec<Revision>) -> Page {
        let mut header = mwdump::PageHeader::default();
        header.title = title.into();
        header.ns = ns;
        header.id = 10;
        Page::new(header, revisions)
    }

    #[test]
    fn classes_follow_the_namespace_registry() {
        assert_eq!(
            classify(&page(4, "Project:Scope", vec![revision(1, None, "x")])),
            PageClass::Page
        );
        assert_eq!(
            classify(&page(3, "User talk:Harej", vec![revision(1, None, "hi")])),
            PageClass::Talk
        );
        let mut item = revision(1, None, "{}");
        item.model = Some("wikibase-item".into());
        assert_eq!(
            classify(&page(120, "Item:Q1", vec![item])),
            PageClass::Entity
        );
        let mut css = revision(1, None, "body {}");
        css.model = Some("css".into());
        assert!(matches!(
            classify(&page(8, "MediaWiki:Common.css", vec![css])),
            PageClass::Ignored(_)
        ));
        assert_eq!(
            classify(&page(
                8,
                "MediaWiki:Sidebar",
                vec![revision(1, None, "* x")]
            )),
            PageClass::Page
        );
        assert!(matches!(
            classify(&page(999, "Foo:Bar", vec![revision(1, None, "x")])),
            PageClass::Deferred(_)
        ));
    }

    #[test]
    fn a_page_is_read_with_its_history_and_authors() {
        let accounts: BTreeMap<String, u64> = [("Harej".to_string(), 7)].into();
        let authors = Authors::Imported {
            issuer: None,
            accounts: &accounts,
            prefix: "imported",
        };
        let mut second = revision(2, Some(1), "two");
        second.comment_hidden = true;
        second.comment = None;
        second.sha1 = Some("x".into());
        let mut third = revision(3, Some(2), "");
        third.text_hidden = true;
        third.user_id = None;
        third.user_name = None;
        third.ip = Some("203.0.113.9".into());
        let p = read_page(
            &page(
                4,
                "Project:Scope",
                vec![revision(1, None, "one"), second, third],
            ),
            &authors,
        )
        .unwrap();
        assert_eq!((p.ns, p.title.as_str()), (4, "Scope"));
        assert_eq!(p.revisions.len(), 3);
        assert_eq!(p.revisions[0].sha1, sha1_base36("one"));
        assert_eq!(
            p.revisions[1].sha1,
            sha1_base36("two"),
            "a malformed sha1 is recomputed"
        );
        assert_eq!(p.revisions[1].comment, None);
        assert_eq!(p.revisions[1].withheld, vec!["comment".to_string()]);
        assert_eq!(
            p.revisions[0].author,
            Author::Surrogate {
                kind: "imported".into(),
                raw: "imported>Harej".into()
            }
        );
        assert_eq!(
            p.revisions[2].author,
            Author::Surrogate {
                kind: "anonymous".into(),
                raw: "203.0.113.9".into()
            }
        );
        assert_eq!(p.revisions[2].text, None);
        assert_eq!(p.revisions[2].sha1, "");
        assert_eq!(p.revisions[2].withheld, vec!["text".to_string()]);
        assert!(p.revisions[0].time < p.revisions[1].time);
        // An interface message is read as `text`.
        let m = read_page(
            &page(8, "MediaWiki:Sidebar", vec![revision(1, None, "* x")]),
            &authors,
        )
        .unwrap();
        assert_eq!(m.revisions[0].model, "text");
        assert_eq!(m.title, "Sidebar");
        // A registered issuer's account.
        let authors = Authors::Imported {
            issuer: Some("lb"),
            accounts: &accounts,
            prefix: "lb",
        };
        let p = read_page(&page(0, "Alpha", vec![revision(1, None, "a")]), &authors).unwrap();
        assert_eq!(p.revisions[0].author, Author::Actor("lb:7".into()));
        let _ = Value::Null;
    }

    #[test]
    fn the_scanner_maps_statuses() {
        let u = scan("{{Cite web}} {{#if:a|b}} <ref>x</ref> {{#foo:x}}");
        assert!(u.templates.contains("Cite web"));
        assert_eq!(u.functions["#if"], Status::Implemented);
        assert_eq!(u.functions["#foo"], Status::Unregistered);
        assert_eq!(u.tags["ref"], Status::Implemented);
    }
}

/// An import as a surface asks for it (10 §6): what `action=import`, `Special:Import`,
/// `triplespace import` and the runner all hand to [`run_request`]. The pages travel
/// beside it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportRequest {
    /// Where the file came from: `upload`, a site alias, or a URL.
    pub source: String,
    /// The file's identity: its name, or the export's `<base>`.
    #[serde(default)]
    pub version: Option<String>,
    /// The imported authors' prefix (`interwikiprefix`).
    pub prefix: String,
    /// The registered issuer the source is, if any (0008 A50).
    #[serde(default)]
    pub issuer: Option<String>,
    /// The job's reason.
    #[serde(default)]
    pub summary: Option<String>,
    /// The change tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether to leave the talk pages unconverted.
    #[serde(default)]
    pub skip_talk: bool,
    /// What the operator says of the source wiki, which an export does not: its timezone
    /// and aliases, for the talk pages' signatures (0090 §5, A8).
    #[serde(
        default,
        skip_serializing_if = "crate::talk_import::WikiNames::is_empty"
    )]
    pub wiki: crate::talk_import::WikiNames,
}

/// What an import came to: the census it ran under, the job's outcome, what the reader
/// left out, and the talk conversion.
#[derive(Debug, Clone)]
pub struct ImportReport {
    /// The census.
    pub census: Census,
    /// The job.
    pub outcome: ImportOutcome,
    /// What the reader took and left.
    pub read: Read,
    /// The talk pages converted (0090 §10).
    pub talk: crate::talk_import::TalkCounts,
}

/// A stage of an import, for a running job's progress (0010 §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The census.
    Census,
    /// The accounts and the pages.
    Pages,
    /// The talk pages.
    Talk,
}

impl Stage {
    /// The stage's name, as the job's progress records it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Census => "census",
            Self::Pages => "pages",
            Self::Talk => "talk",
        }
    }
}

/// Runs an import as a whole (10 §6 steps 1–3): the census, the registered issuer's
/// accounts, the pages under `job_id` where the runner minted one, and the talk pages.
/// `progress` is told each stage as it begins. Nothing is written when the census finds
/// nothing to import, and the error says so.
///
/// # Errors
///
/// The store's; a `Store` error when the file holds nothing to import.
#[allow(clippy::too_many_arguments)]
pub async fn run_request<C: Partitions + tokio_postgres::GenericClient>(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    db: &C,
    tenant: &str,
    actor: &str,
    authority: &crate::authority::Authority,
    request: &ImportRequest,
    job_id: Option<u64>,
    pages: Vec<Page>,
    wiki: &crate::talk_import::Wiki,
    now: u64,
    progress: &mut (dyn FnMut(Stage) + Send),
) -> Result<ImportReport, IngestError> {
    // What the importer may not write is left out and listed (0008 §9.4, A56).
    let Writable {
        pages,
        refused,
        keep_model,
    } = writable(db, tenant, actor, authority, pages, now).await?;
    // The source wiki as the file describes it, with what the operator added (0090 A8).
    // Read first: a zone the tz database does not have stops the job before it writes
    // anything, the issuer's accounts included (13 §5.16).
    let wiki = wiki
        .clone()
        .with(&request.wiki)
        .map_err(|e| IngestError::Store(e.to_string()))?;
    progress(Stage::Census);
    let c = census(db, tenant, pages.iter())
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
    if c.imported == 0 && c.talk == 0 {
        return Err(IngestError::Store(
            "the file holds no page this wiki can import".into(),
        ));
    }
    progress(Stage::Pages);
    let accounts = crate::talk_import::accounts_of(pages.iter());
    let authors = Authors::Imported {
        issuer: request.issuer.as_deref(),
        accounts: &accounts,
        prefix: &request.prefix,
    };
    let mut attestation = Attestation::by(actor);
    attestation.tags.clone_from(&request.tags);
    if let Some(issuer) = &request.issuer {
        ensure_accounts(
            store,
            pipeline,
            tenant,
            issuer,
            &accounts,
            &attestation,
            now,
        )
        .await?;
    }
    // The talk pages are the job's work too: converted once its pages are written, since
    // threads need their subject pages and accounts, and before its finish record, which
    // carries their counts. A job is not `finished` with them undone (0104 A8).
    let mut talk = crate::talk_import::TalkCounts::default();
    let convert = !(request.skip_talk || c.talk == 0);
    let talk_pages: Vec<Page> = if convert {
        pages
            .iter()
            .filter(|p| crate::talk_import::is_talk_page(p))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    // Boxed: with the conversion inside it the future is too large to hold inline in
    // every caller's.
    let (outcome, read) = Box::pin(import_pages_then(
        store,
        pipeline,
        tenant,
        attestation,
        Import {
            source: request.source.clone(),
            version: request.version.clone(),
            history: !c.current_only,
            summary: request.summary.clone(),
            job_id,
            left_out: refused_lines(refused),
            keep_model,
        },
        &authors,
        pages.iter().cloned(),
        now,
        async |job| {
            let mut extra = serde_json::Map::new();
            if !convert {
                return Ok(extra);
            }
            progress(Stage::Talk);
            let ctx = crate::talk_import::TalkContext {
                tenant,
                source: &request.source,
                authors: authors.clone(),
                actor,
                job: Some(job),
                site: &wiki.site,
                options: &wiki.options,
            };
            talk =
                crate::talk_import::convert_all(store, pipeline, &ctx, talk_pages.into_iter(), now)
                    .await
                    .map_err(|e| IngestError::Store(format!("converting the talk pages: {e}")))?;
            extra.insert(
                "talk".into(),
                serde_json::to_value(&talk).map_err(|e| IngestError::Store(e.to_string()))?,
            );
            Ok(extra)
        },
    ))
    .await?;
    Ok(ImportReport {
        census: c,
        outcome,
        read,
        talk,
    })
}
