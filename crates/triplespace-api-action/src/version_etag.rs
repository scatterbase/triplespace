//! Version `ETag`s (03 §9.3; 0014 §3, A40): an `ETag` a module works out from what its
//! answer is drawn from, before it draws it, so that a request whose `If-None-Match`
//! names it is answered `304` without the answer being built.
//!
//! **What it hashes.** For `wbgetentities`: this binary's build, the tenant and its base,
//! every parameter of the request and its `Accept-Language`, the caller's groups, the
//! tenant's L0 epoch (0014 A39) and the frontier of its table of names; then, for each ID
//! asked, as given and as served, the versions of its rows in `view.entity` (the tenant's
//! and the shared view's: `resolved_version`, `generation` and the writing transaction;
//! [`triplespace_projections::read::versions`]), whether the caller may read it and how
//! it is restricted (its chain now, so that a restriction lapsing changes the `ETag`),
//! and the clusters of the entities its values name, which decide how they are served
//! (04 §4.12). Whatever else the body holds moves `resolved_version`: a member's when
//! another member of its cluster changes (04 §4.4), and a target's when what is
//! projected onto it changes, once its queued composition has run (06 §7.5).
//!
//! **Where the versions come from** (0014 A40). A request with credentials reads them
//! from Postgres, one indexed query for every ID, so that an editor is never told
//! `304` about what they have just changed; one without reads L0, which holds them for
//! [`crate::l0::VERSION_TTL`], as a proxy holds the answer itself for a minute. The
//! process that writes an entity drops what its L0 holds of the entity's versions.
//!
//! **Before and after.** What a version's values and holding graphs are is known only once
//! its body is built: [`Plan::after`] files them in L0 under the version, and
//! [`Plan::before`] reads them back. A version not built in this process yet has no
//! `ETag` before; its answer is built and tagged after, and the next request finds it.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use scatter_wikibase_ids::IdForm;
use scatter_wikibase_model::id::EntityId;
use sha2::{Digest as _, Sha256};
use triplespace_projections::common::Partitions as _;
use triplespace_projections::read::Version;

use crate::api::Ctx;
use crate::response::ApiError;
use scatter_wikibase_ids::TriplespaceId as _;

/// What one version of an entity's body was drawn from beyond the version: the entity
/// IDs it names as values, whose clusters decide how they are served, and how it is held:
/// every graph that contributes to it, each of whose ACLs is part of its chain (09 §9.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drawn {
    /// The value IDs ([`crate::entity_json::value_ids`]).
    pub values: Vec<String>,
    /// How it is held ([`crate::pages::Held::of`]), as the answer decides it by.
    pub held: crate::pages::Held,
}

/// One ID of the request: as given, and as served.
#[derive(Debug, Clone)]
struct Asked {
    given: String,
    id: EntityId,
    versions: Vec<Version>,
}

/// A request's version `ETag` in the making: everything but what each version was drawn
/// from.
#[derive(Debug)]
pub struct Plan {
    head: String,
    asked: Vec<Asked>,
}

/// The stamp an entity's version is filed under in L0: its ID and its rows' versions.
fn stamp(id: &EntityId, versions: &[Version]) -> String {
    let mut s = id.as_str().to_string();
    for (tenant, rv, generation, xmin) in versions {
        let _ = write!(s, "@{tenant}:{rv}:{generation}:{xmin}");
    }
    s
}

fn hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// A part of the hash, framed by its length, so that no two sequences of parts run
/// together into the same bytes.
fn part(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

impl Plan {
    /// The plan for `wbgetentities` of `given`, or `None` where its answer has no version
    /// `ETag`: not a `GET`, or an ID that does not parse or that `view.entity` holds no row
    /// for (a missing ID, a keyed one no graph holds, a provider's alias), whose answer
    /// is cheap to build and is tagged by its body.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn entities(ctx: &Ctx, given: &[String]) -> Result<Option<Self>, ApiError> {
        if !ctx.get {
            return Ok(None);
        }
        let (stamped_at, registry) = ctx
            .app
            .registry_stamped(ctx.db(), &ctx.tenant.slug)
            .await
            .map_err(ApiError::internal)?;
        let mut asked = Vec::with_capacity(given.len());
        for g in given {
            let Ok(id) = crate::modules::entities::parse_id(g) else {
                return Ok(None);
            };
            let id = crate::entity_json::canonical_in(id, registry);
            asked.push(Asked {
                given: g.clone(),
                id,
                versions: Vec::new(),
            });
        }
        let ids: Vec<String> = asked.iter().map(|a| a.id.as_str().to_string()).collect();
        // Any credential, a session or a key, asks Postgres (0014 A40).
        let i = &ctx.caller.identity;
        let exact = i.session.is_some() || i.credential.is_some() || i.is_authenticated();
        let versions = ctx
            .app
            .l0()
            .versions(ctx.db(), &ctx.tenant.slug, &ids, exact)
            .await
            .map_err(ApiError::internal)?;
        for a in &mut asked {
            match versions.get(a.id.as_str()) {
                Some(v) => a.versions.clone_from(v),
                None => return Ok(None),
            }
        }
        let epoch = ctx
            .reader()
            .epoch(&ctx.tenant.slug)
            .await
            .map_err(ApiError::internal)?;
        let mut h = Sha256::new();
        part(&mut h, b"triplespace version etag 1");
        part(
            &mut h,
            ctx.app.build().json()["build"].to_string().as_bytes(),
        );
        part(&mut h, ctx.tenant.slug.as_bytes());
        part(&mut h, ctx.tenant.base.as_bytes());
        for (k, v) in ctx.params.pairs() {
            part(&mut h, k.as_bytes());
            part(&mut h, v.as_bytes());
        }
        part(
            &mut h,
            ctx.accept_language.as_deref().unwrap_or("").as_bytes(),
        );
        let e = &ctx.caller.effective;
        part(
            &mut h,
            format!(
                "{}|{}|{}",
                e.groups.iter().cloned().collect::<Vec<_>>().join(","),
                e.reads_as.iter().cloned().collect::<Vec<_>>().join(","),
                e.reads_every
            )
            .as_bytes(),
        );
        part(&mut h, &epoch.to_le_bytes());
        part(&mut h, format!("{stamped_at:?}").as_bytes());
        Ok(Some(Self {
            head: hex(&h.finalize()),
            asked,
        }))
    }

    /// The `ETag`, before the answer is built, from what L0 holds of each version: `None`
    /// where it holds nothing of one, which this process has not built yet.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn before(&self, ctx: &Ctx) -> Result<Option<String>, ApiError> {
        let mut drawn = Vec::with_capacity(self.asked.len());
        for a in &self.asked {
            match ctx
                .app
                .l0()
                .drawn(&ctx.tenant.slug, &stamp(&a.id, &a.versions))
                .await
            {
                Some(d) => drawn.push(d),
                None => return Ok(None),
            }
        }
        self.etag(ctx, &drawn).await.map(Some)
    }

    /// The `ETag` of the answer just built, from what each version was drawn from, which
    /// it files in L0 for [`Self::before`]. `drawn` is by ID as served; an ID the answer
    /// did not serve whole (missing to the caller) was drawn from nothing it names.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn after(
        &self,
        ctx: &Ctx,
        mut drawn: BTreeMap<String, Drawn>,
    ) -> Result<String, ApiError> {
        let mut list = Vec::with_capacity(self.asked.len());
        for a in &self.asked {
            let d = drawn.remove(a.id.as_str()).unwrap_or(Drawn {
                values: Vec::new(),
                held: crate::pages::Held::default(),
            });
            let s = stamp(&a.id, &a.versions);
            // Only a body served whole says what its version is drawn from.
            if !d.values.is_empty() || d.held != crate::pages::Held::default() {
                ctx.app
                    .l0()
                    .keep_drawn(&ctx.tenant.slug, &s, d.clone())
                    .await;
            }
            list.push(Arc::new(d));
        }
        self.etag(ctx, &list).await
    }

    async fn etag(&self, ctx: &Ctx, drawn: &[Arc<Drawn>]) -> Result<String, ApiError> {
        let reader = ctx.reader();
        let tenant = &ctx.tenant.slug;
        let values: Vec<String> = {
            let mut all: Vec<String> = drawn.iter().flat_map(|d| d.values.clone()).collect();
            all.sort_unstable();
            all.dedup();
            all
        };
        let matches = reader
            .exact_matches(tenant, &values)
            .await
            .map_err(ApiError::internal)?;
        let mut h = Sha256::new();
        part(&mut h, self.head.as_bytes());
        let at = scatter_actors::Timestamp(crate::edit::now_micros());
        for (a, d) in self.asked.iter().zip(drawn) {
            part(&mut h, a.given.as_bytes());
            part(&mut h, stamp(&a.id, &a.versions).as_bytes());
            // Whether the caller reads it, and how it is restricted, as the answer decides
            // them: its chain as of now, so that a restriction lapsing changes the `ETag`.
            let chain = triplespace_projections::acl_read::entity_chain(
                &reader,
                tenant,
                a.id.as_str(),
                &d.held,
            )
            .await
            .map_err(ApiError::internal)?;
            let decision = scatter_actors::read_decision(&ctx.caller.effective, &chain, at);
            part(&mut h, format!("{decision:?}").as_bytes());
            if a.id.form() != IdForm::Foreign {
                // As the answer's `ts-visibility` reads it.
                let held = triplespace_projections::acl_read::held_entity_chain(
                    &reader,
                    tenant,
                    a.id.as_str(),
                )
                .await
                .map_err(ApiError::internal)?;
                let vis = crate::pages::visibility_of(&held);
                part(&mut h, format!("{vis:?}").as_bytes());
            }
            for v in &d.values {
                part(&mut h, v.as_bytes());
                part(&mut h, format!("{:?}", matches.get(v)).as_bytes());
            }
        }
        Ok(format!("\"ev-{}\"", &hex(&h.finalize())[..32]))
    }
}
