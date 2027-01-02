//! Document pages (step 2; 10 §3.2; 03 §4.5, §4.7; 0051 §5; 0083 §4, §6): what a
//! `scatter:v0/page` record in a tenant's `pages` partition projects to.
//!
//! - **`view.page`**: the page's title, model and latest record, its length, time and
//!   revision count, and whether its latest text is a redirect.
//! - **`view.entity_revision`**: the text after every revision, keyed by the page ID in
//!   decimal (03 §4.4), so `prop=revisions` at any `oldid` reads one row (18 §2.4). A
//!   `move`'s row names the record that holds the text it kept; a revision whose text was
//!   erased, or withheld by its source, has a row with no text (0006 A78).
//! - **`view.redirect`**: the target of a redirect's latest text, resolved to a page ID
//!   where one exists, and kept resolved as pages are created and moved.
//! - **`view.page_text`**: the words of the title and of the latest text, which
//!   `list=search` reads where there is no search index (0014 §8; 03 §11.6).
//! - **`view.page_link`** and **`view.page_category`**: the rows the stored text makes,
//!   with `from_render = false`; the rows expanded text adds are the refresh job's
//!   (0083 §6). Links to titles are recorded by namespace and title (`6`, `{ns}:{title}`),
//!   so a link keeps its row when its target is created, moved or deleted; links into an
//!   entity namespace by entity ID (`1`); interwiki links are not rows.
//!
//! Links and categories are read with `scatter-wikitext`'s extraction from the stored
//! text, over the tenant's names: the registry's namespaces under the tenant's local
//! names (0008 A37), with the tenant's own namespaces (10 §1.3 rule 4; 0008 A54).
//!
//! All of these are what anyone may read. While the text a page shows is hidden, its rows
//! are those of a page whose text is not held (`hide_text`; 09 §6.3; 0126 A69), so a
//! reader of them asks no hiding; `view.entity_revision` keeps the text, and its readers do.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use scatter_log::cbor::Value;
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_pages::{PAYLOAD_PAGE, PageOp, TEXT_PART};
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};
use scatter_titles::Namespaces;
use scatter_wikitext::{Config, ConfigSource, Namespace, Title};
use triplespace_cache_control::Subject;

use crate::backend::PgCx;
use crate::common::{MAX_KEY, content, indexable, partition_info, time_of, to_jsonb};
use scatter_log_postgres::PgClient;

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// The payload type of a document page's records.
pub const PAYLOAD: &str = PAYLOAD_PAGE;

/// The `target_kind` of a link row naming a title as `{ns}:{title}`.
pub const TARGET_TITLE: i16 = crate::common::target_kind::TITLE;

/// The wikitext configuration the registry's namespaces give, with their canonical names.
pub fn wikitext_config() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(|| Config::new(TenantNames::default().source()))
}

/// The wikitext configuration source over the namespace registry, with a site name as
/// the Project namespace's local name where it is given.
#[must_use]
pub fn config_source(site_name: Option<&str>) -> ConfigSource {
    TenantNames {
        site_name: site_name.map(str::to_string),
        ..TenantNames::default()
    }
    .source()
}

/// A tenant's names for its namespaces (0008 §7, A37; 10 §1.3 rule 4, §3.5): the
/// registry's, Project under the site's name, and what the tenant's `namespace` records
/// give a registered number, a fixed local name and aliases. Rendering and link
/// extraction read titles through the same names, so a link the site renders as a
/// Project link is recorded as one.
///
/// A `namespace` record is the registry row as JSON (payloads.md §4), keyed
/// `namespace:{number}`; of its fields these are read: `id`, `name` (the local name, where
/// it is not the canonical one or, for Project, the site's) and `aliases`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct TenantNames {
    /// `site.name`; the canonical `Project` where none is given.
    pub site_name: Option<String>,
    /// Per namespace number: the fixed local name, and the aliases.
    pub overrides: std::collections::BTreeMap<i32, (Option<String>, Vec<String>)>,
    /// The tenant's own namespaces, numbered outside the registry (10 §1.3 rule 4; 0008
    /// A54), with their talk namespaces.
    pub added: Vec<scatter_titles::Namespace>,
}

/// A tenant's own namespace from its `namespace` record, where the record's number is not
/// the registry's (0008 A54): the registry row's fields, with `namespace_kind` for the
/// row's `kind`, since a record's `kind` is always `namespace` (payloads.md §1.2). A
/// `pages` namespace without models holds wikitext, as Project does. Its talk namespace,
/// at the next number, comes with it: `reserved` for a resolver,
/// otherwise a `triplespace-talk` namespace named `{canonical} talk` (10 §1.3 rule 2). The
/// subject's number is even and its talk's the next; a record with an odd number is
/// refused by rule 4 when the table is built.
/// `None` for a record that does not read as a namespace.
#[must_use]
pub fn own_namespace(
    id: i32,
    config: &serde_json::Value,
) -> Option<Vec<scatter_titles::Namespace>> {
    use scatter_titles::{Kind, Namespace};
    let text = |k: &str| {
        config[k]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let list = |k: &str| -> Vec<String> {
        config[k]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let canonical = text("canonical")?;
    let kind: Kind =
        serde_json::from_value(config["namespace_kind"].clone()).unwrap_or(Kind::Pages);
    let mut models = list("content_models");
    let mut default_model = text("default_model");
    if kind == Kind::Pages && models.is_empty() {
        models = vec!["wikitext".into()];
        default_model.get_or_insert_with(|| "wikitext".into());
    }
    // A subject takes an even number and its talk the next (10 §1.3 rule 2).
    let talk = id + 1;
    let subject = Namespace {
        id,
        canonical: canonical.clone(),
        name: text("name"),
        kind,
        content_models: models,
        default_model,
        normalizer: text("normalizer")
            .or_else(|| (kind == Kind::Pages).then(|| "first-letter".into())),
        case: text("case").or_else(|| Some("first-letter".into())),
        // A tenant's own page namespace has subpages, as Project does, so that the ACL
        // path can tell without reading the tenant's names.
        subpages: kind == Kind::Pages,
        talk: Some(talk),
        enabled_by: None,
        default_model_rules: Vec::new(),
        aliases: list("aliases"),
    };
    let talk_ns = Namespace {
        id: talk,
        canonical: format!("{canonical} talk"),
        name: None,
        kind: if kind == Kind::Pages {
            Kind::Pages
        } else {
            Kind::Reserved
        },
        content_models: if kind == Kind::Pages {
            vec!["triplespace-talk".into()]
        } else {
            vec![]
        },
        default_model: (kind == Kind::Pages).then(|| "triplespace-talk".into()),
        normalizer: None,
        case: Some("first-letter".into()),
        subpages: false,
        talk: None,
        enabled_by: None,
        default_model_rules: Vec::new(),
        aliases: list("aliases")
            .iter()
            .map(|a| format!("{a} talk"))
            .collect(),
    };
    Some(vec![subject, talk_ns])
}

/// An entity source's namespace and its talk namespace (05 §6.5): a `resolver` namespace
/// under the names the source's record gives it, its talk number reserved, as a tenant
/// `namespace` record of kind `resolver` would make them. Empty for a source that has no
/// numbered namespace yet.
#[must_use]
pub fn source_namespaces(
    source: &scatter_providers::EntitySource,
) -> Vec<scatter_titles::Namespace> {
    let Some(ns) = &source.namespace else {
        return Vec::new();
    };
    let Some(id) = ns.id else {
        return Vec::new();
    };
    own_namespace(
        id,
        &serde_json::json!({
            "canonical": ns.canonical,
            "aliases": ns.aliases,
            "namespace_kind": "resolver",
        }),
    )
    .unwrap_or_default()
}

/// The `view.registry` rows [`TenantNames`] reads, for a tenant (`$1`): its `site.name`,
/// the instance's default for it, its `namespace` records, and its entity sources, whose
/// namespaces are the tenant's too (05 §6.5).
pub const TENANT_NAMES_SQL: &str = "SELECT tenant, kind, code, config FROM view.registry
    WHERE (tenant = $1 AND ((kind = 'site' AND code = 'site.name') OR kind = 'namespace'
                            OR kind = 'entity-source'))
       OR (tenant = '' AND kind = 'template' AND code = 'site:site.name')";

impl TenantNames {
    /// From [`TENANT_NAMES_SQL`]'s rows; a tenant without a `site.name` is named by its
    /// slug, as the setting's default is.
    #[must_use]
    pub fn from_rows(slug: &str, rows: &[(String, String, String, serde_json::Value)]) -> Self {
        let mut own = None;
        let mut default = None;
        let mut overrides = std::collections::BTreeMap::new();
        let mut added = Vec::new();
        for (tenant, kind, code, config) in rows {
            match kind.as_str() {
                "site" => own = config["value"].as_str().map(str::to_string),
                "template" if tenant.is_empty() => {
                    default = config["record"]["value"].as_str().map(str::to_string);
                }
                "namespace" => {
                    let id = config["id"]
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .or_else(|| code.parse().ok());
                    let Some(id) = id else { continue };
                    if Namespaces::embedded().get(id).is_none() {
                        added.extend(own_namespace(id, config).unwrap_or_default());
                        continue;
                    }
                    let name = config["name"]
                        .as_str()
                        .filter(|n| !n.is_empty())
                        .map(str::to_string);
                    let aliases = config["aliases"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(serde_json::Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    overrides.insert(id, (name, aliases));
                }
                "entity-source" => {
                    if let Ok(source) = serde_json::from_value(config.clone()) {
                        added.extend(source_namespaces(&source));
                    }
                }
                _ => {}
            }
        }
        Self {
            site_name: own.or(default).or_else(|| Some(slug.to_string())),
            overrides,
            added,
        }
    }

    /// The tenant's namespace table: the registry with its own namespaces added, built
    /// once per set of names. A namespace rule 4 refuses (a number or name taken) is left
    /// out; the writer refuses it, so one here is from another version.
    #[must_use]
    pub fn namespaces(&self) -> std::sync::Arc<Namespaces> {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        static CACHE: OnceLock<Mutex<HashMap<Vec<scatter_titles::Namespace>, Arc<Namespaces>>>> =
            OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut map = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.entry(self.added.clone())
            .or_insert_with(|| {
                let mut table = Namespaces::embedded().clone();
                // A subject and its talk namespace go in together, or not at all.
                for pair in self.added.chunks(2) {
                    if let Ok(t) = table.with_tenant(pair.iter().cloned(), &[]) {
                        table = t;
                    }
                }
                Arc::new(table)
            })
            .clone()
    }

    /// [`Self::namespaces`] with each namespace under the name the tenant writes it by
    /// (10 §3.5; 0008 A61): Project under the site's name, or the name a `namespace`
    /// record fixes, with the aliases the tenant reads. A title an answer shows is
    /// prefixed from this table; one that is stored or matched as a key (a move's
    /// `ts-from-title`) is prefixed from [`Self::namespaces`], whose names a tenant
    /// cannot change.
    #[must_use]
    pub fn named(&self) -> std::sync::Arc<Namespaces> {
        let source = self.source();
        std::sync::Arc::new(
            self.namespaces()
                .with_names(source.namespaces.iter().map(|n| {
                    let local = (!n.name.is_empty()).then(|| n.name.clone());
                    (n.id, local, n.aliases.clone())
                })),
        )
    }

    /// The main page's title as the tenant writes it: `Home` under its name for the
    /// Project namespace, which the site generates until a page of that title exists.
    #[must_use]
    pub fn main_page(&self) -> String {
        let table = self.named();
        let name = table
            .get(scatter_titles::PROJECT)
            .map_or("Project", |n| n.name.as_deref().unwrap_or(&n.canonical));
        format!("{name}:Home")
    }

    /// Reads a tenant's names.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn load<C: PgClient>(db: &C, tenant: &str) -> Result<Self, String> {
        let rows = db
            .query(TENANT_NAMES_SQL, &[&tenant])
            .await
            .map_err(|e| sql(&e))?;
        let rows: Vec<_> = rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect();
        Ok(Self::from_rows(tenant, &rows))
    }

    /// The wikitext configuration source these names give.
    #[must_use]
    pub fn source(&self) -> ConfigSource {
        let table = self.namespaces();
        let namespaces = table
            .iter()
            .map(|n| {
                let mut ns = Namespace::new(n.id, &n.canonical);
                ns.case_sensitive = n.case.as_deref() == Some("case-sensitive");
                ns.subpages = n.subpages;
                if n.id == 6 {
                    ns = ns.alias("Image");
                }
                if n.id == 7 {
                    ns = ns.alias("Image talk");
                }
                let (fixed, aliases) = self.overrides.get(&n.id).cloned().unwrap_or_default();
                // Project and Project talk take the site's name unless a record fixes theirs;
                // a namespace the registry names (Interface, 0095 §1) takes that name.
                // Project talk follows a name fixed for Project where it has none of its
                // own, so a tenant that fixes `Project` has `Project talk` (0008 A61).
                let project = self
                    .overrides
                    .get(&scatter_titles::PROJECT)
                    .and_then(|(fixed, _)| fixed.clone())
                    .or_else(|| self.site_name.clone());
                let local = fixed.or_else(|| match n.id {
                    scatter_titles::PROJECT => project,
                    5 => project.map(|s| format!("{s} talk")),
                    _ => n.name.clone(),
                });
                if let Some(local) = local.filter(|l| *l != n.canonical) {
                    ns.name = local;
                    ns = ns.canonical(&n.canonical);
                }
                for a in aliases.iter().chain(&n.aliases) {
                    ns = ns.alias(a);
                }
                ns
            })
            .collect();
        ConfigSource {
            namespaces,
            // The site's links carry the marks of 19 §5.10, and the renderer's own classes
            // are the site's `ts-` ones (0115 §6).
            link_marks: true,
            class_prefix: "ts-".into(),
            ..ConfigSource::default()
        }
    }

    /// The configuration these names give, built once per set of names.
    #[must_use]
    pub fn config(&self) -> std::sync::Arc<Config> {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        static CACHE: OnceLock<Mutex<HashMap<TenantNames, Arc<Config>>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut map = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.entry(self.clone())
            .or_insert_with(|| Arc::new(Config::new(self.source())))
            .clone()
    }

    /// The aliases `meta=siteinfo&siprop=namespacealiases` lists: every name a namespace
    /// answers to beside its local and canonical names, as `(id, alias)`.
    #[must_use]
    pub fn aliases(&self) -> Vec<(i32, String)> {
        self.source()
            .namespaces
            .iter()
            .flat_map(|n| n.aliases.iter().map(move |a| (n.id, a.clone())))
            .collect()
    }
}

/// What a page record says, read once.
pub struct PageRecord {
    /// The operation; `None` when the content part is erased.
    pub op: Option<PageOp>,
    /// The text part, where the record carries one.
    pub text: Option<String>,
}

impl PageRecord {
    /// Reads a page record.
    pub fn read(record: &Record) -> Result<Self, String> {
        let op = match content(record)? {
            Some(v) => Some(PageOp::from_json(to_jsonb(&v))?),
            None => None,
        };
        let text = record
            .body()
            .part(TEXT_PART)
            .and_then(|p| p.value().ok().flatten())
            .and_then(|v| match v {
                Value::Text(t) => Some(t),
                _ => None,
            });
        Ok(Self { op, text })
    }
}

/// The time a page record shows: an adopted or imported revision's source time (0035 A13;
/// 0008 §9), else the append time.
#[must_use]
pub fn shown_time(header: &Header, op: &PageOp) -> u64 {
    op.source()
        .and_then(|s| crate::feed::parse_timestamp(&s.source_time))
        .unwrap_or(header.appended_at)
}

/// The `view` rows of document pages.
#[derive(Debug, Default, Clone, Copy)]
pub struct PageProjection;

impl<B: Backend<Cx = PgCx>> Projection<B> for PageProjection {
    fn name(&self) -> &'static str {
        "page"
    }

    fn step(&self) -> Step {
        Step::Sources
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == PAYLOAD_PAGE
    }

    /// Reads no other projection's rows (0013 A89): a page's rows come from its records, its own
    /// tables and the registry, record by record.
    fn repeats_in_block(&self, _earlier: &[&Record], _later: &Record) -> bool {
        true
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move { apply_record(cx, record).await })
    }

    /// The records in order; each run of consecutive revisions of one page as one
    /// (`apply_run`; 0013 A94). Pages are not applied together, nor out of order: a
    /// page's record reaches other pages' rows (the redirects that name its title).
    fn apply_many<'a>(
        &'a self,
        cx: &'a mut PgCx,
        records: &'a [Record],
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let cx: &PgCx = cx;
            let mut out = Applied::default();
            let mut from = 0;
            while from < records.len() {
                let key = &records[from].header().key;
                let to = from
                    + records[from..]
                        .iter()
                        .take_while(|r| key.is_some() && &r.header().key == key)
                        .count()
                        .max(1);
                let applied = if to - from > 1 {
                    apply_run(cx, &records[from..to]).await?
                } else {
                    apply_record(cx, &records[from]).await?
                };
                out.rows += applied.rows;
                out.fanout.extend(applied.fanout);
                from = to;
            }
            Ok(out)
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let info = partition_info(cx, partition).await?;
            let p = scatter_log_postgres::ids::partition_to_db(partition);
            for q in [
                "DELETE FROM view.page_link WHERE tenant = $1 AND NOT from_render",
                "DELETE FROM view.page_category WHERE tenant = $1 AND NOT from_render",
                "DELETE FROM view.redirect WHERE tenant = $1",
                "DELETE FROM view.page_text WHERE tenant = $1",
                // Reservations with the rest: their ACLs make them again, each where it
                // stands in the log. One left here would hold its title against the page
                // that had it before (03 §6.1; 0013 A131).
                "DELETE FROM view.page WHERE tenant = $1",
            ] {
                cx.execute(q, &[&info.tenant]).await.map_err(|e| sql(&e))?;
            }
            crate::revision_state::forget_partition(cx, &info.tenant, p).await?;
            Ok(())
        })
    }
}

/// Applies one record: the page's row, the revision's text, and what the latest text
/// makes (its redirect, links and categories).
#[allow(clippy::too_many_lines)]
async fn apply_record(cx: &PgCx, record: &Record) -> Result<Applied, String> {
    let h = record.header();
    let info = partition_info(cx, h.partition).await?;
    let page = PageRecord::read(record)?;
    let Some(op) = page.op else {
        return Ok(Applied::rows(0));
    };
    let page_id = h
        .page_id
        .and_then(|p| i64::try_from(p).ok())
        .ok_or("a page record carries its page ID")?;
    let offset = i64::try_from(h.offset).map_err(|e| e.to_string())?;
    let revid = h.revid.and_then(|r| i64::try_from(r).ok());
    let at = time_of(shown_time(h, &op));
    let tenant = info.tenant.as_str();
    // The report keys this record touches (0047 §4.3): its titles, and the link
    // targets and categories it drops or adds.
    let mut touched: BTreeSet<String> = BTreeSet::new();
    let len = page
        .text
        .as_ref()
        .map(|t| i32::try_from(t.len()).unwrap_or(i32::MAX));
    let mut rows = 0u64;

    // The title the latest text is read as, after this record.
    let (ns, title) = match &op {
        PageOp::Create {
            ns, title, model, ..
        } => {
            rows += cx
                .execute(
                    concat!(
                        "INSERT INTO view.page (tenant, page_id, ns, title, content_model, latest_offset,
                       latest_revid, len, latest_at, revisions, reserved, random)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 1, false, ",
                        crate::page_random_sql!(),
                        ")
                     ON CONFLICT (tenant, page_id) DO UPDATE SET
                       ns = EXCLUDED.ns, title = EXCLUDED.title, content_model = EXCLUDED.content_model,
                       latest_offset = EXCLUDED.latest_offset, latest_revid = EXCLUDED.latest_revid,
                       len = EXCLUDED.len, latest_at = EXCLUDED.latest_at, revisions = 1, reserved = false"
                    ),
                    &[&tenant, &page_id, ns, title, model, &offset, &revid, &len, &at],
                )
                .await
                .map_err(|e| sql(&e))?;
            (*ns, title.clone())
        }
        PageOp::Edit { model, .. } => {
            let n = cx
                .execute(
                    "UPDATE view.page SET latest_offset = $3, latest_revid = $4,
                       len = $5, latest_at = $6,
                       content_model = COALESCE($7, content_model), revisions = revisions + 1
                     WHERE tenant = $1 AND page_id = $2 AND (latest_offset IS NULL OR latest_offset < $3)",
                    &[&tenant, &page_id, &offset, &revid, &len, &at, model],
                )
                .await
                .map_err(|e| sql(&e))?;
            if n == 0 {
                return Ok(Applied::rows(0));
            }
            rows += n;
            current_title(cx, tenant, page_id).await?
        }
        PageOp::Move { ns, title, .. } => {
            let (old_ns, old_title) = current_title(cx, tenant, page_id).await?;
            touched.insert(crate::reports::title_key(old_ns, &old_title));
            let n = cx
                .execute(
                    "UPDATE view.page SET ns = $3, title = $4, latest_offset = $5, latest_revid = $6,
                       latest_at = $7, revisions = revisions + 1
                     WHERE tenant = $1 AND page_id = $2 AND (latest_offset IS NULL OR latest_offset < $5)",
                    &[&tenant, &page_id, ns, title, &offset, &revid, &at],
                )
                .await
                .map_err(|e| sql(&e))?;
            if n == 0 {
                return Ok(Applied::rows(0));
            }
            rows += n;
            // Redirects that named the page's old title no longer reach it.
            cx.execute(
                "UPDATE view.redirect SET target_page_id = NULL
                 WHERE tenant = $1 AND target_page_id = $2 AND NOT (target_ns = $3 AND target_title = $4)",
                &[&tenant, &page_id, ns, title],
            )
            .await
            .map_err(|e| sql(&e))?;
            // An item that links to the page names it by its title, which is another now.
            crate::own_pages::moved(
                cx,
                tenant,
                u64::try_from(page_id).map_err(|e| e.to_string())?,
                (old_ns, old_title),
                (h.partition, h.offset),
            )
            .await?;
            (*ns, title.clone())
        }
    };

    // The text after the revision: its own, or for a move that of the record its row names
    // (0006 A78), where that is hidden from nobody (0126 A69). A new record is not hidden.
    let id = page_id.to_string();
    let partition = scatter_log_postgres::ids::partition_to_db(h.partition);
    let text = if matches!(op, PageOp::Move { .. }) {
        if let Some(revid) = revid {
            rows += crate::revision_state::put_moved(cx, tenant, &id, partition, (revid, offset))
                .await?;
        }
        latest_text(cx, tenant, page_id).await?
    } else {
        if let Some(revid) = revid {
            let text = page.text.as_deref().map(str::as_bytes);
            rows += crate::revision_state::put_texts(
                cx,
                tenant,
                &id,
                partition,
                (&[revid], &[offset], &[text]),
            )
            .await?;
        }
        page.text
    };

    // A page that now holds a title resolves the redirects that name it.
    if matches!(op, PageOp::Create { .. } | PageOp::Move { .. }) {
        cx.execute(
            "UPDATE view.redirect SET target_page_id = $2
             WHERE tenant = $1 AND target_ns = $3 AND target_title = $4 AND interwiki IS NULL",
            &[&tenant, &page_id, &ns, &title],
        )
        .await
        .map_err(|e| sql(&e))?;
    }

    touched.insert(crate::reports::title_key(ns, &title));
    rows += index_text(
        cx,
        tenant,
        page_id,
        ns,
        &title,
        text.as_deref(),
        &mut touched,
    )
    .await?;
    crate::reports::queue(cx, tenant, h.partition, h.offset, &touched).await?;
    Ok(Applied::rows(usize::try_from(rows).unwrap_or(usize::MAX)))
}

/// Applies a run of consecutive revisions of one page as one (0013 A94): a `create` and
/// the `edit`s after it, or `edit`s alone. What the revisions leave one after another is
/// the page's row as the last leaves it (its length, the model of the last revision that
/// has one, the revisions counted), each revision's text under its revision ID, and the
/// redirect, links and categories of the last one's text; so the row is written once, the
/// texts in one statement, and the last text indexed once. The report keys queued are
/// the page's title and the links and categories that the run removes or leaves, at the
/// run's last offset: a link or category that came and went inside the run changes no
/// report.
///
/// Any other run (a `move`, an erased record, a `create` after the first record), and a
/// run whose first `edit` the page's row does not take (a record applied again), is
/// applied one record at a time.
#[allow(clippy::too_many_lines)]
async fn apply_run(cx: &PgCx, records: &[Record]) -> Result<Applied, String> {
    async fn one_at_a_time(cx: &PgCx, records: &[Record]) -> Result<Applied, String> {
        let mut out = Applied::default();
        for record in records {
            let a = apply_record(cx, record).await?;
            out.rows += a.rows;
            out.fanout.extend(a.fanout);
        }
        Ok(out)
    }
    let mut pages = Vec::with_capacity(records.len());
    for (i, record) in records.iter().enumerate() {
        let page = PageRecord::read(record)?;
        match &page.op {
            Some(PageOp::Create { .. }) if i == 0 => {}
            Some(PageOp::Edit { .. }) => {}
            _ => return one_at_a_time(cx, records).await,
        }
        pages.push(page);
    }
    let (Some(first), Some(last)) = (records.first(), records.last()) else {
        return Ok(Applied::default());
    };
    let info = partition_info(cx, first.header().partition).await?;
    let tenant = info.tenant.as_str();
    let page_id = first
        .header()
        .page_id
        .and_then(|p| i64::try_from(p).ok())
        .ok_or("a page record carries its page ID")?;
    if records
        .iter()
        .any(|r| r.header().page_id != first.header().page_id)
    {
        return one_at_a_time(cx, records).await;
    }
    let offset_of = |r: &Record| i64::try_from(r.header().offset).map_err(|e| e.to_string());
    let revid_of = |r: &Record| r.header().revid.and_then(|r| i64::try_from(r).ok());
    let len_of = |page: &PageRecord| {
        page.text
            .as_ref()
            .map(|t| i32::try_from(t.len()).unwrap_or(i32::MAX))
    };
    let mut rows = 0u64;

    // The `create`, as one record at a time; then the `edit`s as one update.
    let created = matches!(pages[0].op, Some(PageOp::Create { .. }));
    let mut title: Option<(i32, String)> = None;
    if let Some(PageOp::Create {
        ns,
        title: t,
        model,
        ..
    }) = &pages[0].op
    {
        let at = time_of(shown_time(
            first.header(),
            pages[0].op.as_ref().expect("a create"),
        ));
        rows += cx
            .execute(
                concat!(
                    "INSERT INTO view.page (tenant, page_id, ns, title, content_model, latest_offset,
                       latest_revid, len, latest_at, revisions, reserved, random)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 1, false, ",
                    crate::page_random_sql!(),
                    ")
                     ON CONFLICT (tenant, page_id) DO UPDATE SET
                       ns = EXCLUDED.ns, title = EXCLUDED.title, content_model = EXCLUDED.content_model,
                       latest_offset = EXCLUDED.latest_offset, latest_revid = EXCLUDED.latest_revid,
                       len = EXCLUDED.len, latest_at = EXCLUDED.latest_at, revisions = 1, reserved = false"
                ),
                &[
                    &tenant,
                    &page_id,
                    ns,
                    t,
                    model,
                    &offset_of(first)?,
                    &revid_of(first),
                    &len_of(&pages[0]),
                    &at,
                ],
            )
            .await
            .map_err(|e| sql(&e))?;
        title = Some((*ns, t.clone()));
    }
    let edits = usize::from(created)..records.len();
    if !edits.is_empty() {
        // What the `edit`s leave in turn: the last one's place, time and length, and the
        // model of the last that carries one.
        let len = len_of(&pages[records.len() - 1]);
        let model = pages[edits.clone()].iter().rev().find_map(|p| match &p.op {
            Some(PageOp::Edit { model, .. }) => model.clone(),
            _ => None,
        });
        let at = time_of(shown_time(
            last.header(),
            pages[records.len() - 1].op.as_ref().expect("an edit"),
        ));
        let n = cx
            .execute(
                "UPDATE view.page SET latest_offset = $3, latest_revid = $4,
                   len = $5, latest_at = $6,
                   content_model = COALESCE($7, content_model), revisions = revisions + $8
                 WHERE tenant = $1 AND page_id = $2 AND (latest_offset IS NULL OR latest_offset < $9)",
                &[
                    &tenant,
                    &page_id,
                    &offset_of(last)?,
                    &revid_of(last),
                    &len,
                    &at,
                    &model,
                    &i32::try_from(edits.len()).map_err(|e| e.to_string())?,
                    &offset_of(&records[edits.start])?,
                ],
            )
            .await
            .map_err(|e| sql(&e))?;
        if n == 0 {
            if created {
                // The `create` just set the row's offset below every `edit`'s.
                return Err(format!(
                    "page {page_id}'s row did not take the edits after its create"
                ));
            }
            // The row does not take the first `edit`: some of the run was applied before.
            // Nothing is written yet; the records go one at a time.
            return one_at_a_time(cx, records).await;
        }
        rows += n;
    }
    let (ns, title) = match title {
        Some(t) => t,
        None => current_title(cx, tenant, page_id).await?,
    };

    // Each revision's text, under its revision ID.
    let mut revids: Vec<i64> = Vec::new();
    let mut offsets: Vec<i64> = Vec::new();
    let mut texts: Vec<Option<&[u8]>> = Vec::new();
    for (record, page) in records.iter().zip(&pages) {
        if let Some(revid) = revid_of(record) {
            revids.push(revid);
            offsets.push(offset_of(record)?);
            texts.push(page.text.as_deref().map(str::as_bytes));
        }
    }
    if !revids.is_empty() {
        rows += crate::revision_state::put_texts(
            cx,
            tenant,
            &page_id.to_string(),
            scatter_log_postgres::ids::partition_to_db(first.header().partition),
            (&revids, &offsets, &texts),
        )
        .await?;
    }

    // A page that now holds a title resolves the redirects that name it.
    if created {
        cx.execute(
            "UPDATE view.redirect SET target_page_id = $2
             WHERE tenant = $1 AND target_ns = $3 AND target_title = $4 AND interwiki IS NULL",
            &[&tenant, &page_id, &ns, &title],
        )
        .await
        .map_err(|e| sql(&e))?;
    }

    // What the last revision's text makes.
    let mut touched: BTreeSet<String> = BTreeSet::new();
    touched.insert(crate::reports::title_key(ns, &title));
    let text = pages.last().and_then(|p| p.text.as_deref());
    rows += index_text(cx, tenant, page_id, ns, &title, text, &mut touched).await?;
    crate::reports::queue(
        cx,
        tenant,
        last.header().partition,
        last.header().offset,
        &touched,
    )
    .await?;
    Ok(Applied::rows(usize::try_from(rows).unwrap_or(usize::MAX)))
}

/// Takes the rows a page's records derived, once an erasure has taken the content of every
/// one of them (0006 A39; `crate::erasure::Gone::Page`): its row (a reservation, which is
/// moderation's, stays), its redirect, its search text, its links and categories, the
/// refresh job's included since they too were drawn from its text, and its stored texts;
/// redirects to it no longer resolve, as a rebuild would leave them with no page there.
/// Returns the keys of the reports that listed its title, the titles it linked and its
/// categories, which the erasure's `reports` handler recomputes in the same unit of work,
/// not a worker later (03 §9.6, §9.10; 0126 A7).
pub(crate) async fn clear(
    cx: &PgCx,
    tenant: &str,
    page_id: u64,
) -> Result<BTreeSet<String>, String> {
    let id = i64::try_from(page_id).map_err(|e| e.to_string())?;
    let reported = crate::reports::keys_of_page(cx, tenant, id).await?;
    for q in [
        "DELETE FROM view.page_link WHERE tenant = $1 AND from_page = $2",
        "DELETE FROM view.page_category WHERE tenant = $1 AND page_id = $2",
        "DELETE FROM view.redirect WHERE tenant = $1 AND page_id = $2",
        "UPDATE view.redirect SET target_page_id = NULL WHERE tenant = $1 AND target_page_id = $2",
        "DELETE FROM view.page_text WHERE tenant = $1 AND page_id = $2",
        "DELETE FROM view.page WHERE tenant = $1 AND page_id = $2 AND NOT reserved",
    ] {
        cx.execute(q, &[&tenant, &id]).await.map_err(|e| sql(&e))?;
    }
    crate::revision_state::forget_entity(cx, tenant, &page_id.to_string()).await?;
    Ok(reported)
}

async fn current_title(cx: &PgCx, tenant: &str, page_id: i64) -> Result<(i32, String), String> {
    let row = cx
        .query_one(
            "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &page_id],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok((row.get(0), row.get(1)))
}

/// The text the page shows anyone: its newest revision's that has one of its own or keeps an
/// earlier record's. `None` where that text is not held, erased or withheld by its source,
/// or is hidden, and not the text before it (0006 A78; 0126 A69).
/// It is asked for by the page and not by its newest record's ID, since that record may be
/// an upload's, which holds no text (0039 §2).
pub async fn latest_text<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: i64,
) -> Result<Option<String>, String> {
    let row = client
        .query_opt(
            concat!(
                "SELECT CASE WHEN ",
                crate::stored_text_hidden!("r"),
                " THEN NULL ELSE ",
                crate::stored_state!("r"),
                " END FROM view.entity_revision r WHERE r.tenant = $1 AND r.entity_id = $2
                 ORDER BY r.\"offset\" DESC LIMIT 1"
            ),
            &[&tenant, &page_id.to_string()],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.as_ref().and_then(stored_text))
}

/// What a hiding, or its end, made of the page that shows a record's text ([`hide_text`]).
#[derive(Debug)]
pub(crate) struct Reshown {
    /// The page.
    pub page_id: i64,
    /// Whether the page shows a text where it showed none, or the other way.
    pub turned: bool,
    /// The rows written.
    pub rows: u64,
    /// The report keys of what the page named and names (0047 §4.3).
    pub touched: BTreeSet<String>,
}

/// Derives the rows of a page from the text it shows, once an ACL on the record at
/// `offset` hid that text or showed it again (0126 §2, A69; 09 §6.3): where it is hidden,
/// those of a page whose text is not held. `None` where the page does not show the
/// record's text, or no page does: a later revision has its own, a thread's posts are read
/// from their records, and an entity's change set is no page's.
///
/// The page's row is locked first. An ACL is written under the lock of another partition
/// than the page's, so a page record may be applied at the same time: the one that comes
/// second sees what the first wrote, the text it brings or the text it finds hidden.
pub(crate) async fn hide_text(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    offset: u64,
) -> Result<Option<Reshown>, String> {
    let offset = i64::try_from(offset).map_err(|e| e.to_string())?;
    let Some(row) = cx
        .query_opt(
            "SELECT entity_id FROM view.entity_revision
              WHERE partition = $1 AND \"offset\" = $2 AND tenant = $3",
            &[
                &scatter_log_postgres::ids::partition_to_db(partition),
                &offset,
                &tenant,
            ],
        )
        .await
        .map_err(|e| sql(&e))?
    else {
        return Ok(None);
    };
    if partition_info(cx, partition).await?.name != "pages" {
        return Ok(None);
    }
    let page_id: i64 = row
        .get::<_, String>(0)
        .parse()
        .map_err(|e| format!("the page of a record: {e}"))?;
    let Some(page) = cx
        .query_opt(
            "SELECT ns, title, len IS NOT NULL FROM view.page
              WHERE tenant = $1 AND page_id = $2 FOR UPDATE",
            &[&tenant, &page_id],
        )
        .await
        .map_err(|e| sql(&e))?
    else {
        return Ok(None);
    };
    let shows = cx
        .query_one(
            "SELECT $3 IN (\"offset\", text_offset) IS TRUE FROM view.entity_revision
              WHERE tenant = $1 AND entity_id = $2 ORDER BY \"offset\" DESC LIMIT 1",
            &[&tenant, &page_id.to_string(), &offset],
        )
        .await
        .map_err(|e| sql(&e))?;
    if !shows.get::<_, bool>(0) {
        return Ok(None);
    }
    let (ns, title, showed): (i32, String, bool) = (page.get(0), page.get(1), page.get(2));
    let text = latest_text(cx, tenant, page_id).await?;
    let mut touched = BTreeSet::from([crate::reports::title_key(ns, &title)]);
    let mut rows = index_text(
        cx,
        tenant,
        page_id,
        ns,
        &title,
        text.as_deref(),
        &mut touched,
    )
    .await?;
    if text.is_none() {
        // What a render of the text added, the refresh job's class of rows, says it too.
        for q in [
            "DELETE FROM view.page_link WHERE tenant = $1 AND from_page = $2 AND from_render",
            "DELETE FROM view.page_category WHERE tenant = $1 AND page_id = $2 AND from_render",
        ] {
            cx.execute(q, &[&tenant, &page_id])
                .await
                .map_err(|e| sql(&e))?;
        }
    }
    let len = text
        .as_ref()
        .map(|t| i32::try_from(t.len()).unwrap_or(i32::MAX));
    rows += cx
        .execute(
            "UPDATE view.page SET len = $3 WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &page_id, &len],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(Some(Reshown {
        page_id,
        turned: showed != text.is_some(),
        rows,
        touched,
    }))
}

/// The text in a row's first column, a stored state read as a page's.
fn stored_text(row: &tokio_postgres::Row) -> Option<String> {
    row.get::<_, Option<Vec<u8>>>(0)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// The offset of the record that holds the text the page shows, or held it: that of its
/// newest revision, or the one a move names (0006 A78).
pub(crate) async fn latest_text_offset(
    cx: &PgCx,
    tenant: &str,
    page_id: u64,
) -> Result<Option<i64>, String> {
    let row = cx
        .query_opt(
            "SELECT COALESCE(text_offset, \"offset\") FROM view.entity_revision
             WHERE tenant = $1 AND entity_id = $2 ORDER BY \"offset\" DESC LIMIT 1",
            &[&tenant, &page_id.to_string()],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.map(|r| r.get(0)))
}

/// At most how many Interface pages a tenant's overrides take, and the longest text one may
/// have (0095 §5): sensible bounds on what every page's `meta=siteinfo` carries.
pub const INTERFACE_MAX_PAGES: i64 = 1000;
/// The longest Interface page text, in characters, that is taken as an override.
pub const INTERFACE_MAX_CHARS: usize = 2000;

/// A tenant's Interface pages (0095 §2, §5) that anyone may read, as `(title, text)` by
/// title, the title without its namespace: the overrides of interface messages and the
/// names of IDs. A page under a read restriction (its own, its namespace's or the `pages`
/// graph's), one whose text is hidden (0126 A68), a redirect, or one longer than
/// [`INTERFACE_MAX_CHARS`] is left out. Whether the tenant itself is private is not asked
/// here: `meta=siteinfo` and `meta=allmessages` give outsiders of a private tenant none of
/// this.
///
/// # Errors
///
/// The database's.
pub async fn interface_pages<C: crate::common::Partitions>(
    client: &C,
    tenant: &str,
) -> Result<Vec<(String, String)>, String> {
    let rows = client
        .query(
            concat!(
                "SELECT p.page_id, p.title, t.state FROM view.page p
                 JOIN LATERAL (SELECT ",
                crate::stored_state!("r"),
                " AS state, ",
                crate::stored_text_hidden!("r"),
                " AS text_hidden FROM view.entity_revision r
                               WHERE r.tenant = p.tenant AND r.entity_id = p.page_id::text
                               ORDER BY r.\"offset\" DESC LIMIT 1) t
                   ON t.state IS NOT NULL AND NOT t.text_hidden
                 WHERE p.tenant = $1 AND p.ns = $2 AND NOT p.deleted AND NOT p.is_redirect
                   AND p.latest_offset IS NOT NULL
                 ORDER BY p.title LIMIT $3"
            ),
            &[&tenant, &scatter_titles::INTERFACE, &INTERFACE_MAX_PAGES],
        )
        .await
        .map_err(|e| sql(&e))?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let hidden = crate::acl_read::hidden(
        client,
        tenant,
        &crate::acl_read::public(),
        scatter_actors::Timestamp(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
        ),
    )
    .await?;
    Ok(rows
        .iter()
        .filter(|r| {
            let id: i64 = r.get(0);
            !hidden.all_pages
                && !hidden.namespaces.contains(&scatter_titles::INTERFACE)
                && !hidden.pages.contains(&id.cast_unsigned())
        })
        .map(|r| {
            (
                r.get::<_, String>(1),
                String::from_utf8_lossy(&r.get::<_, Vec<u8>>(2)).into_owned(),
            )
        })
        .filter(|(_, text)| text.chars().count() <= INTERFACE_MAX_CHARS)
        .collect())
}

/// Whether a page among `subjects` is an interface message of `tenant`'s (0095 §2), or was
/// one before it was moved out of the namespace: what answers from before the move say is
/// said by the texts the page has had, wherever it is now (0126 A80). The answers that say
/// a message carry no tag of its page, so what takes it from its readers, or gives it back,
/// tells the wiki, and the wikis that share it ([`crate::purges::message`]; 0126 A76).
///
/// # Errors
///
/// The database's.
pub(crate) async fn any_message(
    cx: &PgCx,
    tenant: &str,
    subjects: &[Subject],
) -> Result<bool, String> {
    let pages: Vec<i64> = subjects
        .iter()
        .filter_map(|s| match s {
            Subject::Page(id) => i64::try_from(*id).ok(),
            _ => None,
        })
        .collect();
    if pages.is_empty() {
        return Ok(false);
    }
    let now = cx
        .query_opt(
            "SELECT 1 FROM view.page WHERE tenant = $1 AND page_id = ANY($2) AND ns = $3 LIMIT 1",
            &[&tenant, &pages, &scatter_titles::INTERFACE],
        )
        .await
        .map_err(|e| sql(&e))?;
    if now.is_some() {
        return Ok(true);
    }
    left_the_interface(cx, tenant, &pages).await
}

/// Whether one of `pages` has had a title in the Interface namespace that a move took from
/// it. Few pages have been moved, so what is read is the page's first record and its moves,
/// which alone give it a title, and they are found without its other revisions. They are
/// read from the log, since the change lists may be behind. Where the log has lost one, as
/// it has once the page is erased whole, the event of a move says the title it left, until
/// the erasure rewrites its row.
async fn left_the_interface(cx: &PgCx, tenant: &str, pages: &[i64]) -> Result<bool, String> {
    let ids: Vec<String> = pages.iter().map(i64::to_string).collect();
    let titled = cx
        .query(
            "WITH moves AS (
                 SELECT entity_id, partition, \"offset\" FROM view.entity_revision
                 WHERE tenant = $1 AND entity_id = ANY($2) AND text_offset IS NOT NULL)
             SELECT partition, \"offset\" FROM moves
             UNION ALL
             SELECT f.partition, f.\"offset\" FROM (SELECT DISTINCT entity_id FROM moves) m
             CROSS JOIN LATERAL (
                 SELECT r.partition, r.\"offset\" FROM view.entity_revision r
                 WHERE r.tenant = $1 AND r.entity_id = m.entity_id
                 ORDER BY r.\"offset\" LIMIT 1) f",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| sql(&e))?;
    let mut lost = false;
    for r in &titled {
        let partition = scatter_log_postgres::ids::partition_from_db(r.get(0));
        let offset = u64::try_from(r.get::<_, i64>(1)).map_err(|e| e.to_string())?;
        let slot = scatter_log_postgres::log::read(cx, partition, offset)
            .await
            .map_err(|e| e.to_string())?;
        let op = match slot.record() {
            Some(record) => PageRecord::read(record)?.op,
            None => None,
        };
        match op {
            Some(PageOp::Create { ns, .. } | PageOp::Move { ns, .. }) => {
                if ns == scatter_titles::INTERFACE {
                    return Ok(true);
                }
            }
            Some(PageOp::Edit { .. }) => {}
            None => lost = true,
        }
    }
    if !lost {
        return Ok(false);
    }
    cx.query_opt(
        "SELECT 1 FROM view.activity
         WHERE tenant = $1 AND target_kind = $2 AND target_id = ANY($3) AND log_type = 'move'
           AND (params->>'ts-from-ns')::int = $4 LIMIT 1",
        &[
            &tenant,
            &crate::common::target_kind::PAGE,
            &ids,
            &scatter_titles::INTERFACE,
        ],
    )
    .await
    .map(|r| r.is_some())
    .map_err(|e| sql(&e))
}

/// The user names a page record's text mentions that the page's text before it did not
/// (16 §5.2): links to a user page itself, as [`crate::threads::mentions`] reads them, in
/// a page whose model is wikitext or Markdown. The text before it is the newest that is
/// held, so that a rebuild after an erasure does not tell anyone twice (0006 A78). Empty for a record with no text, for a
/// revision adopted or imported from elsewhere, which addresses nobody as an imported
/// post does, and for a page of any other model.
pub async fn mentioned(
    cx: &PgCx,
    tenant: &str,
    record: &Record,
) -> Result<Vec<scatter_actors::UserName>, String> {
    let h = record.header();
    let (Some(page_id), Ok(rec)) = (h.page_id, PageRecord::read(record)) else {
        return Ok(Vec::new());
    };
    let (Some(op), Some(text)) = (rec.op, rec.text) else {
        return Ok(Vec::new());
    };
    if op.source().is_some() {
        return Ok(Vec::new());
    }
    let id = i64::try_from(page_id).unwrap_or(i64::MAX);
    let Some(row) = cx
        .conn()
        .query_opt(
            "SELECT ns, title, content_model FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?
    else {
        return Ok(Vec::new());
    };
    let media = match row.get::<_, String>(2).as_str() {
        "wikitext" => scatter_threads::WIKITEXT,
        "markdown" => scatter_threads::MARKDOWN,
        _ => return Ok(Vec::new()),
    };
    let before: Option<String> = cx
        .conn()
        .query_opt(
            concat!(
                "SELECT ",
                crate::stored_state!("r"),
                " FROM view.entity_revision r
                 WHERE r.tenant = $1 AND r.entity_id = $2 AND r.\"offset\" < $3
                   AND ",
                crate::stored_state!("r"),
                " IS NOT NULL
                 ORDER BY r.\"offset\" DESC LIMIT 1"
            ),
            &[
                &tenant,
                &id.to_string(),
                &i64::try_from(h.offset).unwrap_or(i64::MAX),
            ],
        )
        .await
        .map_err(|e| sql(&e))?
        .as_ref()
        .and_then(stored_text);
    let names = TenantNames::load(cx.conn(), tenant).await?;
    let config = names.config();
    let page = scatter_wikitext::Title::new(row.get(0), &row.get::<_, String>(1));
    let had = before
        .map(|t| crate::threads::mentions(&t, media, &config, &page))
        .unwrap_or_default();
    Ok(crate::threads::mentions(&text, media, &config, &page)
        .into_iter()
        .filter(|m| !had.contains(m))
        .collect())
}

/// The text of a page after a revision, as anyone may read it: nothing where the
/// revision's text is hidden (the content bit of `view.activity.visibility`; 0023 §5),
/// though the text stays stored. A move's text is that of the record it names, and is
/// hidden or gone where that record's is (0006 A78).
pub async fn text_at<C: PgClient>(
    client: &C,
    tenant: &str,
    revid: u64,
) -> Result<Option<(String, String)>, String> {
    let row = client
        .query_opt(
            concat!(
                "SELECT ",
                crate::stored_state!("r"),
                ", r.entity_id FROM view.entity_revision r
                 WHERE r.tenant = $1 AND r.revid = $2 AND NOT ",
                crate::stored_text_hidden!("r")
            ),
            &[&tenant, &i64::try_from(revid).unwrap_or(i64::MAX)],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.and_then(|r| stored_text(&r).map(|text| (r.get(1), text))))
}

/// The text of a page after a revision as it is stored, hidden or not, with the page's ID:
/// for the answer to a reader the hiding leaves it to, and to no other
/// ([`crate::acl_read::Viewer::left_parts`]; 0126 A63). At a move it is the text of the
/// record the move names, whose hiding is asked (0006 A78); `None` where that is erased.
pub async fn stored_text_at<C: PgClient>(
    client: &C,
    tenant: &str,
    revid: u64,
) -> Result<Option<(String, String)>, String> {
    let row = client
        .query_opt(
            concat!(
                "SELECT ",
                crate::stored_state!("r"),
                ", r.entity_id FROM view.entity_revision r
                 WHERE r.tenant = $1 AND r.revid = $2"
            ),
            &[&tenant, &i64::try_from(revid).unwrap_or(i64::MAX)],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.and_then(|r| stored_text(&r).map(|text| (r.get(1), text))))
}

/// The most bytes of a page's text whose words are indexed for search (03 §11.6): a
/// `tsvector` holds at most a megabyte, and a text of this length stays under it
/// whatever its words. What a longer page says after this point is not found by its
/// words; its title and the rest are.
pub const SEARCHABLE_BYTES: usize = 256 * 1024;

/// The part of a text whose words are indexed: the whole of it up to
/// [`SEARCHABLE_BYTES`], cut at a character.
#[must_use]
pub fn searchable(text: &str) -> &str {
    if text.len() <= SEARCHABLE_BYTES {
        return text;
    }
    let mut end = SEARCHABLE_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Writes a page's row of `view.page_text` (0014 §8; 03 §11.6): the
/// words of its title, without the namespace, and of its latest text.
const INDEX_WORDS_SQL: &str = "INSERT INTO view.page_text (tenant, page_id, tsv)
     VALUES ($1, $2, setweight(to_tsvector('simple', $3), 'A') || setweight(to_tsvector('simple', $4), 'D'))
     ON CONFLICT (tenant, page_id) DO UPDATE SET tsv = EXCLUDED.tsv";

/// Rewrites the rows the page's latest text makes: its words for search, its redirect,
/// links and categories, adding to `touched` the report keys of every title link and
/// category it removes or writes (0047 §4.3). A page whose latest text is not held, erased
/// or withheld by its source, or is hidden, is found by the words of its title and has none
/// of the rest: what an earlier text made is not what the page says (0006 A78; 0126 A69).
async fn index_text(
    cx: &PgCx,
    tenant: &str,
    page_id: i64,
    ns: i32,
    title: &str,
    text: Option<&str>,
    touched: &mut BTreeSet<String>,
) -> Result<u64, String> {
    let text = text.unwrap_or_default();
    let config = TenantNames::load(cx.conn(), tenant).await?.config();
    let page = Title::new(ns, title);
    let ex = scatter_wikitext::extract(text, &config, &page);
    let namespaces = Namespaces::embedded();
    let mut rows = 0u64;

    rows += cx
        .execute(
            INDEX_WORDS_SQL,
            &[&tenant, &page_id, &page.text, &searchable(text)],
        )
        .await
        .map_err(|e| sql(&e))?;
    // A title that no index can hold is no page's: the text names nothing by it (03 §4.3).
    let named = |t: &&Title| indexable(&[&t.text]);
    let redirect = ex.redirect.as_ref().filter(named);
    cx.execute(
        "UPDATE view.page SET is_redirect = $3 WHERE tenant = $1 AND page_id = $2",
        &[&tenant, &page_id, &redirect.is_some()],
    )
    .await
    .map_err(|e| sql(&e))?;
    match redirect {
        Some(t) => {
            let target_ns = t.interwiki.is_none().then_some(t.namespace);
            rows += cx
                .execute(
                    "INSERT INTO view.redirect (tenant, page_id, target_ns, target_title, fragment, interwiki, target_page_id)
                     VALUES ($1, $2, $3, $4, $5, $6,
                       (SELECT page_id FROM view.page p WHERE p.tenant = $1 AND p.ns = $3 AND p.title = $4 AND NOT p.deleted))
                     ON CONFLICT (tenant, page_id) DO UPDATE SET target_ns = EXCLUDED.target_ns,
                       target_title = EXCLUDED.target_title, fragment = EXCLUDED.fragment,
                       interwiki = EXCLUDED.interwiki, target_page_id = EXCLUDED.target_page_id",
                    &[&tenant, &page_id, &target_ns, &t.text, &t.fragment, &t.interwiki],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
        None => {
            cx.execute(
                "DELETE FROM view.redirect WHERE tenant = $1 AND page_id = $2",
                &[&tenant, &page_id],
            )
            .await
            .map_err(|e| sql(&e))?;
        }
    }

    let mut links: BTreeSet<(i16, String)> = BTreeSet::new();
    let targets = ex
        .links
        .iter()
        .map(|l| &l.target)
        .chain(redirect)
        .filter(named);
    for t in targets {
        if t.interwiki.is_some() || t.text.is_empty() {
            continue;
        }
        let entity = namespaces
            .get(t.namespace)
            .and_then(|n| n.entity_id(&t.text));
        if let Some(id) = entity {
            links.insert((crate::common::target_kind::ENTITY, id));
        } else {
            links.insert((TARGET_TITLE, format!("{}:{}", t.namespace, t.text)));
        }
    }
    for r in cx
        .query(
            "DELETE FROM view.page_link WHERE tenant = $1 AND from_page = $2 AND NOT from_render
             RETURNING target_kind, target_id",
            &[&tenant, &page_id],
        )
        .await
        .map_err(|e| sql(&e))?
    {
        if r.get::<_, i16>(0) == TARGET_TITLE {
            touched.insert(format!("title:{}", r.get::<_, String>(1)));
        }
    }
    for (kind, id) in &links {
        if *kind == TARGET_TITLE {
            touched.insert(format!("title:{id}"));
        }
        rows += cx
            .execute(
                "INSERT INTO view.page_link (tenant, from_page, target_kind, target_id, from_render)
                 VALUES ($1, $2, $3, $4, false) ON CONFLICT DO NOTHING",
                &[&tenant, &page_id, kind, id],
            )
            .await
            .map_err(|e| sql(&e))?;
    }

    rows += index_categories(cx, tenant, page_id, title, &ex.categories, touched).await?;
    Ok(rows)
}

/// Rewrites a page's own category rows, adding to `touched` the report key of every
/// category it leaves or joins (0047 §4.3).
async fn index_categories(
    cx: &PgCx,
    tenant: &str,
    page_id: i64,
    title: &str,
    categories: &[scatter_wikitext::Category],
    touched: &mut BTreeSet<String>,
) -> Result<u64, String> {
    let mut rows = 0u64;
    for r in cx
        .query(
            "DELETE FROM view.page_category WHERE tenant = $1 AND page_id = $2 AND NOT from_render
             RETURNING category",
            &[&tenant, &page_id],
        )
        .await
        .map_err(|e| sql(&e))?
    {
        touched.insert(crate::reports::category_key(&r.get::<_, String>(0)));
    }
    let mut seen = BTreeSet::new();
    for c in categories {
        if !indexable(&[&c.name]) || !seen.insert(c.name.clone()) {
            continue;
        }
        touched.insert(crate::reports::category_key(&c.name));
        // A long key sorts by the start of it, which the index can hold (03 §4.3).
        let sortkey = c.sort_key.as_deref().unwrap_or(title);
        let sortkey = &sortkey[..sortkey.floor_char_boundary(MAX_KEY - c.name.len())];
        rows += cx
            .execute(
                "INSERT INTO view.page_category (tenant, page_id, category, sortkey, from_render)
                 VALUES ($1, $2, $3, $4, false) ON CONFLICT DO NOTHING",
                &[&tenant, &page_id, &c.name, &sortkey],
            )
            .await
            .map_err(|e| sql(&e))?;
    }
    Ok(rows)
}

// What other modules change of `view.page` and `view.page_link`. This module owns both
// (22 §1.2 rule 13; 0129 §1), so the moderation, thread, file and generation code call
// these and write neither table themselves.

/// Where a page's newest revision is: its offset, its revision ID and its time.
pub(crate) type Latest = (i64, i64, std::time::SystemTime);

/// Marks a page deleted or not, for the moderation projection (09 §4).
///
/// # Errors
///
/// The database's.
pub(crate) async fn set_deleted(
    cx: &PgCx,
    tenant: &str,
    page: i64,
    deleted: bool,
) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.page SET deleted = $3 WHERE tenant = $1 AND page_id = $2",
        &[&tenant, &page, &deleted],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Marks a page deleted or not, and says whether that changed it.
///
/// # Errors
///
/// The database's.
pub(crate) async fn change_deleted(
    cx: &PgCx,
    tenant: &str,
    page: i64,
    deleted: bool,
) -> Result<bool, String> {
    cx.query_opt(
        "UPDATE view.page SET deleted = $3
          WHERE tenant = $1 AND page_id = $2 AND deleted IS DISTINCT FROM $3
         RETURNING page_id",
        &[&tenant, &page, &deleted],
    )
    .await
    .map(|r| r.is_some())
    .map_err(|e| sql(&e))
}

/// Holds a reserved title (09 §4.8) with a row no revision has filled. A row that exists
/// already, the page itself once created, is left alone.
///
/// # Errors
///
/// The database's.
pub(crate) async fn reserve(
    cx: &PgCx,
    tenant: &str,
    page: i64,
    ns: i32,
    title: &str,
) -> Result<u64, String> {
    cx.execute(
        concat!(
            "INSERT INTO view.page (tenant, page_id, ns, title, content_model, reserved, random)
             VALUES ($1, $2, $3, $4, '', true, ",
            crate::page_random_sql!(),
            ")
             ON CONFLICT DO NOTHING"
        ),
        &[&tenant, &page, &ns, &title],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Frees a reserved title that no revision has filled.
///
/// # Errors
///
/// The database's.
pub(crate) async fn unreserve(cx: &PgCx, tenant: &str, page: i64) -> Result<u64, String> {
    cx.execute(
        "DELETE FROM view.page
         WHERE tenant = $1 AND page_id = $2 AND reserved AND latest_offset IS NULL",
        &[&tenant, &page],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Bumps the generation of a tenant's pages: the statement behind
/// [`crate::generation::bump`].
///
/// # Errors
///
/// The database's.
pub(crate) async fn bump_generation(cx: &PgCx, tenant: &str, pages: &[i64]) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.page SET generation = generation + 1
          WHERE tenant = $1 AND page_id = ANY($2)",
        &[&tenant, &pages],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Moves a page's newest revision forward to a record that is not a text revision, an
/// upload or a thread's record, and counts `revisions` more. A record behind the newest
/// changes nothing.
///
/// # Errors
///
/// The database's.
pub(crate) async fn advance(
    cx: &PgCx,
    tenant: &str,
    page: i64,
    latest: (i64, Option<i64>, std::time::SystemTime),
    revisions: i32,
) -> Result<u64, String> {
    let (offset, revid, at) = latest;
    cx.execute(
        "UPDATE view.page SET latest_offset = $3, latest_revid = $4, latest_at = $5,
                revisions = revisions + $6
          WHERE tenant = $1 AND page_id = $2 AND (latest_offset IS NULL OR latest_offset < $3)",
        &[&tenant, &page, &offset, &revid, &at, &revisions],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Moves forward the newest revision of every talk page a thread is attached to (14 §1.3).
///
/// # Errors
///
/// The database's.
pub(crate) async fn advance_talk_of(
    cx: &PgCx,
    tenant: &str,
    thread: i64,
    latest: Latest,
) -> Result<u64, String> {
    let (offset, revid, at) = latest;
    cx.execute(
        "UPDATE view.page p SET latest_revid = $3, latest_at = $4, latest_offset = $5
         FROM view.thread_attachment a
         WHERE a.tenant = $1 AND a.thread_id = $2 AND p.tenant = a.tenant
           AND p.page_id = a.talk_page_id AND p.content_model = 'triplespace-talk'
           AND (p.latest_offset IS NULL OR p.latest_offset < $5)",
        &[&tenant, &thread, &revid, &at, &offset],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Sets a talk page's newest revision to the newest of the threads left on it, when one
/// of them went.
///
/// # Errors
///
/// The database's.
pub(crate) async fn set_talk_latest(
    cx: &PgCx,
    tenant: &str,
    talk: i64,
    latest: Latest,
) -> Result<u64, String> {
    let (offset, revid, at) = latest;
    cx.execute(
        "UPDATE view.page SET latest_offset = $3, latest_revid = $4, latest_at = $5
         WHERE tenant = $1 AND page_id = $2 AND content_model = 'triplespace-talk'",
        &[&tenant, &talk, &offset, &revid, &at],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Deletes a talk page's row when its last thread went, or the page it is about, unless its
/// title is reserved, and says how many it deleted; a redirect to it no longer resolves.
///
/// # Errors
///
/// The database's.
pub(crate) async fn drop_talk(cx: &PgCx, tenant: &str, talk: i64) -> Result<u64, String> {
    let dropped = cx
        .execute(
            "DELETE FROM view.page WHERE tenant = $1 AND page_id = $2
               AND content_model = 'triplespace-talk' AND NOT reserved",
            &[&tenant, &talk],
        )
        .await
        .map_err(|e| sql(&e))?;
    if dropped > 0 {
        cx.execute(
            "UPDATE view.redirect SET target_page_id = NULL
              WHERE tenant = $1 AND target_page_id = $2",
            &[&tenant, &talk],
        )
        .await
        .map_err(|e| sql(&e))?;
    }
    Ok(dropped)
}

/// Writes a thread's page, or writes it again when its record is applied again.
///
/// # Errors
///
/// The database's.
pub(crate) async fn put_thread(
    cx: &PgCx,
    tenant: &str,
    thread: i64,
    named: (i32, &str),
    latest: Latest,
) -> Result<u64, String> {
    let ((ns, title), (offset, revid, at)) = (named, latest);
    cx.execute(
        concat!(
            "INSERT INTO view.page (tenant, page_id, ns, title, content_model, latest_offset,
               latest_revid, latest_at, revisions, reserved, random)
             VALUES ($1, $2, $3, $4, 'triplespace-thread', $5, $6, $7, 1, false, ",
            crate::page_random_sql!(),
            ")
             ON CONFLICT (tenant, page_id) DO UPDATE SET ns = EXCLUDED.ns, title = EXCLUDED.title,
               content_model = EXCLUDED.content_model, latest_offset = EXCLUDED.latest_offset,
               latest_revid = EXCLUDED.latest_revid, latest_at = EXCLUDED.latest_at,
               revisions = 1, reserved = false"
        ),
        &[&tenant, &thread, &ns, &title, &offset, &revid, &at],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Writes a talk page's row when its first thread is attached; one that exists is left.
/// `latest` is `None` where no thread there is known yet.
///
/// # Errors
///
/// The database's.
pub(crate) async fn put_talk(
    cx: &PgCx,
    tenant: &str,
    talk: i64,
    named: (i32, &str),
    latest: Option<Latest>,
) -> Result<u64, String> {
    let (ns, title) = named;
    let (offset, revid, at) = latest.map_or((None, None, None), |(offset, revid, at)| {
        (Some(offset), Some(revid), Some(at))
    });
    cx.execute(
        "INSERT INTO view.page (tenant, page_id, ns, title, content_model, latest_offset,
           latest_revid, latest_at, revisions, reserved)
         VALUES ($1, $2, $3, $4, 'triplespace-talk', $5, $6, $7, 0, false)
         ON CONFLICT DO NOTHING",
        &[&tenant, &talk, &ns, &title, &offset, &revid, &at],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Sets a page's title, for a thread whose record names a new one.
///
/// # Errors
///
/// The database's.
pub(crate) async fn retitle(
    cx: &PgCx,
    tenant: &str,
    page: i64,
    title: &str,
) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.page SET title = $3 WHERE tenant = $1 AND page_id = $2",
        &[&tenant, &page, &title],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Writes a link a page's text makes, as opposed to one its rendering does.
///
/// # Errors
///
/// The database's.
pub(crate) async fn link(
    cx: &PgCx,
    tenant: &str,
    from: i64,
    kind: i16,
    target: &str,
) -> Result<u64, String> {
    cx.execute(
        "INSERT INTO view.page_link (tenant, from_page, target_kind, target_id, from_render)
         VALUES ($1, $2, $3, $4, false) ON CONFLICT DO NOTHING",
        &[&tenant, &from, &kind, &target],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Deletes the links a page's text made, and returns the kind and target of each.
///
/// # Errors
///
/// The database's.
pub(crate) async fn unlink(
    cx: &PgCx,
    tenant: &str,
    from: i64,
) -> Result<Vec<(i16, String)>, String> {
    Ok(cx
        .query(
            "DELETE FROM view.page_link WHERE tenant = $1 AND from_page = $2 AND NOT from_render
             RETURNING target_kind, target_id",
            &[&tenant, &from],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// Deletes the links every thread of a tenant made, for a reset of the thread projection.
///
/// # Errors
///
/// The database's.
pub(crate) async fn unlink_threads(cx: &PgCx, tenant: &str) -> Result<u64, String> {
    cx.execute(
        "DELETE FROM view.page_link l USING view.thread t
         WHERE l.tenant = $1 AND t.tenant = $1 AND l.from_page = t.page_id
           AND NOT l.from_render",
        &[&tenant],
    )
    .await
    .map_err(|e| sql(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 10 §3.5; 0008 A61, A62: a title is written under the tenant's name for its
    // namespace, Project talk follows Project's name, and `Project` is always read.
    #[test]
    fn titles_are_written_under_the_tenants_names() {
        use serde_json::json;
        let written = |names: &TenantNames, ns: i32| {
            let table = names.named();
            let n = table.get(ns).unwrap();
            n.name.clone().unwrap_or_else(|| n.canonical.clone())
        };
        let site = TenantNames::from_rows("librarybase", &[]);
        assert_eq!(written(&site, 4), "librarybase");
        assert_eq!(written(&site, 5), "librarybase talk");
        assert_eq!(written(&site, 2), "User");
        assert_eq!(site.main_page(), "librarybase:Home");
        assert_eq!(site.named().by_any_name("project").map(|n| n.id), Some(4));
        // The stored form's table is the registry's, whatever the tenant's names.
        assert_eq!(site.namespaces().get(4).unwrap().name, None);
        let fixed = TenantNames::from_rows(
            "librarybase",
            &[(
                "librarybase".to_string(),
                "namespace".to_string(),
                "4".to_string(),
                json!({"kind": "namespace", "id": 4, "name": "Project", "aliases": ["Librarybase"]}),
            )],
        );
        assert_eq!(written(&fixed, 4), "Project");
        assert_eq!(written(&fixed, 5), "Project talk");
        assert_eq!(fixed.main_page(), "Project:Home");
        assert_eq!(
            fixed.named().by_any_name("librarybase").map(|n| n.id),
            Some(4)
        );
        // A name fixed for the talk namespace itself stands.
        let both = TenantNames::from_rows(
            "lb",
            &[
                (
                    "lb".to_string(),
                    "namespace".to_string(),
                    "4".to_string(),
                    json!({"kind": "namespace", "id": 4, "name": "Bibliothek"}),
                ),
                (
                    "lb".to_string(),
                    "namespace".to_string(),
                    "5".to_string(),
                    json!({"kind": "namespace", "id": 5, "name": "Bibliothek Diskussion"}),
                ),
            ],
        );
        assert_eq!(written(&both, 5), "Bibliothek Diskussion");
        assert_eq!(both.main_page(), "Bibliothek:Home");
    }

    #[test]
    fn a_tenant_names_its_namespaces() {
        use serde_json::json;
        let row = |tenant: &str, kind: &str, code: &str, config: serde_json::Value| {
            (
                tenant.to_string(),
                kind.to_string(),
                code.to_string(),
                config,
            )
        };
        // No record: the slug names Project and Project talk.
        let names = TenantNames::from_rows("librarybase", &[]);
        let c = names.config();
        assert_eq!(
            c.namespace_by_name("Librarybase talk").map(|n| n.id),
            Some(5)
        );
        assert_eq!(c.namespace_by_name("project").map(|n| n.id), Some(4));
        // The instance default, then the tenant's own name.
        let names = TenantNames::from_rows(
            "lb",
            &[row(
                "",
                "template",
                "site:site.name",
                json!({"kind": "template", "record": {"value": "Default"}}),
            )],
        );
        assert_eq!(names.site_name.as_deref(), Some("Default"));
        let names = TenantNames::from_rows(
            "lb",
            &[
                row(
                    "",
                    "template",
                    "site:site.name",
                    json!({"record": {"value": "Default"}}),
                ),
                row(
                    "lb",
                    "site",
                    "site.name",
                    json!({"kind": "site", "value": "Librarybase"}),
                ),
                row(
                    "lb",
                    "namespace",
                    "4",
                    json!({"kind": "namespace", "id": 4, "aliases": ["LB"]}),
                ),
                row(
                    "lb",
                    "namespace",
                    "2",
                    json!({"kind": "namespace", "id": 2, "name": "Person", "aliases": ["U"]}),
                ),
            ],
        );
        let c = names.config();
        assert_eq!(c.namespace_by_name("LB").map(|n| n.id), Some(4));
        assert_eq!(c.namespace_by_name("Librarybase").map(|n| n.id), Some(4));
        assert_eq!(c.namespace_by_name("person").map(|n| n.id), Some(2));
        assert_eq!(
            c.namespace_by_name("User").map(|n| n.id),
            Some(2),
            "canonical kept"
        );
        assert_eq!(Title::new(2, "Harej").prefixed(&c), "Person:Harej");
        let ex = scatter_wikitext::extract("[[LB:Scope]] [[U:Harej]]", &c, &Title::new(0, "X"));
        assert_eq!(ex.links[0].target, Title::new(4, "Scope"));
        assert_eq!(ex.links[1].target, Title::new(2, "Harej"));
        let aliases = names.aliases();
        assert!(aliases.contains(&(4, "LB".into())));
        assert!(aliases.contains(&(6, "Image".into())));
    }

    // 10 §1.3 rule 4 (0008 A54): a `namespace` record with a number the registry does not
    // list adds the tenant's own namespace, with its talk namespace, to the names titles
    // and links are read with; one rule 4 refuses is left out.
    #[test]
    fn a_tenants_own_namespaces_join_its_names() {
        use serde_json::json;
        let row = |tenant: &str, kind: &str, code: &str, config: serde_json::Value| {
            (
                tenant.to_string(),
                kind.to_string(),
                code.to_string(),
                config,
            )
        };
        let names = TenantNames::from_rows(
            "lb",
            &[
                row(
                    "lb",
                    "namespace",
                    "3000",
                    json!({"kind": "namespace", "id": 3000, "canonical": "Recipe",
                           "aliases": ["R"]}),
                ),
                row(
                    "lb",
                    "namespace",
                    "3002",
                    json!({"kind": "namespace", "id": 3002, "canonical": "MHC",
                           "namespace_kind": "resolver", "aliases": ["mhc"]}),
                ),
                row(
                    "lb",
                    "namespace",
                    "3004",
                    json!({"kind": "namespace", "id": 3004, "canonical": "Help"}),
                ),
                row(
                    "lb",
                    "namespace",
                    "250",
                    json!({"kind": "namespace", "id": 250, "canonical": "Out of range"}),
                ),
            ],
        );
        let table = names.namespaces();
        let recipe = table.get(3000).unwrap();
        assert!(recipe.holds_pages(|_| false) && recipe.allows_model("wikitext"));
        let talk = table.get(3001).unwrap();
        assert_eq!(talk.canonical, "Recipe talk");
        assert!(talk.allows_model("triplespace-talk"));
        assert_eq!(
            table.get(3002).unwrap().kind,
            scatter_titles::Kind::Resolver
        );
        assert_eq!(
            table.get(3003).unwrap().kind,
            scatter_titles::Kind::Reserved
        );
        assert!(table.get(3004).is_none(), "Help is the registry's name");
        assert!(table.get(250).is_none(), "250 is not a tenant's number");
        let c = names.config();
        assert_eq!(c.namespace_by_name("recipe").map(|n| n.id), Some(3000));
        assert_eq!(c.namespace_by_name("R").map(|n| n.id), Some(3000));
        assert_eq!(c.namespace_by_name("mhc").map(|n| n.id), Some(3002));
        let ex =
            scatter_wikitext::extract("[[R:Soup]] [[Recipe talk:Soup]]", &c, &Title::new(0, "X"));
        assert_eq!(ex.links[0].target, Title::new(3000, "Soup"));
        assert_eq!(ex.links[1].target, Title::new(3001, "Soup"));
        assert!(names.aliases().contains(&(3000, "R".into())));
    }

    // 05 §6.5: an entity source's namespace is the tenant's, a resolver with its talk
    // number reserved; a source without a numbered namespace adds none.
    #[test]
    fn a_sources_namespace_joins_its_tenants_names() {
        use serde_json::json;
        let source = |name: &str, ns: serde_json::Value| {
            (
                "lb".to_string(),
                "entity-source".to_string(),
                name.to_string(),
                json!({"name": name, "label": name, "number": 4096,
                       "types": [{"upstream_prefix": "Q", "entity_type": "item",
                                  "iri": format!("https://{name}.example/entity/{{upstream_id}}")}],
                       "namespace": ns}),
            )
        };
        let names = TenantNames::from_rows(
            "lb",
            &[
                source(
                    "mhc",
                    json!({"id": 3000, "canonical": "Miraheze Communities", "aliases": ["mhc"]}),
                ),
                source("old", json!({"canonical": "OLD"})),
            ],
        );
        let table = names.namespaces();
        let mhc = table.get(3000).unwrap();
        assert_eq!(mhc.kind, scatter_titles::Kind::Resolver);
        assert_eq!(table.by_any_name("MHC").map(|n| n.id), Some(3000));
        assert_eq!(
            table.get(3001).unwrap().kind,
            scatter_titles::Kind::Reserved
        );
        assert!(table.iter().all(|n| n.canonical != "OLD"));
    }

    #[test]
    fn the_registry_configures_wikitext() {
        let c = wikitext_config();
        assert_eq!(c.namespace(4).map(|n| n.name.as_str()), Some("Project"));
        assert_eq!(c.namespace_by_name("image").map(|n| n.id), Some(6));
        let page = Title::new(4, "Home");
        let ex = scatter_wikitext::extract(
            "[[Item:Q5]] [[project:scope]] [[Category:X|k]]\n#REDIRECT [[Not first]]",
            c,
            &page,
        );
        // A `#REDIRECT` after the first line is a list item, and its link an ordinary one.
        assert!(ex.redirect.is_none());
        assert_eq!(ex.links.len(), 3);
        assert_eq!(ex.links[1].target, Title::new(4, "Scope"));
        assert_eq!(ex.links[2].target, Title::new(0, "Not first"));
        assert_eq!(ex.categories[0].name, "X");
        let with_site = Config::new(config_source(Some("Librarybase")));
        assert_eq!(
            with_site.namespace_by_name("Librarybase").map(|n| n.id),
            Some(4)
        );
        assert_eq!(
            with_site.namespace_by_name("Project").map(|n| n.id),
            Some(4)
        );
    }
}
