//! `wbmergeitems` and `wbcreateredirect` (18 §2.5; 04 §4.10; 21 §3.1): two items made one,
//! and an ID made to stand for another.
//!
//! **Two items of one namespace** are merged as Wikibase merges them: what the source says
//! moves to the target, and the source, once it says nothing, is redirected to it. Only what
//! the tenant's own graph says moves. For two local items that is all there is; for two
//! items of one mirror it is what the tenant has added to the source, and upstream's content
//! stays where upstream has it. The records are one unit of work, so an undone half is never
//! seen, and an edit to either item since it was read is an `editconflict`.
//!
//! **Two items of two namespaces** are the same thing and stay two items: the merge is a
//! `same-as` and moves nothing (0084 §2 (A4)).

use std::collections::BTreeSet;

use scatter_providers::Registry;
use scatter_wikibase_changeset::{
    Context, Graph, NoProperties, Operation, Problem, ProviderOrder, validate,
};
use scatter_wikibase_fusion::key::{Bound, statement_key};
use scatter_wikibase_model::entity::{Entity, EntityType, Sitelink};
use scatter_wikibase_model::hash::Hasher;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::sites::SiteRegistry;
use scatter_wikibase_model::statement::{Snak, SnakKind, Statement};
use scatter_wikibase_model::value::DataValue;
use scatter_wikibase_resolve::same_page;
use serde_json::{Map, Value, json};
use triplespace_accounts::watch;
use triplespace_projections::link_hosts::host_of;
use triplespace_projections::read::Current;

use super::entities::{alias_seen, check_written, parse_id};
use super::sitelinks::on_host;
use super::write::{Subject, enforce, existing, no_such_entity};
use crate::api::Ctx;
use crate::edit::{self, EditMeta, Part};
use crate::pages::Held;
use crate::response::{ApiError, ApiResponse};

/// What `ignoreconflicts` may name.
pub(super) const CONFLICTS: [&str; 3] = ["description", "sitelink", "statement"];

/// Why two items cannot be merged as they stand.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Clash {
    /// Both have a description in the language.
    Description(String),
    /// Both have a page of the site.
    Sitelink(String),
    /// A statement of one names the other, by these properties.
    Statement(Vec<String>),
}

impl Clash {
    /// `failed-modify`, with the message Wikibase gives for it, which a client finds in
    /// `extradata` too.
    fn refusal(&self) -> ApiError {
        let (kind, key, what) = match self {
            Self::Description(language) => (
                "description",
                "ts-apierror-merge-description",
                language.clone(),
            ),
            Self::Sitelink(site) => ("sitelink", "ts-apierror-merge-sitelink", site.clone()),
            Self::Statement(properties) => (
                "statement",
                "ts-apierror-merge-statement",
                properties.join(", "),
            ),
        };
        let refused = ApiError::says("failed-modify", key, &[&what]);
        let said = refused.info.clone();
        refused
            .with("extradata", json!([said]))
            .with("conflict", json!({"kind": kind, "on": what}))
    }
}

/// The two items' own content after a merge.
#[derive(Debug, Clone, PartialEq)]
struct Merged {
    /// What is left of the source: what `ignoreconflicts` kept there.
    from: Entity,
    /// The target's, with what it was given.
    to: Entity,
}

/// Whether an entity says nothing.
fn says_nothing(entity: &Entity) -> bool {
    entity.labels.is_empty()
        && entity.descriptions.is_empty()
        && entity.aliases.values().all(Vec::is_empty)
        && entity.sitelinks.is_empty()
        && entity.statement_count() == 0
}

/// Moves what `from` says to `to`, both the tenant's own content. `shown` is the target as
/// it is served, a mirror's content with it: what a term or a link that moves is held
/// against.
fn moved(
    from: &Entity,
    to: &Entity,
    shown: &Entity,
    sites: &SiteRegistry,
    ignore: &BTreeSet<&str>,
) -> Result<Merged, Clash> {
    let mut left = Entity::new(from.id.clone(), from.entity_type.clone());
    let mut to = to.clone();
    let alias = |to: &mut Entity, language: &String, text: &String| {
        let has = |e: &Entity| e.aliases.get(language).is_some_and(|a| a.contains(text));
        if !has(shown) && !has(to) {
            to.aliases
                .entry(language.clone())
                .or_default()
                .push(text.clone());
        }
    };
    for (language, label) in &from.labels {
        match shown.labels.get(language) {
            None => drop(to.labels.insert(language.clone(), label.clone())),
            Some(same) if same == label => {}
            Some(_) => alias(&mut to, language, label),
        }
    }
    for (language, description) in &from.descriptions {
        match shown.descriptions.get(language) {
            None => drop(
                to.descriptions
                    .insert(language.clone(), description.clone()),
            ),
            Some(same) if same == description => {}
            Some(_) if ignore.contains("description") => {
                let kept = (language.clone(), description.clone());
                left.descriptions.insert(kept.0, kept.1);
            }
            Some(_) => return Err(Clash::Description(language.clone())),
        }
    }
    for (language, aliases) in &from.aliases {
        for text in aliases {
            alias(&mut to, language, text);
        }
    }
    for link in from.sitelinks.values() {
        if !link_moved(link, &mut to, shown, sites) {
            if !ignore.contains("sitelink") {
                return Err(Clash::Sitelink(link.site.clone()));
            }
            left.sitelinks.insert(link.site.clone(), link.clone());
        }
    }
    for statement in from.all_statements() {
        statement_moved(statement, &mut to);
    }
    Ok(Merged { from: left, to })
}

/// Gives `to` a link of the source's, or its badges where both are to one page; `false`
/// where the target has another page of that site.
fn link_moved(link: &Sitelink, to: &mut Entity, shown: &Entity, sites: &SiteRegistry) -> bool {
    let host = host_of(sites, link);
    let there = |e: &Entity| match &host {
        Some(host) => on_host(sites, &e.sitelinks, host).cloned(),
        None => e.sitelinks.get(&link.site).cloned(),
    };
    let Some(held) = there(shown) else {
        to.sitelinks.insert(link.site.clone(), link.clone());
        return true;
    };
    if !same_page(&held, link) {
        return false;
    }
    // A badge the target's page has already, a mirror's among them, is not written again.
    let badges = link.badges.iter().filter(|b| !held.badges.contains(b));
    let badges: Vec<EntityId> = badges.cloned().collect();
    if !badges.is_empty() {
        let mut own = there(to).unwrap_or_else(|| Sitelink {
            badges: Vec::new(),
            ..held
        });
        own.badges.extend(badges);
        to.sitelinks.insert(own.site.clone(), own);
    }
    true
}

/// Gives `to` a statement of the source's, under a GUID of its own; where `to` says the same
/// thing already, the references it lacks.
fn statement_moved(statement: &Statement, to: &mut Entity) {
    let key = statement_key(statement, Bound::embedded());
    let group = to
        .statements
        .entry(statement.property().clone())
        .or_default();
    let same = group
        .iter_mut()
        .find(|s| statement_key(s, Bound::embedded()) == key);
    let Some(same) = same else {
        let mut fresh = statement.clone();
        fresh.id = None;
        group.push(fresh);
        return;
    };
    let hasher = Hasher::local();
    let held: BTreeSet<String> = same
        .references
        .iter()
        .map(|r| hasher.reference(r))
        .collect();
    let lacking = statement.references.iter();
    let lacking = lacking.filter(|r| !held.contains(&hasher.reference(r)));
    same.references.extend(lacking.cloned());
}

/// The properties by which a statement of one of the two names the other, in its value, a
/// qualifier or a reference.
fn linking(from: &Entity, to: &Entity) -> Vec<String> {
    let names = |snak: &Snak, id: &EntityId| matches!(&snak.kind, SnakKind::Value(DataValue::EntityId(v)) if v.id == *id);
    let mut by: Vec<String> = Vec::new();
    for (entity, other) in [(to, &from.id), (from, &to.id)] {
        let snaks = entity.all_statements().flat_map(Statement::snaks);
        for snak in snaks.filter(|s| names(s, other)) {
            let property = snak.property.to_string();
            if !by.contains(&property) {
                by.push(property);
            }
        }
    }
    by
}

/// The tenant's own content of an entity, empty where it has none.
fn own(subject: &Subject) -> Entity {
    let local = subject.before.as_ref().and_then(Current::local);
    local
        .cloned()
        .unwrap_or_else(|| Entity::new(subject.id.clone(), subject.base.entity_type.clone()))
}

/// The operations that take an entity's own content from `was` to `after`.
fn operations(was: &Entity, after: &Entity) -> Vec<Operation> {
    let local: Vec<_> = was.all_statements().filter_map(|s| s.id.clone()).collect();
    edit::operations_from(was, &local, after)
}

/// What is wrong with an operation of the tenant's own graph, by its shape.
fn problems(registry: &Registry, op: &Operation) -> Vec<Problem> {
    let order = ProviderOrder::default();
    validate(
        op,
        &Context {
            graph: Graph::Local,
            mode: None,
            order: &order,
            providers: registry,
            types: &NoProperties,
            strict_properties: false,
        },
    )
}

/// The ID a parameter gives: `invalid-entity-id` where no entity can have it.
async fn named(ctx: &Ctx, parameter: &str) -> Result<EntityId, ApiError> {
    let id = parse_id(ctx.params.required(parameter)?)?;
    check_written(&id, ctx.registry().await?)?;
    Ok(id)
}

/// An item to merge, by the parameter that names it: one the caller may merge. Wikibase
/// says of a redirect here that its content cannot be loaded.
async fn to_merge(ctx: &Ctx, id: EntityId) -> Result<Subject, ApiError> {
    let subject = existing(ctx, id).await.map_err(|mut e| {
        if e.code == "unresolved-redirect" {
            e.code = "cant-load-entity-content".into();
        }
        e
    })?;
    may(ctx, &subject, "item-merge").await?;
    Ok(subject)
}

/// Asks a right of the caller for an entity, as [`enforce`] does.
async fn may(ctx: &Ctx, subject: &Subject, permission: &str) -> Result<(), ApiError> {
    let held = match &subject.before {
        Some(c) => Held::of(c),
        None => Held::read(ctx.db(), &ctx.tenant.slug, subject.id.as_str())
            .await
            .map_err(ApiError::internal)?,
    };
    enforce(ctx, &subject.id, &held, permission).await
}

/// `wbmergeitems`: merges `fromid` into `toid`.
pub(super) async fn wbmergeitems(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    ctx.caller.require("item-merge")?;
    let (from, to) = (named(ctx, "fromid").await?, named(ctx, "toid").await?);
    let asked = ctx.params.list("ignoreconflicts");
    if let Some(other) = asked.iter().find(|c| !CONFLICTS.contains(&c.as_str())) {
        return Err(ApiError::unrecognized_value("ignoreconflicts", other));
    }
    let ignore: BTreeSet<&str> = asked.iter().map(String::as_str).collect();
    let from = to_merge(ctx, from).await?;
    let to = to_merge(ctx, to).await?;
    for subject in [&from, &to] {
        if subject.base.entity_type != EntityType::Item {
            return Err(ApiError::says(
                "not-item",
                "wikibase-api-not-item",
                &[&subject.id],
            ));
        }
    }
    if from.id == to.id {
        return Err(ApiError::says(
            "cant-merge-self",
            "wikibase-itemmerge-cant-merge-self",
            &[],
        ));
    }
    let redirect = redirect(&from.id, &to.id);
    let done = if problems(ctx.registry().await?, &redirect).is_empty() {
        merge(ctx, &from, &to, &ignore, meta, redirect).await?
    } else if ctx.params.flag("ts-nolink") {
        return Err(ApiError::says(
            "ts-cross-namespace-merge",
            "ts-apierror-cross-namespace-merge",
            &[&from.id, &to.id],
        ));
    } else {
        link(ctx, &from, &to, meta).await?
    };
    let mut body = Map::new();
    body.insert("success".into(), json!(1));
    body.insert("redirected".into(), json!(u8::from(done.redirected)));
    let named = [("from", &from), ("to", &to)];
    for ((name, subject), revid) in named.into_iter().zip(done.revids) {
        body.insert(
            name.into(),
            json!({"id": subject.id.as_str(), "type": "item", "lastrevid": revid}),
        );
    }
    if let Some(held) = done.linked {
        body.insert(
            "ts-link".into(),
            json!(if held { "held" } else { "active" }),
        );
    }
    let mut response = ApiResponse::ok(Value::Object(body));
    if done.linked == Some(true) {
        response.warn(
            "wbmergeitems",
            ApiError::warning("ts-apiwarn-merge-held", &[&from.id, &to.id]),
        );
    }
    Ok(response)
}

/// What a merge did.
struct Done {
    /// Whether the source is a redirect now.
    redirected: bool,
    /// The revision the source is at, and the target.
    revids: [Option<u64>; 2],
    /// For two items that were linked and not merged: whether the link is held (04 §4.11).
    linked: Option<bool>,
}

/// The revision an entity was at when it was read.
fn revid(subject: &Subject) -> Option<u64> {
    subject.before.as_ref().and_then(|c| c.lastrevid)
}

/// Merges two items of one namespace.
async fn merge(
    ctx: &Ctx,
    from: &Subject,
    to: &Subject,
    ignore: &BTreeSet<&str>,
    meta: &EditMeta,
    redirect: Operation,
) -> Result<Done, ApiError> {
    if !ignore.contains("statement") {
        let by = linking(&from.base, &to.base);
        if !by.is_empty() {
            return Err(Clash::Statement(by).refusal());
        }
    }
    let rules = super::sitelinks::rules(ctx).await?;
    let (was_from, was_to) = (own(from), own(to));
    let merged = moved(&was_from, &was_to, &to.base, &rules.sites, ignore)
        .map_err(|clash| clash.refusal())?;
    let redirected = says_nothing(&merged.from);
    // Wikibase's own comments, which the site words as it words an adopted revision's.
    let comment = |direction: &str, other: &EntityId| {
        let auto = format!("/* wbmergeitems-{direction}:0||{other} */");
        Some(match meta.summary.as_deref().filter(|s| !s.is_empty()) {
            Some(summary) => format!("{auto} {summary}"),
            None => auto,
        })
    };
    let mut emptied = operations(&was_from, &merged.from);
    if redirected {
        emptied.push(redirect);
    }
    let parts = [
        Part {
            ops: emptied,
            comment: comment("to", &to.id),
        },
        Part {
            ops: operations(&was_to, &merged.to),
            comment: comment("from", &from.id),
        },
    ];
    if parts.iter().all(|p| p.ops.is_empty()) {
        // All that could be merged is the source's by `ignoreconflicts`.
        ctx.unchanged("Nothing of the source could be merged into the target.");
        return Ok(Done {
            redirected,
            revids: [revid(from), revid(to)],
            linked: None,
        });
    }
    let seen: Vec<&Current> = [from, to]
        .iter()
        .filter_map(|s| s.before.as_ref())
        .collect();
    let written = edit::commit_parts(ctx, &parts, meta, &seen).await?;
    // A watch of the source is of the target too, as long as the one stands for the other
    // (16 §4.3); the one who merged watches the target as an item edited.
    if let Some(actor) = &ctx.caller.identity.actor_key {
        let target = (watch::kind::ENTITY, to.id.to_string());
        crate::watching::after_write(ctx, actor, &target, crate::watching::Auto::Edit).await?;
    }
    let at = |n: usize, subject| written.get(n).copied().flatten().or_else(|| revid(subject));
    Ok(Done {
        redirected,
        revids: [at(0, from), at(1, to)],
        linked: None,
    })
}

/// Links two items of two namespaces as the same thing (04 §4.3), which needs `ts-link`.
/// `ignoreconflicts` has nothing to ignore: each keeps what it says, and the view they share
/// has both.
async fn link(ctx: &Ctx, from: &Subject, to: &Subject, meta: &EditMeta) -> Result<Done, ApiError> {
    ctx.caller.require("ts-link")?;
    may(ctx, from, "ts-link").await?;
    may(ctx, to, "ts-link").await?;
    if linked(ctx, from, to).await? {
        ctx.unchanged("The two items are linked as the same thing already.");
        return Ok(Done {
            redirected: false,
            revids: [revid(from), revid(to)],
            linked: Some(false),
        });
    }
    let mut op = Operation::SameAs {
        id: None,
        ids: vec![from.id.clone(), to.id.clone()],
    };
    op.complete(&ProviderOrder::default());
    let wrong = problems(ctx.registry().await?, &op);
    if !wrong.is_empty() {
        return Err(edit::not_valid(&wrong));
    }
    let part = Part {
        ops: vec![op],
        comment: meta.summary.clone(),
    };
    edit::commit_parts(ctx, &[part], meta, &[]).await?;
    let held = !linked(ctx, from, to).await?;
    let mut revids = [revid(from), revid(to)];
    for (at, subject) in revids.iter_mut().zip([from, to]) {
        let now = edit::current(ctx, &subject.id).await?;
        *at = now.and_then(|c| c.lastrevid).or(*at);
    }
    Ok(Done {
        redirected: false,
        revids,
        linked: Some(held),
    })
}

/// Whether two items are in one cluster.
async fn linked(ctx: &Ctx, from: &Subject, to: &Subject) -> Result<bool, ApiError> {
    use triplespace_projections::common::Partitions as _;
    let cluster = ctx
        .client
        .membership(&ctx.tenant.slug, from.id.as_str())
        .await
        .map_err(ApiError::internal)?;
    Ok(cluster.is_some_and(|c| c.members.contains(&to.id.to_string())))
}

/// The operation that makes `from` stand for `to`.
fn redirect(from: &EntityId, to: &EntityId) -> Operation {
    Operation::Redirect {
        from: from.clone(),
        to: to.clone(),
        upstream: None,
    }
}

/// `target-is-incompatible`: the two are not of a kind, or not of one namespace.
fn incompatible(from: &EntityId, to: &EntityId) -> ApiError {
    ApiError::says(
        "target-is-incompatible",
        "ts-apierror-redirect-incompatible",
        &[&from, &to],
    )
}

fn no_entity(id: &EntityId) -> ApiError {
    no_such_entity(id.as_str())
}

/// `wbcreateredirect`: makes `from` an alias of `to`. `from` is an item whose own content is
/// gone, a redirect already, or a property, which may be retired for a mirrored one (04
/// §4.10).
pub(super) async fn wbcreateredirect(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let (from, to) = (named(ctx, "from").await?, named(ctx, "to").await?);
    let property = from.implied_entity_type() == Some("property");
    let right = if property {
        "ts-linkproperty"
    } else {
        "item-redirect"
    };
    ctx.caller.require(right)?;
    if from == to {
        return Err(ApiError::says(
            "source-and-target-are-the-same",
            "wikibase-redirect-source-and-target-are-the-same",
            &[],
        ));
    }
    let registry = ctx.registry().await?;
    let op = redirect(&from, &to);
    if !problems(registry, &op).is_empty() {
        return Err(incompatible(&from, &to));
    }
    let target = target(ctx, &to).await?;
    let held = if let Some(before) = edit::for_edit(ctx, &from).await? {
        let held = Held::of(&before);
        for permission in ["edit", right] {
            enforce(ctx, &from, &held, permission).await?;
        }
        if before.resolved.entity.entity_type != target.resolved.entity.entity_type {
            return Err(incompatible(&from, &to));
        }
        if property {
            same_data_type(&before, &target)?;
        } else if before.local().is_some_and(|own| !says_nothing(own)) {
            return Err(ApiError::says(
                "origin-not-empty",
                "wikibase-redirect-origin-not-empty",
                &[&from],
            ));
        }
        Some(before)
    } else {
        // A redirect may be pointed elsewhere.
        let held = Held::read(ctx.db(), &ctx.tenant.slug, from.as_str())
            .await
            .map_err(ApiError::internal)?;
        for permission in ["edit", right] {
            enforce(ctx, &from, &held, permission).await?;
        }
        let alias = alias_seen(ctx, &from).await?;
        let alias = alias.ok_or_else(|| no_entity(&from))?;
        if alias.through.is_empty() && alias.target == to {
            ctx.unchanged("The entity is a redirect to that one already.");
            return Ok(redirected_to(&to));
        }
        None
    };
    let part = Part {
        ops: vec![op],
        comment: meta.summary.clone(),
    };
    let seen: Vec<&Current> = held.iter().chain([&target]).collect();
    edit::commit_parts(ctx, &[part], meta, &seen).await?;
    Ok(redirected_to(&to))
}

fn redirected_to(to: &EntityId) -> ApiResponse {
    ApiResponse::ok(json!({"success": 1, "redirect": to.as_str()}))
}

/// What a redirect is to: an entity the caller may read, and no redirect itself.
async fn target(ctx: &Ctx, to: &EntityId) -> Result<Current, ApiError> {
    let Some(found) = edit::for_edit(ctx, to).await? else {
        return Err(match alias_seen(ctx, to).await? {
            Some(alias) => ApiError::says(
                "target-is-redirect",
                "wikibase-redirect-target-is-redirect",
                &[&to],
            )
            .with(
                "redirects",
                json!({"from": to.as_str(), "to": alias.target.as_str()}),
            ),
            None => no_entity(to),
        });
    };
    if crate::pages::entity_readable(ctx, to.as_str(), &Held::of(&found)).await? {
        Ok(found)
    } else {
        Err(no_entity(to))
    }
}

/// A property's statements are served under what it stands for, so the two take one kind of
/// value (04 §4.10).
fn same_data_type(from: &Current, to: &Current) -> Result<(), ApiError> {
    let (a, b) = (&from.resolved.entity, &to.resolved.entity);
    if a.datatype == b.datatype {
        return Ok(());
    }
    let of = |e: &Entity| e.datatype.as_ref().map_or("", |d| d.id()).to_string();
    Err(ApiError::says(
        "target-is-incompatible",
        "ts-apierror-redirect-datatype",
        &[&a.id, &of(a), &b.id, &of(b)],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(value: &Value) -> Entity {
        Entity::from_value(value.clone()).unwrap().entity
    }

    fn ignoring(from: &Value, to: &Value, shown: &Value, ignore: &[&str]) -> Result<Merged, Clash> {
        let sites = SiteRegistry::default_registry();
        let ignore = ignore.iter().copied().collect();
        moved(&item(from), &item(to), &item(shown), sites, &ignore)
    }

    /// 0084 §2 (A4): a mirror's term or link stands on the target as the target's own does,
    /// and what the target shows already is not written again.
    #[test]
    fn what_moves_is_held_against_what_the_target_shows() {
        let from = json!({"id": "Q1", "type": "item",
            "labels": {"en": {"language": "en", "value": "Moon"},
                       "fr": {"language": "fr", "value": "Lune"}},
            "sitelinks": {"enwiki": {"site": "enwiki", "title": "Moon", "badges": ["Q7"]}}});
        let to = json!({"id": "Q2", "type": "item"});
        let shown = json!({"id": "Q2", "type": "item",
            "labels": {"en": {"language": "en", "value": "The Moon"},
                       "fr": {"language": "fr", "value": "Lune"}},
            "sitelinks": {"enwiki": {"site": "enwiki", "title": "Moon", "badges": ["Q8"]}}});
        let merged = ignoring(&from, &to, &shown, &[]).unwrap();
        assert!(says_nothing(&merged.from), "{:?}", merged.from);
        assert!(merged.to.labels.is_empty(), "{:?}", merged.to);
        assert_eq!(merged.to.aliases["en"], ["Moon"]);
        // The page is the mirror's: what is written is the badge it lacks.
        let link = &merged.to.sitelinks["enwiki"];
        assert_eq!(link.badges, [EntityId::parse("Q7").unwrap()]);
    }

    #[test]
    fn another_page_of_a_site_by_its_host_is_a_conflict() {
        let from = json!({"id": "Q1", "type": "item", "sitelinks": {
            "enwiki": {"site": "enwiki", "title": "Moon", "badges": []}}});
        let to = json!({"id": "Q2", "type": "item", "sitelinks": {
            "enwiki": {"site": "enwiki", "title": "Sun", "badges": []}}});
        let refused = ignoring(&from, &to, &to, &["description"]).unwrap_err();
        assert_eq!(refused, Clash::Sitelink("enwiki".into()));
        let merged = ignoring(&from, &to, &to, &["sitelink"]).unwrap();
        assert_eq!(merged.from, item(&from));
        assert_eq!(merged.to, item(&to));
    }
}
