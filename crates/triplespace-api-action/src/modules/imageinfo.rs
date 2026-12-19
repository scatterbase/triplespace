//! `prop=imageinfo` (0039 §17; 18 §2.3): a file page's versions, newest first.
//!
//! `iiprop` takes `timestamp`, `user`, `userid`, `comment`, `canonicaltitle`, `url`,
//! `size`, `dimensions`, `sha1`, `sha256`, `mime`, `mediatype`, `archivename` and
//! `bitdepth`; the default is `timestamp|user`, MediaWiki's. `iilimit` (default 1, at most
//! 500) is how many versions of each file. A page of the File namespace gets
//! `imagerepository: "local"` where it has a version, and the empty string where it has
//! none.
//!
//! A version whose bytes, comment or uploader is hidden (0023 §10) is flagged
//! `filehidden`, `commenthidden` or `userhidden` and the fields are left out, as MediaWiki
//! leaves them out; an erased part is left out the same way.
//!
//! Not built yet: `metadata`, `commonmetadata`, `extmetadata`, `parsedcomment`, `badfile`,
//! `iiurlwidth` and `iiurlheight` (thumbnails), `iistart`, `iiend` and continuation.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use triplespace_projections::queries;
use triplespace_projections::queries::files::Version;

use crate::api::Ctx;
use crate::entity_json::iso8601;
use crate::modules::pageset;
use crate::modules::upload::{NS_FILE, archive_stamp};
use crate::pages::Site;
use crate::response::ApiError;

/// Every property this module answers.
pub const ALL_PROPS: [&str; 14] = [
    "timestamp",
    "user",
    "userid",
    "comment",
    "canonicaltitle",
    "url",
    "size",
    "dimensions",
    "sha1",
    "sha256",
    "mime",
    "mediatype",
    "archivename",
    "bitdepth",
];

const MAX_LIMIT: usize = 500;

/// MediaWiki's visibility bits on a file version (0023 §10).
mod hidden {
    pub const FILE: i16 = 1;
    pub const COMMENT: i16 = 2;
    pub const USER: i16 = 4;
}

/// The display names of the versions' uploaders, by actor key. A version whose
/// uploader's name the caller may not see (09 §6.3) is marked `userhidden` here, as its
/// own bit would mark it, and its uploader is left out of the names, so that no answer
/// built from them names the account or its key.
pub async fn names(
    ctx: &Ctx,
    versions: &mut [Version],
) -> Result<BTreeMap<String, String>, ApiError> {
    let mut keys: Vec<String> = versions
        .iter()
        .filter_map(|v| v.actor_key.clone())
        .collect();
    keys.sort();
    keys.dedup();
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let effective = &ctx.caller.effective;
    let concealed = triplespace_projections::acl_read::hidden_actors(
        ctx.db(),
        &ctx.tenant.slug,
        &keys,
        |g| effective.reads_in(g),
        scatter_actors::Timestamp(crate::edit::now_micros()),
    )
    .await
    .map_err(ApiError::internal)?;
    for v in versions.iter_mut() {
        if v.actor_key.as_ref().is_some_and(|k| concealed.contains(k)) {
            v.visibility |= hidden::USER;
        }
    }
    keys.retain(|k| !concealed.contains(k));
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    Ok(
        queries::actors::display_names(ctx.db(), &ctx.tenant.slug, &keys)
            .await?
            .into_iter()
            .collect(),
    )
}

/// Where a version's bytes are served from: `{media base}/file/{h}/{name}` (12 §4.2),
/// the media base being `media.base_url` or `{tenant base}/media`.
#[must_use]
pub fn url_of(media_base: &str, sha256: &str, title: &str) -> String {
    format!(
        "{}/file/{sha256}/{}",
        media_base.trim_end_matches('/'),
        scatter_wikitext::html::url_encode_title(title)
    )
}

/// The tenant's media base.
pub async fn media_base(ctx: &Ctx) -> Result<String, ApiError> {
    let set = crate::version::setting(ctx.db(), &ctx.tenant.slug, "media.base_url")
        .await
        .map_err(ApiError::internal)?
        .and_then(|v| v.as_str().map(str::to_owned));
    Ok(set.unwrap_or_else(|| format!("{}/media", ctx.tenant.public_base.trim_end_matches('/'))))
}

/// One version's `imageinfo` entry. `title` is the file's title without its prefix;
/// `old` says the version is not the current one, which gives it an `archivename`.
#[must_use]
pub fn info(
    ctx: &Ctx,
    title: &str,
    v: &Version,
    props: &[String],
    names: &BTreeMap<String, String>,
    old: bool,
) -> Map<String, Value> {
    entry(ctx, title, v, props, names, old, None)
}

fn entry(
    ctx: &Ctx,
    title: &str,
    v: &Version,
    props: &[String],
    names: &BTreeMap<String, String>,
    old: bool,
    media_base: Option<&str>,
) -> Map<String, Value> {
    let v2 = ctx.formatversion == 2;
    let want = |p: &str| props.iter().any(|x| x == p);
    let yes = || if v2 { json!(true) } else { json!("") };
    let mut m = Map::new();
    if want("timestamp")
        && let Some(t) = v.time
    {
        m.insert(
            "timestamp".into(),
            json!(iso8601(u64::try_from(t).unwrap_or(0))),
        );
    }
    if want("user") || want("userid") {
        if v.visibility & hidden::USER != 0 {
            m.insert("userhidden".into(), yes());
        } else if let Some(key) = &v.actor_key {
            if want("user") {
                m.insert("user".into(), json!(names.get(key).unwrap_or(key)));
            }
            if want("userid") {
                m.insert(
                    "userid".into(),
                    json!(crate::activity::user_id(Some(key.as_str()))),
                );
            }
        }
    }
    if want("comment") {
        if v.visibility & hidden::COMMENT != 0 {
            m.insert("commenthidden".into(), yes());
        } else {
            m.insert("comment".into(), json!(v.comment.as_deref().unwrap_or("")));
        }
    }
    let prefixed = format!("File:{title}");
    if want("canonicaltitle") {
        m.insert("canonicaltitle".into(), json!(prefixed));
    }
    // The bytes and everything that describes them: hidden together, and absent
    // together when the record's content part is erased.
    let shown = v.visibility & hidden::FILE == 0;
    if !shown {
        m.insert("filehidden".into(), yes());
    }
    if let (true, Some(sha256)) = (shown, &v.sha256) {
        if want("size") || want("dimensions") {
            m.insert("size".into(), json!(v.size.unwrap_or(0)));
            m.insert("width".into(), json!(v.width.unwrap_or(0)));
            m.insert("height".into(), json!(v.height.unwrap_or(0)));
        }
        if want("url") {
            let base = ctx.tenant.public_base.trim_end_matches('/');
            let media = media_base.map_or_else(|| format!("{base}/media"), str::to_owned);
            let encoded = scatter_wikitext::html::url_encode_title(&prefixed);
            m.insert("url".into(), json!(url_of(&media, sha256, title)));
            m.insert(
                "descriptionurl".into(),
                json!(format!("{base}/wiki/{encoded}")),
            );
        }
        if want("sha1") {
            m.insert("sha1".into(), json!(v.sha1));
        }
        if want("sha256") {
            m.insert("sha256".into(), json!(sha256));
        }
        if want("mime") {
            m.insert("mime".into(), json!(v.mime));
        }
        if want("mediatype") {
            m.insert("mediatype".into(), json!(v.media_type));
        }
        if want("bitdepth") {
            m.insert("bitdepth".into(), json!(0));
        }
    }
    if want("archivename")
        && old
        && shown
        && let Some(t) = v.time
    {
        m.insert(
            "archivename".into(),
            json!(format!("{}!{}", archive_stamp(t), title.replace(' ', "_"))),
        );
    }
    m
}

/// `prop=imageinfo`.
pub async fn run(ctx: &Ctx, query: &mut Map<String, Value>) -> Result<(), ApiError> {
    ctx.caller.require("read")?;
    let site = Site::load(ctx).await?;
    let mut set = pageset::resolve(ctx, &site).await?;
    let v2 = ctx.formatversion == 2;
    let mut props = ctx.params.list("iiprop");
    if props.is_empty() {
        props = vec!["timestamp".into(), "user".into()];
    }
    let limit = match ctx.params.get("iilimit") {
        None => 1,
        Some("max") => MAX_LIMIT,
        Some(n) => n
            .parse::<usize>()
            .ok()
            .filter(|n| *n >= 1)
            .ok_or_else(|| ApiError::bad_value("iilimit", n))?
            .min(MAX_LIMIT),
    };
    let media = media_base(ctx).await?;
    let mut entries = Vec::new();
    for p in &set.pages {
        let mut m = Map::new();
        m.insert("pageid".into(), json!(p.page_id));
        m.insert("ns".into(), json!(p.ns));
        m.insert("title".into(), json!(p.title));
        let Some(doc) = p.doc.as_ref().filter(|d| d.ns == NS_FILE) else {
            entries.push(m);
            continue;
        };
        let page_id = i64::try_from(p.page_id).unwrap_or(0);
        let mut versions = queries::files::versions(ctx.db(), &ctx.tenant.slug, page_id).await?;
        versions.truncate(limit);
        if versions.is_empty() {
            m.insert("imagerepository".into(), json!(""));
        } else {
            let names = names(ctx, &mut versions).await?;
            let list: Vec<Value> = versions
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    Value::Object(entry(
                        ctx,
                        &doc.title,
                        v,
                        &props,
                        &names,
                        i > 0,
                        Some(&media),
                    ))
                })
                .collect();
            m.insert("imagerepository".into(), json!("local"));
            m.insert("imageinfo".into(), Value::Array(list));
        }
        entries.push(m);
    }
    super::info::merge_pages(query, &mut set, entries, v2);
    Ok(())
}

/// The current version of the file `title` names, where the caller may read the file and
/// the version's bytes are neither hidden nor erased; `None` otherwise, and for a title
/// no file has. Replaces the request's `titles`.
///
/// # Errors
///
/// `invalidtitle` for a title no file can have; the caller lacking `read`; the store's.
pub async fn readable_current(
    ctx: &mut Ctx,
    title: &str,
) -> Result<Option<(crate::modules::upload::FileTitle, Version)>, ApiError> {
    ctx.caller.require("read")?;
    let site = Site::load(ctx).await?;
    let t = crate::modules::upload::file_title(ctx, &site, title)
        .await
        .map_err(|_| ApiError::new("invalidtitle", format!("Bad title \"{title}\".")))?;
    // Through the page set, which leaves out what the caller may not read.
    ctx.params = ctx.params.with("titles", Some(t.prefixed.clone()));
    let set = pageset::resolve(ctx, &site).await?;
    let Some(page) = set
        .pages
        .iter()
        .find(|p| p.doc.as_ref().is_some_and(|d| d.ns == NS_FILE))
    else {
        return Ok(None);
    };
    let page_id = i64::try_from(page.page_id).unwrap_or(0);
    let v = queries::files::current(ctx.db(), &ctx.tenant.slug, page_id)
        .await?
        .filter(|v| v.visibility & hidden::FILE == 0 && v.sha256.is_some());
    Ok(v.map(|v| (t, v)))
}

/// A file's current version in the shape of MediaWiki REST's `v1/file` (12 §7.1), for
/// `GET /file/{title}`: `preferred` is the original until thumbnails are built. A file
/// the caller may not read, and one whose current bytes are hidden or erased, is
/// `ts-no-file`, as a title no file has is.
pub async fn file_view(ctx: &mut Ctx, title: &str) -> Result<Value, ApiError> {
    let missing = || ApiError::new("ts-no-file", "There is no file with this title.");
    let (t, mut v) = readable_current(ctx, title).await?.ok_or_else(missing)?;
    let sha256 = v.sha256.clone().ok_or_else(missing)?;
    let names = names(ctx, std::slice::from_mut(&mut v)).await?;
    let user = match &v.actor_key {
        Some(key) if v.visibility & hidden::USER == 0 => json!({
            "id": crate::activity::user_id(Some(key.as_str())),
            "name": names.get(key).unwrap_or(key),
        }),
        _ => json!({"id": null, "name": null}),
    };
    let base = ctx.tenant.public_base.trim_end_matches('/');
    let original = json!({
        "mediatype": v.media_type,
        "size": v.size,
        "width": v.width,
        "height": v.height,
        "duration": v.duration.map(|ms| f64::from(i32::try_from(ms).unwrap_or(i32::MAX)) / 1000.0),
        "url": url_of(&media_base(ctx).await?, &sha256, &t.title),
    });
    Ok(json!({
        "title": t.title,
        "file_description_url": format!(
            "{base}/wiki/{}",
            scatter_wikitext::html::url_encode_title(&t.prefixed)
        ),
        "latest": {
            "timestamp": v.time.map(|m| iso8601(u64::try_from(m).unwrap_or(0))),
            "user": user,
        },
        "preferred": original,
        "original": original,
        "sha256": sha256,
    }))
}
