//! `action=upload` and `action=filerevert` (0039 §17; 12 §3.1–3.2; 18 §2.3).
//!
//! **`action=upload`** takes `filename` and either `file`, the bytes in a
//! `multipart/form-data` body, or `filekey`, an upload this caller stashed before. The
//! bytes go into the stash and through the checks (`triplespace-files`); `stash` stops
//! there and answers with the `filekey`. A warning (`exists`, `duplicate`,
//! `duplicate-archive`, `was-deleted`, `badfilename`) stops there too, with
//! `result: Warnings` and the `filekey`, until the request is repeated with
//! `ignorewarnings`. The same bytes as the current version are `fileexists-no-change`
//! whatever the request says, as in MediaWiki. Otherwise the bytes are published and the
//! record appended: on a new title the page's `create`, whose text is `text`, else
//! `comment`, with the `upload` record in one unit of work; on an existing one the
//! `upload` record alone, with action `overwrite`. `text` is ignored on an overwrite, as in
//! MediaWiki.
//!
//! **Rights**: `upload` and `edit`; `createpage` on a new title; `reupload` over an
//! existing file, or `reupload-own` where the caller uploaded the current version. The
//! page's ACLs are enforced as an edit's are.
//!
//! **`action=filerevert`** takes `filename` and `archivename`, MediaWiki's
//! `{YYYYMMDDHHMMSS}!{name}` of an earlier version, and writes a `revert` record with
//! that version's values. It stores no bytes. It needs `reupload`.
//!
//! Not built yet: chunked uploads (`offset`, `filesize`, `chunk`), `checkstatus`, `url`,
//! `async`; these are refused with `ts-notsupported`.

use std::time::{Duration, SystemTime};

use scatter_files::{Action, FileName, FileTypes, PAYLOAD_UPLOAD, Upload};
use scatter_ingest::write::{Attestation, RawRecord, Request, write_raw};
use scatter_ingest::{IngestError, IngestStore as _};
use scatter_log::cbor::Value as Cbor;
use scatter_pages::{PAYLOAD_PAGE, PageOp};
use scatter_projection::Backend as _;
use serde_json::{Map, Value, json};
use triplespace_files::{Files, Limits, Stashed, Target, UploadError, Warning};
use triplespace_projections::queries;
use triplespace_projections::queries::files::Version;

use crate::api::Ctx;
use crate::edit::now_micros;
use crate::modules::moderation;
use crate::pages::{self, Page, Site};
use crate::response::{ApiError, ApiResponse};

/// The File namespace.
pub const NS_FILE: i32 = 6;

/// `files.max_size` where nothing sets it: 100 MB, MediaWiki's own default
/// (0039 A21).
pub const DEFAULT_MAX_SIZE: u64 = 100 * 1024 * 1024;

/// `files.stash_ttl` where nothing sets it: the registry's 48 hours.
const DEFAULT_STASH_TTL: Duration = Duration::from_hours(48);

impl From<UploadError> for ApiError {
    fn from(e: UploadError) -> Self {
        match &e {
            UploadError::Blob(_) | UploadError::Db(_) => ApiError::internal(e),
            _ => ApiError::new(e.code(), e.to_string()),
        }
    }
}

/// The tenant's upload limits and allowed types, from its settings.
pub struct Policy {
    max_size: u64,
    stash_ttl: Duration,
    allowed: Vec<String>,
}

impl Policy {
    /// Reads `files.max_size`, `files.stash_ttl` and `files.types` as the tenant resolves
    /// them; the types default to the registry's `default = true` entries. A credential
    /// registry allows `json` whatever `files.types` says, since its credentials and
    /// status lists are uploads (25 §1; 0122 A8).
    pub async fn load(ctx: &Ctx) -> Result<Self, ApiError> {
        let (settings, _) =
            triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
        let mut allowed: Vec<String> = match settings
            .value("files.types")
            .as_ref()
            .and_then(Value::as_array)
        {
            Some(list) => list
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            None => FileTypes::embedded()
                .defaults()
                .map(str::to_owned)
                .collect(),
        };
        let registry = settings
            .value("credentials.registry")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if registry && !allowed.iter().any(|t| t == "json") {
            allowed.push("json".to_owned());
        }
        Ok(Self {
            max_size: settings
                .value("files.max_size")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_MAX_SIZE),
            stash_ttl: settings
                .value("files.stash_ttl")
                .as_ref()
                .and_then(Value::as_str)
                .and_then(triplespace_accounts::settings::value::duration_seconds)
                .filter(|s| *s > 0.0)
                .map_or(DEFAULT_STASH_TTL, Duration::from_secs_f64),
            allowed,
        })
    }

    /// The most an upload may be, in bytes.
    #[must_use]
    pub fn max_size(&self) -> u64 {
        self.max_size
    }
}

/// The pipeline over the server's blob store, or `ts-no-file-storage` where it keeps none.
pub fn files(ctx: &Ctx) -> Result<Files, ApiError> {
    ctx.app
        .blobs()
        .map(|b| Files::new(b.clone()))
        .ok_or_else(|| {
            ApiError::new(
                "ts-no-file-storage",
                "This instance has no file storage configured.",
            )
        })
}

/// A file title as a request names it: the name normalized, and its page if one holds it.
pub struct FileTitle {
    /// The name as the request gave it, without a namespace prefix.
    pub written: String,
    /// The normalized name.
    pub name: FileName,
    /// The title in the File namespace.
    pub title: pages::PageTitle,
    /// The prefixed title.
    pub prefixed: String,
    /// The page, where one holds the title.
    pub page: Option<Page>,
}

/// Resolves `filename`: a `File:` prefix is dropped, as MediaWiki drops it.
pub async fn file_title(ctx: &Ctx, site: &Site, given: &str) -> Result<FileTitle, ApiError> {
    let illegal = || ApiError::says("illegal-filename", "illegal-filename", &[&given]);
    let written = match given.split_once(':') {
        Some((prefix, rest))
            if pages::resolve_title(site, given).is_some_and(|t| t.namespace() == NS_FILE)
                && !prefix.is_empty() =>
        {
            rest.trim().to_owned()
        }
        _ => given.trim().to_owned(),
    };
    let name = FileName::normalize(&written).map_err(|_| illegal())?;
    let title = pages::resolve_title(site, &format!("File:{}", name.as_str()))
        .filter(|t| t.namespace() == NS_FILE)
        .ok_or_else(illegal)?;
    let page = pages::by_title(ctx.db(), &ctx.tenant.slug, &pages::Hidden::NONE, &title).await?;
    Ok(FileTitle {
        written,
        name,
        prefixed: site.prefixed_title(&title),
        title,
        page,
    })
}

/// The rights and ACLs of a write to a file title: `edit` and `right` on the title's
/// scope, the chain enforced as an edit's is, and `createpage` on a title no page holds.
/// Answers the page ID a reservation holds for the title.
async fn authorize(ctx: &Ctx, t: &FileTitle, rights: &[&str]) -> Result<Option<u64>, ApiError> {
    let tenant = &ctx.tenant.slug;
    let page_id = t.page.as_ref().map(|p| p.page_id);
    let scope = if ctx.caller.effective.scoped.is_empty() {
        Vec::new()
    } else {
        triplespace_projections::acl_read::title_scope(
            ctx.db(),
            tenant,
            NS_FILE,
            t.title.text(),
            page_id,
        )
        .await
        .map_err(ApiError::internal)?
    };
    let held = |permission: &str| {
        if ctx.caller.effective.holds_on(permission, &scope) {
            Ok(())
        } else {
            Err(ApiError::permission_denied(permission))
        }
    };
    let at = scatter_actors::Timestamp(now_micros());
    let reserved = match page_id {
        Some(_) => None,
        None => triplespace_projections::acl_read::reservation(
            ctx.db(),
            tenant,
            NS_FILE,
            t.title.text(),
        )
        .await
        .map_err(ApiError::internal)?,
    };
    let chain = if let Some(p) = page_id {
        triplespace_projections::acl_read::page_chain(ctx.db(), tenant, p).await
    } else {
        triplespace_projections::acl_read::title_chain(
            ctx.db(),
            tenant,
            NS_FILE,
            t.title.text(),
            reserved,
        )
        .await
    }
    .map_err(ApiError::internal)?;
    let who = &ctx.caller.effective;
    // The chain first, as an edit checks it: a page the caller may not read is a
    // restricted title whatever else the request holds (09 §5.3).
    moderation::enforce("edit", who, &scope, &chain, at, &t.prefixed)?;
    held("edit")?;
    for right in rights {
        held(right)?;
    }
    if page_id.is_none() {
        held("createpage")?;
        moderation::enforce("createpage", who, &scope, &chain, at, &t.prefixed).map_err(|e| {
            if e.code == "permissiondenied" {
                e
            } else {
                moderation::restricted_title(&t.prefixed)
            }
        })?;
    }
    Ok(reserved)
}

/// MediaWiki's `warnings` object.
fn warnings_json(warnings: &[Warning], t: &FileTitle) -> Value {
    let mut m = Map::new();
    for w in warnings {
        let v = match w {
            Warning::BadFilename(n) | Warning::DuplicateArchive(n) => {
                json!(scatter_titles::underscored(n))
            }
            Warning::Exists | Warning::WasDeleted => {
                json!(scatter_titles::underscored(t.name.as_str()))
            }
            Warning::NoChange => json!({}),
            Warning::Duplicate(titles) => {
                json!(
                    titles
                        .iter()
                        .map(|x| scatter_titles::underscored(x))
                        .collect::<Vec<_>>()
                )
            }
        };
        m.insert(w.code().into(), v);
    }
    Value::Object(m)
}

fn not_supported(what: &str) -> ApiError {
    ApiError::new(
        "ts-notsupported",
        format!("{what} is not supported yet; send the whole file in one request."),
    )
}

/// One record of a file write, appended in the caller's unit of work.
struct Append<'a> {
    payload_type: &'a str,
    key: Option<String>,
    page_id: Option<u64>,
    content: Value,
    extra: Vec<Cbor>,
}

/// Appends the records of a file write in one unit of work and commits; the last
/// record's page ID and revision ID. For a revert, `back` is the version it puts back, with
/// the refusal where that was hidden or erased since it was read (0126 A67).
async fn append(
    ctx: &Ctx,
    comment: Option<&str>,
    records: Vec<Append<'_>>,
    back: Option<(&queries::files::Version, ApiError)>,
) -> Result<(u64, Option<u64>), ApiError> {
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("upload"))?;
    let mut attestation = Attestation::by(&actor);
    attestation.tags = crate::edit::tags(ctx)?;
    let mut request = Request::new(&ctx.tenant.slug, attestation, now_micros());
    request.comment = comment.filter(|s| !s.is_empty()).map(str::to_string);
    let store = ctx.app.store();
    let pipeline = ctx.app.pipeline();
    let mut cx = store.begin().await?;
    if let Err(e) = crate::batch::attach(ctx, &mut cx, &mut request.attestation).await {
        let _ = store.rollback(cx).await;
        return Err(e);
    }
    // A version's bytes are held from here until its record commits, so that the job
    // that destroys unreferenced bytes cannot take them in between (12 §5.3).
    for r in records.iter().filter(|r| r.payload_type == PAYLOAD_UPLOAD) {
        let held = match (ctx.app.blobs(), r.content["sha256"].as_str()) {
            (Some(blobs), Some(sha256)) => {
                triplespace_files::destroy::hold(blobs, &cx, &ctx.tenant.slug, sha256).await
            }
            _ => Ok(()),
        };
        if let Err(e) = held {
            let _ = store.rollback(cx).await;
            return Err(e.into());
        }
    }
    if let Some((version, bad)) = back {
        let partition = scatter_log_postgres::ids::partition_from_db(version.partition);
        let stands = async {
            store
                .lock_partition(&mut cx, partition)
                .await
                .map_err(|e| ApiError::new("failed-save", e.to_string()))?;
            Ok::<_, ApiError>(queries::files::may_put_back(&cx, version).await?)
        }
        .await;
        if !matches!(stands, Ok(true)) {
            let _ = store.rollback(cx).await;
            return Err(stands.err().unwrap_or(bad));
        }
    }
    let mut last = (0, None);
    for r in records {
        let raw = RawRecord {
            graph: "pages".into(),
            payload_type: r.payload_type.into(),
            // A record after the page's `create` is keyed by the page that one minted.
            key: r.key.or_else(|| (last.0 != 0).then(|| last.0.to_string())),
            page_id: r.page_id,
            content: Cbor::from_json(&r.content),
            extra: r.extra,
        };
        match write_raw(store, pipeline, &mut cx, &request, raw).await {
            Ok(w) => {
                let h = w.record.header();
                last = (h.page_id.unwrap_or(0), h.revid);
            }
            Err(e) => {
                let _ = store.rollback(cx).await;
                let text = e.to_string();
                if matches!(e, IngestError::Conflict { .. }) || text.contains("page_title") {
                    return Err(ApiError::new(
                        "fileexists-forbidden",
                        "A file with this name was created while this one was being uploaded.",
                    ));
                }
                return Err(ApiError::new("failed-save", text));
            }
        }
    }
    store.commit(cx).await?;
    Ok(last)
}

/// What both modules answer with after a write: the watch, the cache tag, and the file's
/// `imageinfo`.
async fn written(
    ctx: &mut Ctx,
    t: &FileTitle,
    page_id: u64,
    created: bool,
) -> Result<Map<String, Value>, ApiError> {
    let mut out = Map::new();
    out.insert("result".into(), json!("Success"));
    out.insert(
        "filename".into(),
        json!(scatter_titles::underscored(t.name.as_str())),
    );
    let signed = i64::try_from(page_id).unwrap_or(0);
    if let Some(v) = queries::files::current(ctx.db(), &ctx.tenant.slug, signed).await? {
        let all = super::imageinfo::ALL_PROPS.map(str::to_owned);
        let names = super::imageinfo::names(ctx, std::slice::from_ref(&v)).await?;
        out.insert(
            "imageinfo".into(),
            Value::Object(super::imageinfo::info(
                ctx,
                t.title.text(),
                &v,
                &all,
                &names,
                false,
            )),
        );
    }
    let auto = if created {
        crate::watching::Auto::Create
    } else {
        crate::watching::Auto::Edit
    };
    if let Some(actor) = ctx.caller.identity.actor_key.clone()
        && let Some(target) = crate::watching::target_of_page(ctx, page_id).await?
        && crate::watching::after_write(ctx, &actor, &target, auto).await?
    {
        let v2 = ctx.formatversion == 2;
        out.insert("watched".into(), if v2 { json!(true) } else { json!("") });
    }
    ctx.subjects.push(crate::http_cache::Subject::Page(page_id));
    Ok(out)
}

/// `action=upload`.
#[allow(clippy::too_many_lines)]
pub async fn run(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    ctx.caller.require_somewhere("upload")?;
    for (param, what) in [
        ("chunk", "A chunked upload"),
        ("offset", "A chunked upload"),
        ("checkstatus", "`checkstatus`"),
        ("async", "An asynchronous upload"),
        ("url", "Upload by URL"),
    ] {
        if ctx.params.get(param).is_some() || ctx.params.file(param).is_some() {
            return Err(not_supported(what));
        }
    }
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("upload"))?;
    let site = Site::load(ctx).await?;
    let tenant = ctx.tenant.slug.clone();
    let files = files(ctx)?;
    let policy = Policy::load(ctx).await?;
    let allowed: Vec<&str> = policy.allowed.iter().map(String::as_str).collect();
    let limits = Limits {
        max_size: policy.max_size,
        stash_ttl: policy.stash_ttl,
        allowed: &allowed,
    };
    let now = SystemTime::now();
    let stash_only = ctx.params.flag("stash");

    // The title, and the caller's right to write it, before any byte is kept. A stash
    // with no `filename` yet is checked when it is published.
    let title = match ctx.params.get("filename") {
        Some(given) => Some(file_title(ctx, &site, given).await?),
        None if stash_only => None,
        None => return Err(ApiError::missing_param("filename")),
    };
    let mut reserved = None;
    if let Some(t) = &title {
        let own = match &t.page {
            Some(p) if !ctx.caller.effective.holds_somewhere("reupload") => {
                let signed = i64::try_from(p.page_id).unwrap_or(0);
                queries::files::current(ctx.db(), &tenant, signed)
                    .await?
                    .is_some_and(|v| v.actor_key.as_deref() == Some(actor.as_str()))
            }
            _ => false,
        };
        let overwrite = match (&t.page, own) {
            (None, _) => None,
            (Some(_), true) => Some("reupload-own"),
            (Some(_), false) => Some("reupload"),
        };
        let rights: Vec<&str> = std::iter::once("upload").chain(overwrite).collect();
        reserved = authorize(ctx, t, &rights).await?;
    }

    // The bytes: stashed before, or sent now.
    let entry: Stashed = if let Some(key) = ctx.params.get("filekey") {
        files.entry(ctx.db(), &tenant, &actor, key, now).await?
    } else if let Some(bytes) = ctx.params.file("file") {
        let name = match &title {
            Some(t) => t.name.clone(),
            None => return Err(ApiError::missing_param("filename")),
        };
        let body = scatter_blob::Bytes::copy_from_slice(bytes);
        let stream = futures_util::stream::iter([Ok::<_, std::io::Error>(body)]);
        files
            .receive(ctx.db(), &tenant, &actor, &name, stream, &limits, now)
            .await?
    } else {
        return Err(ApiError::missing_param("file"));
    };
    let Some(t) = title else {
        return Ok(ApiResponse::ok(json!({"upload": {
            "result": "Success", "filekey": entry.key,
        }})));
    };

    // The warnings.
    let target = Target {
        page_id: t.page.as_ref().and_then(|p| i64::try_from(p.page_id).ok()),
        was_deleted: t.page.is_none()
            && !queries::pages::deleted_by_title(ctx.db(), &tenant, &t.title)
                .await?
                .is_empty(),
    };
    let warnings = triplespace_files::warnings(
        ctx.db(),
        &tenant,
        &t.written,
        &t.name,
        target,
        &entry.sha256,
    )
    .await?;
    if warnings.contains(&Warning::NoChange) && (ctx.params.flag("ignorewarnings") || !stash_only) {
        // The stash entry is of no further use: the file already has these bytes.
        let _ = files
            .discard(ctx.db(), &tenant, &actor, &entry.key, now)
            .await;
        return Err(ApiError::says(
            "fileexists-no-change",
            "fileexists-no-change",
            &[&t.prefixed],
        ));
    }
    if !warnings.is_empty() && !ctx.params.flag("ignorewarnings") {
        triplespace_files::note_warnings(ctx.db(), &entry.key, &warnings).await?;
        return Ok(ApiResponse::ok(json!({"upload": {
            "result": "Warnings",
            "warnings": warnings_json(&warnings, &t),
            "filekey": entry.key,
        }})));
    }
    if stash_only {
        return Ok(ApiResponse::ok(json!({"upload": {
            "result": "Success", "filekey": entry.key,
        }})));
    }

    // Bytes first, then the record (03 §8).
    let action = if t.page.is_some() {
        Action::Overwrite
    } else {
        Action::Upload
    };
    let upload = files.publish(&entry, &t.name, action, &limits).await?;
    let comment = ctx.params.get("comment").map(str::to_owned);
    let mut records = Vec::new();
    if t.page.is_none() {
        let text = ctx
            .params
            .get("text")
            .or(comment.as_deref())
            .unwrap_or_default()
            .to_owned();
        let op = PageOp::Create {
            ns: NS_FILE,
            title: t.title.text().to_string(),
            model: "wikitext".into(),
            minor: false,
            source: None,
        };
        scatter_pages::validate(&op, Some(&text))
            .map_err(|e| ApiError::new("illegal-filename", e.to_string()))?;
        records.push(Append {
            payload_type: PAYLOAD_PAGE,
            key: None,
            page_id: reserved,
            content: op.to_json(),
            extra: vec![Cbor::text(&text)],
        });
    }
    records.push(Append {
        payload_type: PAYLOAD_UPLOAD,
        key: t.page.as_ref().map(|p| p.page_id.to_string()),
        page_id: None,
        content: upload.to_json(),
        extra: Vec::new(),
    });
    let (page_id, _) = append(ctx, comment.as_deref(), records, None).await?;
    triplespace_files::finish(ctx.db(), &entry.key).await?;
    let out = written(ctx, &t, page_id, t.page.is_none()).await?;
    Ok(ApiResponse::ok(json!({"upload": Value::Object(out)})))
}

/// The second a version was uploaded in, as MediaWiki's archive names write it.
#[must_use]
pub fn archive_stamp(micros: i64) -> String {
    crate::entity_json::iso8601(u64::try_from(micros).unwrap_or(0))
        .chars()
        .filter(char::is_ascii_digit)
        .collect()
}

/// The content part of a version, to write again under a `revert`.
fn upload_of(v: &Version) -> Option<Upload> {
    Some(Upload {
        action: Action::Revert,
        sha256: v.sha256.clone()?,
        sha1: v.sha1.clone()?,
        size: u64::try_from(v.size?).ok()?,
        mime: v.mime.clone()?,
        media_type: serde_json::from_value(json!(v.media_type.as_deref()?)).ok()?,
        width: v.width.and_then(|n| u32::try_from(n).ok()),
        height: v.height.and_then(|n| u32::try_from(n).ok()),
        pages: v.pages.and_then(|n| u32::try_from(n).ok()),
        duration: v.duration.and_then(|n| u64::try_from(n).ok()),
        revert_to: None,
        source_time: None,
        source_actor: None,
    })
}

/// `action=filerevert`.
pub async fn revert(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    ctx.caller.require_somewhere("reupload")?;
    let site = Site::load(ctx).await?;
    let tenant = ctx.tenant.slug.clone();
    let t = file_title(ctx, &site, ctx.params.required("filename")?).await?;
    let archive = ctx.params.required("archivename")?.to_owned();
    let Some(page) = &t.page else {
        return Err(ApiError::new(
            "filerevert-badversion",
            format!("There is no file named {}.", t.prefixed),
        ));
    };
    authorize(ctx, &t, &["reupload"]).await?;
    let bad = || ApiError::says("filerevert-badversion", "filerevert-badversion", &[]);
    let stamp = archive.split_once('!').map_or(archive.as_str(), |(s, _)| s);
    let signed = i64::try_from(page.page_id).unwrap_or(0);
    let versions = queries::files::versions(ctx.db(), &tenant, signed).await?;
    let current = versions.first().ok_or_else(bad)?;
    // An earlier version by its second; a version whose bytes are hidden or erased is
    // none a revert may name.
    let old = versions
        .iter()
        .skip(1)
        .find(|v| v.time.is_some_and(|m| archive_stamp(m) == stamp))
        .filter(|v| v.visibility & 1 == 0)
        .ok_or_else(bad)?;
    let mut upload = upload_of(old).ok_or_else(bad)?;
    if current.sha256 == old.sha256 {
        return Err(ApiError::says(
            "filerevert-identical",
            "filerevert-identical",
            &[],
        ));
    }
    upload = Files::revert(&upload, "pages", u64::try_from(old.offset).unwrap_or(0));
    let comment = ctx.params.get("comment").map(str::to_owned);
    let (page_id, _) = append(
        ctx,
        comment.as_deref(),
        vec![Append {
            payload_type: PAYLOAD_UPLOAD,
            key: Some(page.page_id.to_string()),
            page_id: None,
            content: upload.to_json(),
            extra: Vec::new(),
        }],
        Some((old, bad())),
    )
    .await?;
    let out = written(ctx, &t, page_id, false).await?;
    Ok(ApiResponse::ok(json!({"filerevert": Value::Object(out)})))
}
