//! The dispatch of a hiding (03 §9.10; 0126 §2): what an `acl` record does to the tables
//! and outputs whose registry entry says `hide = { flag = … }`.
//!
//! A hiding is applied by three projections, each at its own step of the pipeline, since
//! each reads what the steps before it wrote: [`crate::actors::AclProjection`] at the
//! registry step, once it has written `view.acl` and a set's members;
//! [`crate::moderation::ModerationProjection`] at the sources step; and
//! [`crate::identity::IdentityProjection`] at the clusters step. Each calls [`dispatch`]
//! with its step, and the dispatch calls, from the one list the registries are held
//! against ([`crate::erasure::handlers`]), the handlers that are that step's, in the
//! list's order. No projection calls a handler itself.
//!
//! A handler reports what it changed ([`Shown`]), and the dispatch, not the handler, turns
//! that into the generation bumps, the purge tags and the queues of 03 §9.6. The update
//! stream's handler is a module of a crate above this one, and a worker of that crate runs
//! it: the dispatch queues its work ([`crate::erasure::Queue`]), and notes what a
//! restriction hides ([`crate::PgCx::leaves_stream`]), which the store above both takes
//! out of the stream in the same unit of work, so that no reader is answered with it for
//! the worker's lag (0126 A51).
//!
//! implements 0126 §2 (A86)

use std::collections::BTreeSet;

use scatter_actors::acl::Target;
use scatter_log::record::Record;
use scatter_projection::{BoxFuture, Step};
use triplespace_cache_control::{Subject, Tag, tags_of};

use crate::backend::PgCx;
use crate::erasure::{Flag, Handler, Queue, handlers};

/// A set's members, each its kind (`page` or `entity`) and its ID.
pub type Members = BTreeSet<(String, String)>;

/// A hiding as a projection applies it: an `acl` record that writes, changes or retires
/// the ACL of a target.
#[derive(Debug)]
pub struct Hiding<'a> {
    /// The tenant the ACL is in.
    pub tenant: &'a str,
    /// The `acl` record.
    pub record: &'a Record,
    /// The target the record is keyed by.
    pub target: Target,
    /// A set's members as they were before the record replaced them, at the step that
    /// writes them; empty at every other step and for every other target.
    pub former: Members,
    /// The set's members as the record leaves them, likewise.
    pub members: Members,
}

impl<'a> Hiding<'a> {
    /// A hiding of `target` on `tenant`, with no member of a set written.
    #[must_use]
    pub fn new(tenant: &'a str, record: &'a Record, target: Target) -> Self {
        Self {
            tenant,
            record,
            target,
            former: Members::new(),
            members: Members::new(),
        }
    }

    /// The members the record added to the set or took from it: the set's ACL shows or
    /// hides each, and no other member's answers changed (03 §9.4, §9.6).
    #[must_use]
    pub fn moved(&self) -> Vec<Subject> {
        self.former
            .symmetric_difference(&self.members)
            .filter_map(|(kind, id)| crate::moderation::member_subject(kind, id.clone()))
            .collect()
    }

    /// The entities among the set's members as they were.
    #[must_use]
    pub fn former_entities(&self) -> Vec<String> {
        self.former
            .iter()
            .filter(|(kind, _)| kind == "entity")
            .map(|(_, id)| id.clone())
            .collect()
    }

    /// Whether the record restricts `read`: such an ACL also withdraws, in the
    /// transaction that applies it, what its targets project (0116 A6).
    ///
    /// # Errors
    ///
    /// A content that does not decode.
    pub fn restricts_read(&self) -> Result<bool, String> {
        Ok(crate::common::content(self.record)?
            .map(|v| crate::common::to_jsonb(&v))
            .is_some_and(|j| {
                j.get("restrictions")
                    .is_some_and(|r| r.get("read").is_some())
            }))
    }
}

/// What the handlers of a step changed, for the dispatch to make stale (03 §9.6).
#[derive(Debug, Default)]
pub struct Shown {
    /// The rows the handlers wrote, for the projection's count.
    pub rows: usize,
    /// The pages, entities, records, threads and file versions whose public form changed:
    /// each is bumped, and its tags queued.
    pub subjects: Vec<Subject>,
    /// The tags no subject carries: the target's own, and the tenant's where the answers
    /// that changed carry no narrower one.
    pub tags: Vec<Tag>,
    /// The entities whose public form the update stream holds (09 §9.7).
    pub stream: Vec<String>,
    /// Whether everything under the tenant may have changed, so that its visibility
    /// epoch moves in place of each subject's generation (03 §9.6).
    pub epoch: bool,
    /// Whether an interface message may have gone from its readers or come back with what
    /// encloses its page, for the wikis that say it to be told (`crate::purges::message`).
    /// One among [`Self::subjects`] is found by the dispatch.
    pub messages: bool,
    /// Whether the update stream begins a new epoch, in place of taking each entity
    /// (0118 A11).
    pub refill: bool,
}

impl Shown {
    /// An entity whose public form changed with what the ACL covers: its answers are made
    /// stale, and the update stream, which holds the form, is told.
    fn entity(&mut self, id: String) {
        let subject = Subject::Entity(id.clone());
        if !self.subjects.contains(&subject) {
            self.subjects.push(subject);
        }
        if !self.stream.contains(&id) {
            self.stream.push(id);
        }
    }
}

/// A handler's function for a hiding.
pub type Run =
    for<'a> fn(&'a PgCx, &'a Hiding<'a>, &'a mut Shown) -> BoxFuture<'a, Result<(), String>>;

/// The handlers of this crate that the projection at `step` calls for a hiding, in the
/// list's order.
pub fn due(step: Step) -> impl Iterator<Item = (&'static Handler, Run)> {
    handlers().filter_map(move |h| match h.flag {
        Some(Flag::Here(at, run)) if at == step => Some((h, run)),
        _ => None,
    })
}

/// Applies a hiding at `step` (03 §9.10): calls each handler of the step, then bumps the
/// generation of what they changed, moves the tenant's visibility epoch where one asked,
/// queues the work of the handlers a worker runs, and queues the purge tags as the ACL
/// record's.
///
/// A set's members that joined or left it are made stale whatever a handler does: the
/// projection that wrote them says which they were ([`Hiding::moved`]).
///
/// # Errors
///
/// A handler's, or the database's, as text.
pub async fn dispatch(cx: &PgCx, step: Step, hiding: &Hiding<'_>) -> Result<Shown, String> {
    // The members a set took or gave up, with what a member page encloses, which answers
    // under its own tags (03 §10.5; 0127 A14).
    let mut moved = hiding.moved();
    crate::purges::enclosed(cx, hiding.tenant, &mut moved).await?;
    let mut shown = Shown {
        subjects: moved,
        ..Shown::default()
    };
    shown.stream = shown
        .subjects
        .iter()
        .filter_map(|s| match s {
            Subject::Entity(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    for (_, run) in due(step) {
        run(cx, hiding, &mut shown).await?;
    }
    // The items that link to a page among them show its title, or no longer do (06 §4.6).
    // 0038 §6 (A20)
    for id in Box::pin(crate::own_pages::showing(
        cx,
        hiding.tenant,
        &shown.subjects,
    ))
    .await?
    {
        shown.entity(id);
    }
    // The page each entity among them is filed under and the talk pages that list a
    // thread among them show what they show, under tags of their own (03 §10.5; 0127
    // A13, A7): those of what a handler reports with those of the target, as an erasure
    // adds them.
    crate::purges::listed(cx, hiding.tenant, &mut shown.subjects).await?;
    crate::purges::bump(cx, hiding.tenant, &shown.subjects).await?;
    if shown.epoch {
        crate::moderation::bump_epoch(cx, hiding.tenant).await?;
    }
    for handler in handlers() {
        let Some(Flag::Queued(queue)) = handler.flag else {
            continue;
        };
        match queue {
            // The stream removes or restores each entity, as it does for an entity's own
            // restriction (09 §9.7; 0118 §8): it holds the public form. What a restriction
            // hides does not wait for the worker: it is noted, and the store takes it out
            // of the stream before this unit of work commits (0126 A51).
            Queue::Stream => {
                let ids: Vec<&str> = shown.stream.iter().map(String::as_str).collect();
                crate::rdf_work::queue(cx, hiding.tenant, &ids).await?;
                if shown.refill {
                    crate::rdf_work::refill(cx, hiding.tenant).await?;
                } else if hiding.restricts_read()? {
                    cx.leaves_stream(hiding.tenant, &shown.stream);
                }
            }
        }
    }
    let mut tags = shown.tags.clone();
    tags.extend(tags_of(&shown.subjects));
    crate::moderation::queue_acl_purges(cx, hiding.tenant, &tags, hiding.record).await?;
    // An ACL on a record is one of a message's where it asks for the tenant's own tag: it
    // hides the text the page shows, or hides for privacy one that an answer from before
    // the edit that replaced it can still say. Any other changes no answer that says one.
    let told = match hiding.target {
        Target::Record { .. } => shown.tags.contains(&Tag::Tenant(hiding.tenant.to_owned())),
        _ => true,
    };
    if shown.messages
        || told && crate::pages::any_message(cx, hiding.tenant, &shown.subjects).await?
    {
        let h = hiding.record.header();
        let cause = (h.partition, h.offset);
        crate::purges::message(cx, hiding.tenant, crate::purges::Reason::Acl, cause).await?;
    }
    Ok(shown)
}

/// Each handler's part of a hiding, under its name in the registries: the list in
/// [`crate::erasure`] fails to compile when one it gives a step has no function here.
pub(crate) mod run {
    use scatter_actors::acl::Target;
    use triplespace_cache_control::Tag;

    use super::{Hiding, Shown};
    use crate::backend::PgCx;

    /// `view.projected_statement` (06 §7.2): what the ACL hides is withdrawn, and the
    /// entities it may hide or show again are queued for composition: a set's members
    /// as they were, and every target as it now is.
    ///
    /// An entity a statement was withdrawn from named the hidden one in its answers, and
    /// so did each member of its cluster, which holds its statements in the fused body:
    /// both are made stale with the target, so that no layer keeps what the row held
    /// until the composition runs, as an erasure does (0126 A49; A15, A23).
    pub async fn inverse(cx: &PgCx, hiding: &Hiding<'_>, shown: &mut Shown) -> Result<(), String> {
        let withdrawn = crate::inverse::acl_changed(
            cx,
            hiding.tenant,
            &hiding.target,
            hiding.restricts_read()?,
            &hiding.former_entities(),
        )
        .await?;
        for id in withdrawn {
            for partner in crate::erasure::partners_of(cx, hiding.tenant, &id).await? {
                shown.entity(partner);
            }
            shown.entity(id);
        }
        Ok(())
    }

    /// `view.sitelink` (06 §4.5): an entity that not everyone may read takes no page from
    /// another, so each entity that holds a page of one the ACL hides or shows is queued for
    /// composition: the target's, or those of a set's members as they were and as they are.
    /// A namespace's or a graph's restriction moves the tenant's visibility epoch and begins
    /// the stream again, so what it changes is composed as it is next read.
    pub async fn sitelinks(cx: &PgCx, hiding: &Hiding<'_>, _: &mut Shown) -> Result<(), String> {
        let ids = match &hiding.target {
            Target::Entity(id) => vec![id.clone()],
            Target::Set(set) => {
                let mut ids = crate::sitelinks::set_entities(cx, hiding.tenant, *set).await?;
                ids.extend(hiding.former_entities());
                ids
            }
            _ => return Ok(()),
        };
        crate::sitelinks::readers_changed(cx, hiding.tenant, &ids).await
    }

    /// `view.report_entry` (0047 §4.5): a read restriction changes what reports may
    /// list. A page's reaches that page, its talk page and what it links to; an entity's,
    /// its talk page; a namespace's, a set's, the tenant's or the `pages` graph's, the whole
    /// tenant.
    pub async fn reports(cx: &PgCx, hiding: &Hiding<'_>, _: &mut Shown) -> Result<(), String> {
        let key = match &hiding.target {
            Target::Page(p) => format!("page:{p}"),
            Target::Namespace(_) | Target::Set(_) | Target::Tenant(_) => "tenant".to_owned(),
            Target::Graph(g) if g == "pages" => "tenant".to_owned(),
            // The stored entries name pages and categories, by title, and count the links
            // and the members of pages. A report that lists entities, of the `local` graph
            // or of a mirror, stores none and is read under the restrictions as they stand;
            // an entity's talk page is a page, which its restriction may take with it
            // (09 §4.4).
            Target::Entity(id) => {
                let talk = crate::moderation::talk_page_of_entity(cx, hiding.tenant, id).await?;
                let Some(talk) = talk else {
                    return Ok(());
                };
                format!("page:{talk}")
            }
            Target::Graph(_)
            | Target::Statement(_)
            | Target::Property(_)
            // A page is listed or not by what restricts it whole. A hidden text takes the
            // links and categories the entries are counted from, and `pages`, which takes
            // them, queues their keys.
            | Target::Record { .. }
            // No entry names an account or a file.
            | Target::Actor(_)
            | Target::Blob(_) => return Ok(()),
        };
        let h = hiding.record.header();
        let keys = [key].into();
        crate::reports::queue_restricting(cx, hiding.tenant, h.partition, h.offset, &keys).await
    }

    /// What the views draw from the text a page shows (09 §6.3; 0126 A69): its length, its
    /// words, its links and categories and where it redirects. They are taken while the text
    /// is hidden, and written again once it is shown, so that no reader of them asks
    /// whether it is. The reports that count them are read live until the worker has
    /// recomputed them, as after a restriction (0126 A51).
    ///
    /// Answers that carry no tag of the page's drew the text: a page that transcludes it or
    /// marks its links to a redirect, the lists of links and members, and, of an Interface
    /// page, the wiki's messages. The tenant's tag reaches them all, and the dispatch tells
    /// the other wikis of a message of the instance's primary one (0126 A68, A76).
    pub async fn pages(cx: &PgCx, hiding: &Hiding<'_>, shown: &mut Shown) -> Result<(), String> {
        let Target::Record { partition, offset } = &hiding.target else {
            return Ok(());
        };
        let tenant = hiding.tenant;
        let Some(mut page) = crate::pages::hide_text(cx, tenant, *partition, *offset).await? else {
            return Ok(());
        };
        shown.rows += usize::try_from(page.rows).unwrap_or(0);
        if !page.turned {
            return Ok(());
        }
        page.touched.insert(format!("page:{}", page.page_id));
        let h = hiding.record.header();
        crate::reports::queue_restricting(cx, tenant, h.partition, h.offset, &page.touched).await?;
        shown.tags.push(Tag::Tenant(tenant.to_owned()));
        Ok(())
    }

    /// The links the posts of a thread make (09 §6.3; 0126 A76): a hidden text's are taken,
    /// as a page's are, and written again once it is shown. A list of links carries no tag
    /// of the thread's, so the tenant's goes with them, and the reports that count them are
    /// read live until the worker has recomputed them. The thread's own answers, and those of
    /// the talk pages that list it, are told by the flags' handler, whether or not the text
    /// has a link.
    pub async fn threads(cx: &PgCx, hiding: &Hiding<'_>, shown: &mut Shown) -> Result<(), String> {
        let Target::Record { partition, offset } = &hiding.target else {
            return Ok(());
        };
        let tenant = hiding.tenant;
        let hidden = crate::threads::hide_text(cx, tenant, *partition, *offset).await?;
        let Some(mut links) = hidden else {
            return Ok(());
        };
        links.touched.insert(format!("page:{}", links.thread));
        let h = hiding.record.header();
        crate::reports::queue_restricting(cx, tenant, h.partition, h.offset, &links.touched)
            .await?;
        shown.tags.push(Tag::Tenant(tenant.to_owned()));
        Ok(())
    }

    /// The flags of a page, an entity, a record and a file version (09 §6.2, §6.3).
    pub async fn moderation(
        cx: &PgCx,
        hiding: &Hiding<'_>,
        shown: &mut Shown,
    ) -> Result<(), String> {
        crate::moderation::flag(cx, hiding, shown).await
    }

    /// `view.cluster`, `view.cluster_member` and `view.link` (04 §4.4; 09 §9.7): a member
    /// some readers may not read leaves its cluster, and comes back when the restriction is
    /// lifted. Each entity whose cluster changed held the member's statements in its fused
    /// body, or holds them again, and is made stale with the member (0126 A49).
    pub async fn identity(cx: &PgCx, hiding: &Hiding<'_>, shown: &mut Shown) -> Result<(), String> {
        let (applied, regrouped) =
            crate::identity::acl_written(cx, hiding.tenant, hiding.record).await?;
        shown.rows += applied.rows;
        for id in regrouped {
            shown.entity(id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scatter_projection::Projection;

    use crate::backend::PgBackend;

    fn names(step: Step) -> Vec<&'static str> {
        due(step).map(|(h, _)| h.name).collect()
    }

    // 0126 §2; 03 §9.10: each projection that applies a hiding calls the handlers of its
    // own step, and between them the three steps call every handler of this crate that an
    // entry names for a hiding.
    #[test]
    fn a_hiding_calls_the_handlers_of_each_projections_step() {
        let acl = <crate::actors::AclProjection as Projection<PgBackend>>::step(
            &crate::actors::AclProjection,
        );
        let moderation = <crate::moderation::ModerationProjection as Projection<PgBackend>>::step(
            &crate::moderation::ModerationProjection,
        );
        let identity = <crate::identity::IdentityProjection as Projection<PgBackend>>::step(
            &crate::identity::IdentityProjection,
        );
        assert_eq!(
            (acl, moderation, identity),
            (Step::Registry, Step::Sources, Step::Clusters)
        );
        assert_eq!(names(Step::Registry), ["inverse", "sitelinks", "reports"]);
        assert_eq!(names(Step::Sources), ["threads", "moderation", "pages"]);
        assert_eq!(names(Step::Clusters), ["identity"]);
        let here: usize = Step::ALL.iter().map(|s| due(*s).count()).sum();
        assert_eq!(here, 7, "no handler is at a step no projection applies");
        for step in [
            Step::Resolution,
            Step::Activity,
            Step::Addressing,
            Step::Rdf,
        ] {
            assert!(names(step).is_empty());
        }
        // The one a worker runs, from the queue the dispatch fills at every step.
        let queued: Vec<&str> = handlers()
            .filter(|h| matches!(h.flag, Some(Flag::Queued(_))))
            .map(|h| h.name)
            .collect();
        assert_eq!(queued, ["updates"]);
        // And every handler an entry names for a hiding is one of the seven.
        let flagged = handlers().filter(|h| h.flag.is_some()).count();
        assert_eq!(flagged, here + queued.len());
    }

    // 0126 §2; 03 §9.6: a set's members that joined or left it are the subjects of the
    // step that wrote them, and those that stayed are not.
    #[test]
    fn the_members_a_set_gained_or_lost_are_made_stale() {
        let record = crate::erasure::tests::target(crate::actors::payload::ACL, Some("set:7"), &[]);
        let member = |kind: &str, id: &str| (kind.to_owned(), id.to_owned());
        let mut hiding = Hiding::new("t", &record, Target::Set(7));
        hiding.former = [member("entity", "Q1"), member("page", "4")].into();
        hiding.members = [member("entity", "Q2"), member("page", "4")].into();
        assert_eq!(
            hiding.moved(),
            [Subject::Entity("Q1".into()), Subject::Entity("Q2".into())]
        );
        assert_eq!(hiding.former_entities(), ["Q1"]);
        assert!(Hiding::new("t", &record, Target::Set(7)).moved().is_empty());
    }
}
