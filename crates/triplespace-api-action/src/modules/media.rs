//! The media base's routes and site assets (0039 §7; 0085 §8; 12 §4).
//!
//! `{media base}/file/{h}/{name}` serves a version's original bytes after the access
//! check: the version's bytes are not hidden, its page stands, and the caller may read
//! the page. A version that fails is answered 404, never 403, so the answer does not
//! confirm that the bytes exist. `{media base}/asset/{h}/{name}` serves a version a
//! `site-asset` setting of the tenant names to anyone, and is the one route that skips
//! the caller's `read`; a version no setting names is answered as the file route would
//! answer it.
//!
//! Every response carries the headers of 12 §4.4 (`triplespace_files::serve`), honours
//! `Range` and `If-None-Match`, and is streamed from the store. What anyone may read is
//! `public`; what the caller's own identity opened is `private`. Its `Cache-Tag` names the
//! bytes and the file (`blob:`, `file:`), and the version's record, the file's page and
//! the tenant (`record:`, `page:`, `tenant:`; 0039 A24). Hiding or erasing a version queues
//! the first four (0039 A28), deleting or restricting its page queues the page's, and
//! making the wiki private the tenant's, so none of them leaves a public copy at the proxy
//! for the 30 days of its `s-maxage`.
//!
//! Not built yet: thumbnails, proxied repositories, signed URLs for a media base on
//! another origin than the wiki's (a request there carries no session, so it is served
//! only what anyone may read), and a type set's font files as assets.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::TryStreamExt as _;
use scatter_blob::{Key, Scope, Sha256};
use scatter_files::FileTypes;
use triplespace_accounts::settings::SettingType;
use triplespace_accounts::settings::value::site_asset;
use triplespace_files::serve::{self, Ranged};
use triplespace_projections::queries;
use triplespace_projections::queries::files::Version;

use crate::api::Ctx;
use crate::response::ApiError;

/// A site asset: a `site-asset` setting and the version it names.
#[derive(Debug, Clone)]
pub struct Asset {
    /// The setting's key, `site.logo`.
    pub key: String,
    /// The file's title without its prefix.
    pub title: String,
    /// The version named.
    pub version: Version,
}

/// The title of a site-asset value as the File namespace holds it: the value's title,
/// with its `File:` prefix or without, in its normal form (0129 §2, A9). `None` where the
/// value is no title.
fn asset_title(title: &str) -> Option<crate::pages::PageTitle> {
    use crate::pages::PageTitle;
    use scatter_titles::{FirstLetterOnly, Namespaces};
    let table = Namespaces::embedded();
    let name = match title.split_once(':') {
        Some((prefix, rest)) if table.by_any_name(prefix).is_some_and(|n| n.id == NS_FILE) => rest,
        _ => title,
    };
    PageTitle::in_namespace(NS_FILE, name, table, &FirstLetterOnly)
}

/// The File namespace.
const NS_FILE: i32 = 6;

/// The tenant's site assets: every `site-asset` setting that names a version which
/// stands. A setting whose version is hidden or deleted resolves as unset (12 §4.5).
pub async fn assets(ctx: &Ctx) -> Result<Vec<Asset>, ApiError> {
    let tenant = &ctx.tenant.slug;
    let (snap, _) = triplespace_accounts::settings::load(ctx.db(), Some(tenant)).await?;
    let keys: Vec<String> = snap
        .registry()
        .iter()
        .filter(|d| d.ty == SettingType::SiteAsset && !d.retired)
        .map(|d| d.key.clone())
        .collect();
    let mut out = Vec::new();
    for key in keys {
        let Some(value) = snap.value(&key) else {
            continue;
        };
        let Ok(a) = site_asset(&value) else { continue };
        let Some(title) = asset_title(a.title) else {
            continue;
        };
        if let Some(version) = queries::files::named(ctx.db(), tenant, title.text(), a.sha1).await?
        {
            out.push(Asset {
                key,
                title: title.text().to_string(),
                version,
            });
        }
    }
    Ok(out)
}

/// Where an asset is served: `{media base}/asset/{sha256}/{name}`.
#[must_use]
pub fn asset_url(media_base: &str, asset: &Asset) -> Option<String> {
    let sha256 = asset.version.sha256.as_deref()?;
    Some(format!(
        "{}/asset/{sha256}/{}",
        media_base.trim_end_matches('/'),
        scatter_wikitext::html::url_encode_title(&asset.title)
    ))
}

/// For each `site-asset` value of a settings patch that may not be named, why (0085
/// §8): the version exists and stands, is of a type the setting lists, and the writer
/// can read its page.
pub async fn asset_refusals(
    ctx: &Ctx,
    set: &BTreeMap<String, serde_json::Value>,
) -> Result<BTreeMap<String, String>, ApiError> {
    let tenant = &ctx.tenant.slug;
    let registry = triplespace_accounts::settings::SettingsRegistry::embedded();
    let mut out = BTreeMap::new();
    for (key, value) in set {
        let Some(def) = registry.get(key).filter(|d| d.ty == SettingType::SiteAsset) else {
            continue;
        };
        // A malformed value is the planner's to refuse.
        let Ok(a) = site_asset(value) else { continue };
        if ctx.app.blobs().is_none() {
            out.insert(
                key.clone(),
                format!("`{key}` names a site asset, and this instance has no file storage"),
            );
            continue;
        }
        let version = match asset_title(a.title) {
            Some(title) => queries::files::named(ctx.db(), tenant, title.text(), a.sha1).await?,
            None => None,
        };
        let readable = match &version {
            Some(v) => triplespace_projections::acl_read::page_readable(
                &ctx.reader(),
                tenant,
                &ctx.caller.effective,
                u64::try_from(v.page_id).unwrap_or(0),
            )
            .await
            .map_err(ApiError::internal)?,
            None => false,
        };
        let Some(v) = version.filter(|_| readable) else {
            out.insert(
                key.clone(),
                format!(
                    "`{key}`: {} has no version with the SHA-1 {} that you can read",
                    a.title, a.sha1
                ),
            );
            continue;
        };
        let mime = v.mime.unwrap_or_default();
        if !def.media.contains(&mime) {
            out.insert(
                key.clone(),
                format!(
                    "`{key}` takes {}; {} is {mime}",
                    def.media.join(", "),
                    a.title
                ),
            );
        }
    }
    Ok(out)
}

/// A caller's rights with the answers [`asset_refusals`] found, for the settings planner.
pub struct AssetRights<'a, F> {
    /// Whether the writer holds a right.
    pub holds: F,
    /// The refusals, by key.
    pub refusals: &'a BTreeMap<String, String>,
}

impl<F: Fn(&str) -> bool> triplespace_accounts::settings::plan::Rights for AssetRights<'_, F> {
    fn holds(&self, right: &str) -> bool {
        (self.holds)(right)
    }

    fn asset(&self, key: &str, _title: &str, _sha1: &str) -> Result<(), String> {
        match self.refusals.get(key) {
            Some(why) => Err(why.clone()),
            None => Ok(()),
        }
    }
}

/// A version's `Cache-Tag` (12 §4.4; 0039 A24): its bytes' and its file's, then its
/// record's and its page's, which are the tags the version's subject gives and so the
/// ones moderation and erasure purge (03 §10.5), and its tenant's.
fn subject(scope: &Scope, h: &str, tenant: &str, version: &Version) -> crate::http_cache::Subject {
    crate::http_cache::Subject::FileVersion {
        tenant: tenant.to_owned(),
        page: u64::try_from(version.page_id).unwrap_or(0),
        scope: scope.as_str().to_owned(),
        sha256: h.to_owned(),
        partition: scatter_log_postgres::ids::partition_from_db(version.partition),
        offset: u64::try_from(version.offset).unwrap_or(0),
    }
}

fn not_found() -> Response {
    crate::http_cache::no_store((
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Not found\n",
    ))
}

/// Whether the tenant's media base shares the wiki's origin.
async fn same_origin(ctx: &Ctx) -> Result<bool, ApiError> {
    let origin = |u: &str| {
        let (scheme, rest) = u.split_once("://")?;
        Some(format!("{scheme}://{}", rest.split('/').next()?).to_lowercase())
    };
    let media = super::imageinfo::media_base(ctx).await?;
    Ok(origin(&media) == origin(&ctx.tenant.public_base))
}

fn value(s: &str) -> HeaderValue {
    HeaderValue::from_str(s).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// `GET {media base}/file/{h}/{name}`, and `…/asset/{h}/{name}` with `asset`.
pub async fn serve(ctx: &Ctx, request: &HeaderMap, h: &str, name: &str, asset: bool) -> Response {
    match serve_inner(ctx, request, h, name, asset).await {
        Ok(r) => r,
        Err(e) if e.code == "internal" => {
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal error\n").into_response()
        }
        Err(_) => not_found(),
    }
}

#[allow(clippy::too_many_lines)]
async fn serve_inner(
    ctx: &Ctx,
    request: &HeaderMap,
    h: &str,
    name: &str,
    asset: bool,
) -> Result<Response, ApiError> {
    let tenant = &ctx.tenant.slug;
    let (Some(blobs), Ok(hash)) = (ctx.app.blobs(), Sha256::parse_hex(h)) else {
        return Ok(not_found());
    };
    // An asset is public while a setting names it; anything else, and an asset no
    // setting names, passes the access check.
    let named = if asset {
        assets(ctx)
            .await?
            .into_iter()
            .map(|a| a.version)
            .find(|v| v.sha256.as_deref() == Some(h))
    } else {
        None
    };
    let is_asset = named.is_some();
    let mut version = named;
    if version.is_none() {
        for v in queries::files::servable(ctx.db(), tenant, h).await? {
            if triplespace_projections::acl_read::page_readable(
                &ctx.reader(),
                tenant,
                &ctx.caller.effective,
                u64::try_from(v.page_id).unwrap_or(0),
            )
            .await
            .map_err(ApiError::internal)?
            {
                version = Some(v);
                break;
            }
        }
    }
    let Some(version) = version else {
        return Ok(not_found());
    };
    let scope = Scope::tenant(tenant).map_err(ApiError::internal)?;
    let key = Key::sha256(scope.clone(), hash);
    let Some(meta) = blobs.head(&key).await.map_err(ApiError::internal)? else {
        return Ok(not_found());
    };

    let policy = serve::headers(
        FileTypes::embedded(),
        version.mime.as_deref().unwrap_or_default(),
        name,
        same_origin(ctx).await?,
        is_asset,
    );
    let etag = format!("\"{h}\"");
    let mut out = HeaderMap::new();
    out.insert(header::ETAG, value(&etag));
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    out.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    out.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    out.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy.csp),
    );
    // What anyone may read is the same for everyone; what this caller's identity opened
    // stays in their own cache.
    let public = is_asset || ctx.caller.identity.actor_key.is_none();
    // An asset is the same bytes for every caller, so its answer is public whoever asks.
    let caching = public
        .then(crate::http_cache::open_get)
        .flatten()
        .map_or_else(crate::http_cache::CachePolicy::kept, |proof| {
            crate::http_cache::CachePolicy::immutable(
                proof,
                tenant,
                subject(&scope, h, tenant, &version),
            )
        });
    crate::http_cache::write(&caching, &mut out);
    if is_asset && policy.font {
        out.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    let matches = request
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    if matches {
        return Ok((StatusCode::NOT_MODIFIED, out).into_response());
    }
    out.insert(header::CONTENT_TYPE, value(&policy.content_type));
    out.insert(header::CONTENT_DISPOSITION, value(&policy.disposition));

    let asked = request.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, range) = match serve::range(asked, meta.size) {
        Ranged::Whole => (StatusCode::OK, None),
        Ranged::Part(r) => (StatusCode::PARTIAL_CONTENT, Some(r)),
        Ranged::Unsatisfiable => {
            out.insert(
                header::CONTENT_RANGE,
                value(&format!("bytes */{}", meta.size)),
            );
            return Ok((StatusCode::RANGE_NOT_SATISFIABLE, out).into_response());
        }
    };
    let reader = blobs.read(&key, range).await.map_err(ApiError::internal)?;
    let length = reader.range.end - reader.range.start;
    out.insert(header::CONTENT_LENGTH, value(&length.to_string()));
    if status == StatusCode::PARTIAL_CONTENT {
        out.insert(
            header::CONTENT_RANGE,
            value(&format!(
                "bytes {}-{}/{}",
                reader.range.start,
                reader.range.end.saturating_sub(1),
                reader.size
            )),
        );
    }
    let body = Body::from_stream(reader.stream.map_err(std::io::Error::other));
    Ok((status, out, body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0129 §2: a site asset's title is a File title in its normal form.
    #[test]
    fn a_site_assets_title_is_a_file_title() {
        let text = |s: &str| asset_title(s).map(|t| t.text().to_string());
        assert_eq!(text("File:Site_logo.png").as_deref(), Some("Site logo.png"));
        assert_eq!(text("Site logo.png").as_deref(), Some("Site logo.png"));
        assert_eq!(
            text("file:site  logo.png").as_deref(),
            Some("Site logo.png")
        );
        assert_eq!(text("Help:Logo.png").as_deref(), Some("Help:Logo.png"));
        assert_eq!(text("File:"), None);
        assert_eq!(asset_title("x.png").map(|t| t.namespace()), Some(NS_FILE));
    }

    // 12 §4.4 (0039 A24): a version is tagged by its record, its page and its tenant,
    // beside its bytes and its file.
    #[test]
    fn a_version_carries_its_records_pages_and_tenants_tags() {
        let scope = Scope::tenant("lb").unwrap();
        let version = Version {
            page_id: 42,
            partition: scatter_log_postgres::ids::partition_to_db(7),
            offset: 9,
            revid: None,
            action: None,
            sha256: None,
            sha1: None,
            size: None,
            mime: None,
            media_type: None,
            width: None,
            height: None,
            pages: None,
            duration: None,
            visibility: 0,
            time: None,
            actor_key: None,
            comment: None,
        };
        let proof = crate::http_cache::open_get().unwrap();
        let written = crate::http_cache::CachePolicy::immutable(
            proof,
            "lb",
            subject(&scope, "ab", "lb", &version),
        )
        .headers(triplespace_cache_control::Proxy::purged(
            crate::http_cache::S_MAXAGE,
        ));
        let mut tags: Vec<&str> = written.cache_tag.as_deref().unwrap().split(", ").collect();
        tags.sort_unstable();
        assert_eq!(
            tags,
            [
                "blob:lb:ab",
                "file:lb:42",
                "page:42",
                "record:7:9",
                "tenant:lb"
            ]
        );
    }
}
