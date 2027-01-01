//! Serving reports (0047 §4, §11; 21 §2): what `list=querypage` and `GET /reports/{name}`
//! share. The reports and their storage are [`triplespace_projections::reports`].
//!
//! - **Who may read one.** Entries are stored in their public form (0047 §4.5), so every
//!   viewer who may read the tenant's pages sees the same report. A caller to whom every
//!   page is hidden (an outsider of a private tenant, or of a restricted `pages` graph) is
//!   refused, since the report page is behind that restriction.
//! - **A projection report is built on first read**, then kept by the worker (03 §6.1),
//!   never by a read: the report's state says how much work is waiting, and the page
//!   shows it.
//! - **While a restriction's work waits, a report is computed as it is read** (0126 A51),
//!   from every page of the tenant. The readers that ask for one report at once share one
//!   computation of it (`live`; 0126 A75).

use std::sync::Arc;

use scatter_actors::Effective;
use serde_json::{Map, Value, json};
use triplespace_projections::reports::{self, Backing, Report, Row, State};

use crate::App;
use crate::pages::Site;
use crate::response::ApiError;

/// The most rows one read returns.
pub const MAX_LIMIT: i64 = 500;

/// Rows of a report computed live, shared by the readers that asked at once.
pub(crate) type Rows = Arc<Vec<Row>>;

/// Which rows of a report: from `offset`, `limit` of them, labels in `lang`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// The first row, from 0.
    pub offset: i64,
    /// How many, at most [`MAX_LIMIT`].
    pub limit: i64,
    /// The language of labels.
    pub lang: String,
}

/// A page of a report.
#[derive(Debug, Clone)]
pub struct Page {
    /// The report.
    pub report: &'static Report,
    /// Its state.
    pub state: State,
    /// The rows.
    pub rows: Vec<Row>,
    /// Whether more follow.
    pub more: bool,
}

/// A report by the name a request gives, or the error that says it is not served.
///
/// # Errors
///
/// `ts-report-unavailable` for a name this build serves no report under.
pub fn named(name: &str) -> Result<&'static Report, ApiError> {
    reports::by_name(name).ok_or_else(|| {
        ApiError::says(
            "ts-report-unavailable",
            "ts-apierror-report-unavailable",
            &[&name],
        )
    })
}

/// A page of a report for a caller.
///
/// # Errors
///
/// `permissiondenied` for a caller to whom every page is hidden; the store's error.
pub async fn page(
    app: &App,
    db: &tokio_postgres::Client,
    tenant: &str,
    effective: &Effective,
    report: &'static Report,
    window: &Window,
) -> Result<Page, ApiError> {
    let hidden = crate::pages::viewer_of(app, db, tenant, effective)
        .await
        .map_err(ApiError::internal)?
        .hidden;
    if hidden.every_page() {
        return Err(ApiError::permission_denied("read this wiki's reports"));
    }
    // Asked on the caller's connection: only the first build, once a tenant, takes another.
    if report.backing == Backing::Projection
        && !reports::is_on(db, tenant)
            .await
            .map_err(ApiError::internal)?
    {
        reports::ensure_built(app.pool(), tenant)
            .await
            .map_err(ApiError::internal)?;
    }
    let state = reports::state(db, tenant, report)
        .await
        .map_err(ApiError::internal)?;
    let limit = window.limit.clamp(1, MAX_LIMIT);
    let (rows, more) = if state.live {
        live(app, db, tenant, report, window.offset, limit).await
    } else {
        reports::read(db, tenant, report, window.offset, limit, &window.lang).await
    }
    .map_err(ApiError::internal)?;
    Ok(Page {
        report,
        state,
        rows,
        more,
    })
}

/// A page of a projection report while a restriction's work waits ([`reports::live`]):
/// computed once for the readers of this process that ask for the report while it is being
/// computed, whichever rows of a block of [`MAX_LIMIT`] each asks for. It reads every page
/// of the tenant, so each reader computing it alone would hold a connection for as long as
/// all of them take together.
///
/// The tenant's L0 epoch, which every hiding, restriction and erasure moves as it commits
/// (03 §12.2), is part of what is shared: a computation begun before one of them is not
/// handed to a reader who asks after it.
async fn live(
    app: &App,
    db: &tokio_postgres::Client,
    tenant: &str,
    report: &'static Report,
    offset: i64,
    limit: i64,
) -> Result<(Vec<Row>, bool), String> {
    let offset = offset.max(0);
    let from = offset - offset % MAX_LIMIT;
    let epoch = triplespace_projections::common::l0_epoch(db, tenant).await?;
    let key = format!("{tenant}:{epoch}:{}:{from}", report.name);
    // A block and the one after it: the rows a window that begins in the block ends in,
    // and one more, which says whether others follow.
    let block: Rows = app
        .report_flights()
        .run(&key, || async {
            reports::live(db, tenant, report, from, 2 * MAX_LIMIT)
                .await
                .map(Arc::new)
        })
        .await?;
    let index = |n: i64| usize::try_from(n).unwrap_or(usize::MAX);
    let (skip, take) = (index(offset - from), index(limit));
    let rows = block.iter().skip(skip).take(take).cloned().collect();
    Ok((rows, block.len() > skip + take))
}

/// A row in MediaWiki's `list=querypage` shape: `value`, `ns` and `title` (prefixed), and
/// Triplespace's fields for what MediaWiki puts elsewhere: a redirect's target, a double
/// redirect's end, a property's label.
#[must_use]
pub fn row_json(site: &Site, row: &Row) -> Value {
    let mut m = Map::new();
    m.insert("value".into(), json!(row.value));
    m.insert("ns".into(), json!(row.ns));
    m.insert("title".into(), json!(site.prefixed(row.ns, &row.title)));
    let titled = |v: &Value| -> Option<String> {
        let title = v["title"].as_str()?;
        if let Some(iw) = v["interwiki"].as_str() {
            return Some(format!("{iw}:{title}"));
        }
        let ns = i32::try_from(v["ns"].as_i64()?).ok()?;
        Some(site.prefixed(ns, title))
    };
    if let Some(t) = titled(&row.extra["target"]) {
        m.insert("ts-target".into(), json!(t));
        if let Some(f) = row.extra["target"]["fragment"].as_str() {
            m.insert("ts-fragment".into(), json!(f));
        }
    }
    if let Some(t) = titled(&row.extra["final"]) {
        m.insert("ts-final".into(), json!(t));
    }
    if let Some(l) = row.extra["label"].as_str() {
        m.insert("ts-label".into(), json!(l));
    }
    Value::Object(m)
}

/// A report's state as `GET /reports` and `list=querypage` report it.
#[must_use]
pub fn state_json(report: &Report, state: &State) -> Value {
    json!({
        "name": report.name,
        "mediawiki_name": report.mediawiki_name,
        "backing": report.backing.name(),
        "measure": report.value.name(),
        "mode": state.mode,
        "scope": reports::LOCAL,
        "computed_at": state.computed_at,
        "row_count": state.row_count,
        "waiting": state.waiting,
    })
}
