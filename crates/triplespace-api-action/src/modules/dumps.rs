//! `{base}/dumps/`: the tenant's dumps as `triplespace dump` wrote them under `dumps.dir`
//! (02 §4.1; 17 §1.1; 0013 A78). The Wikibase-compatible dump and the local-graph source
//! dump of each snapshot are one directory, `{dumps.dir}/{tenant}/{name}/`, with its
//! `manifest.json`:
//!
//! - `GET /dumps/` lists the dumps, newest first, each by its manifest;
//! - `GET /dumps/{name}/{file}` serves a file of one, and `latest` names the newest;
//! - `GET /dumps/local/` and `GET /dumps/local/{name}/{file}` are the same restricted to
//!   the local-graph source dump, where a `stream` or `verified` reader looks (17 §1.1);
//! - `GET /dumps/local/bundle/` lists the public bundles of the `local` partition, newest
//!   first; `GET /dumps/local/bundle/{name}/` lists one bundle's files, and
//!   `GET /dumps/local/bundle/{name}/{*path}` serves one, the tree a `verified` reader
//!   bootstraps from and `triplespace verify` checks (0103 §1; 0013 A81).
//!
//! A dump holds what an anonymous reader may read, so a tenant an anonymous reader may not
//! read serves none, whatever was written while it was public (09 §4.7; 02 §6.4). Without
//! `dumps.dir` the routes are 404. A dump taken while something since suppressed was
//! public is withdrawn: it is not listed, `latest` passes over it, and its files are 404
//! (09 §9.7; 0118 A6).

use std::path::{Path as FsPath, PathBuf};

use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::app::App;
use crate::forwarded::Origin;
use crate::tenant;

fn plain(status: StatusCode, text: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        format!("{text}\n"),
    )
        .into_response()
}

fn not_found() -> Response {
    plain(StatusCode::NOT_FOUND, "no such dump")
}

/// A tenant's dumps as they are served: the directory, and the dumps a suppression
/// withdrew.
struct Dumps {
    dir: PathBuf,
    withdrawn: triplespace_rdf::Withdrawn,
}

impl Dumps {
    /// The names of the dumps served, oldest first.
    fn names(&self) -> Vec<String> {
        let mut names = triplespace_rdf::list(&self.dir).unwrap_or_default();
        names.retain(|n| !self.withdrawn.holds(n));
        names
    }

    /// A dump's name, `latest` resolving to the newest served; `None` for a name that is
    /// not a dump's or that is withdrawn.
    fn name(&self, name: &str) -> Option<String> {
        if name == "latest" {
            self.names().pop()
        } else if triplespace_rdf::is_dump_name(name) && !self.withdrawn.holds(name) {
            Some(name.to_string())
        } else {
            None
        }
    }
}

/// The tenant's dumps, if the instance has dumps and an anonymous reader may read the
/// tenant.
async fn tenant_dir(app: &App, origin: &Origin, headers: &HeaderMap) -> Result<Dumps, Response> {
    let Some(root) = app.dumps_dir() else {
        return Err(not_found());
    };
    let client = crate::lease::get(app.pool())
        .await
        .map_err(|e| plain(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    let tenant = match tenant::resolve(app, &**client, origin, headers).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return Err(plain(
                StatusCode::MISDIRECTED_REQUEST,
                "not a tenant of this instance",
            ));
        }
        Err(e) => return Err(plain(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())),
    };
    let anonymous = crate::auth::Caller::resolve(&**client, &tenant.slug, &HeaderMap::new())
        .await
        .map_err(|e| plain(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    let readable = triplespace_projections::acl_read::tenant_readable(
        &**client,
        &tenant.slug,
        &anonymous.effective,
        scatter_actors::Timestamp(crate::edit::now_micros()),
    )
    .await
    .map_err(|e| plain(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    if !readable {
        return Err(not_found());
    }
    let dir = root.join(&tenant.slug);
    let withdrawn = triplespace_rdf::Withdrawn::read(&**client, &tenant.slug, &dir)
        .await
        .map_err(|e| plain(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    Ok(Dumps { dir, withdrawn })
}

fn manifest(dir: &FsPath, name: &str) -> Option<Value> {
    let text = std::fs::read_to_string(dir.join(name).join("manifest.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// The manifests, newest first, with each file given its URL; `local` keeps only the
/// local-graph source dump's files.
fn index(d: &Dumps, local: bool) -> Value {
    let dir = d.dir.as_path();
    let mut names = d.names();
    names.reverse();
    let prefix = if local { "/dumps/local" } else { "/dumps" };
    let dumps: Vec<Value> = names
        .iter()
        .filter_map(|name| {
            let mut m = manifest(dir, name)?;
            if let Some(files) = m.get_mut("files").and_then(Value::as_array_mut) {
                files.retain(|f| !local || f["product"] == "local");
                for f in files.iter_mut() {
                    let file = f["name"].as_str().unwrap_or_default().to_string();
                    f["url"] = json!(format!("{prefix}/{name}/{file}"));
                }
            }
            m["manifest"] = json!(format!("{prefix}/{name}/manifest.json"));
            Some(m)
        })
        .collect();
    json!({ "dumps": dumps })
}

fn json_response(v: &Value) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        v.to_string(),
    )
        .into_response()
}

/// A file of a dump: `manifest.json`, or one the manifest lists (of the local product
/// only, under `/dumps/local/`).
async fn file(d: &Dumps, name: &str, file: &str, local: bool) -> Response {
    let dir = d.dir.as_path();
    let by_name = name != "latest";
    let Some(name) = d.name(name) else {
        return not_found();
    };
    let Some(m) = manifest(dir, &name) else {
        return not_found();
    };
    let listed = m["files"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["name"] == file && (!local || f["product"] == "local"))
        .cloned();
    let (content_type, sha) = match (file, &listed) {
        ("manifest.json", _) => ("application/json; charset=utf-8", None),
        (_, Some(f)) => ("application/gzip", f["sha256"].as_str().map(str::to_string)),
        _ => return not_found(),
    };
    let path = dir.join(&name).join(file);
    let Ok(f) = tokio::fs::File::open(&path).await else {
        return not_found();
    };
    let len = f.metadata().await.map(|m| m.len()).ok();
    let mut response = Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(f)));
    let headers = response.headers_mut();
    if let Ok(v) = content_type.parse() {
        headers.insert(header::CONTENT_TYPE, v);
    }
    if let Some(len) = len {
        headers.insert(header::CONTENT_LENGTH, len.into());
    }
    if let Some(sha) = sha
        && let Ok(v) = format!("\"{sha}\"").parse()
    {
        headers.insert(header::ETAG, v);
    }
    cached(headers, &name, by_name && file != "manifest.json");
    response
}

/// Writes the caching of a served file of the dump `name`
/// ([`crate::http_cache::CachePolicy::dump`]). A dump never changes once written, but it
/// may be withdrawn (09 §9.7), so a file asked for by its dump's name is kept long only
/// by a proxy that is sent the purge of the dump's tag, which every file carries (0118
/// A28); `latest` names another dump after the next one is written, so what is asked for
/// through it is kept only briefly, as a manifest is. A dump is served to anyone alike.
fn cached(headers: &mut axum::http::HeaderMap, name: &str, named: bool) {
    use crate::http_cache::{CachePolicy, open_get, tenant, write};
    let policy = open_get().map_or_else(CachePolicy::private, |proof| {
        CachePolicy::dump(proof, &tenant(), name, named)
    });
    write(&policy, headers);
}

/// `GET /dumps/`.
pub async fn list(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
) -> Response {
    match tenant_dir(&app, &origin, &headers).await {
        Ok(dir) => json_response(&index(&dir, false)),
        Err(r) => r,
    }
}

/// `GET /dumps/local/`.
pub async fn list_local(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
) -> Response {
    match tenant_dir(&app, &origin, &headers).await {
        Ok(dir) => json_response(&index(&dir, true)),
        Err(r) => r,
    }
}

/// `GET /dumps/{name}/{file}`.
pub async fn get(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((name, f)): Path<(String, String)>,
) -> Response {
    match tenant_dir(&app, &origin, &headers).await {
        Ok(dir) => file(&dir, &name, &f, false).await,
        Err(r) => r,
    }
}

/// `GET /dumps/local/{name}/{file}`.
pub async fn get_local(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((name, f)): Path<(String, String)>,
) -> Response {
    match tenant_dir(&app, &origin, &headers).await {
        Ok(dir) => file(&dir, &name, &f, true).await,
        Err(r) => r,
    }
}

/// The dumps that carry a public bundle, newest first, each by its manifest's `bundle`.
fn bundle_index(d: &Dumps) -> Value {
    let dir = d.dir.as_path();
    let mut names = d.names();
    names.reverse();
    let bundles: Vec<Value> = names
        .iter()
        .filter_map(|name| {
            let m = manifest(dir, name)?;
            let mut b = m.get("bundle")?.clone();
            if b.is_null() {
                return None;
            }
            b["name"] = json!(name);
            b["taken"] = m["taken"].clone();
            b["url"] = json!(format!("/dumps/local/bundle/{name}/"));
            Some(b)
        })
        .collect();
    json!({ "bundles": bundles })
}

/// A path inside a bundle, segment by segment: letters, digits, `.`, `_` and `-`, never
/// `.` or `..` alone, so that nothing outside the bundle can be named.
fn bundle_path(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for seg in path.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return None;
        }
        out.push(seg);
    }
    Some(out)
}

/// Every file of a bundle, as paths relative to it.
fn bundle_files(root: &FsPath) -> Vec<String> {
    fn walk(root: &FsPath, dir: &FsPath, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// `GET /dumps/local/bundle/`.
pub async fn list_bundles(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
) -> Response {
    match tenant_dir(&app, &origin, &headers).await {
        Ok(dir) => json_response(&bundle_index(&dir)),
        Err(r) => r,
    }
}

/// `GET /dumps/local/bundle/{name}/`: the bundle's files.
pub async fn bundle_listing(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let dir = match tenant_dir(&app, &origin, &headers).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let Some(name) = dir.name(&name) else {
        return not_found();
    };
    let root = dir.dir.join(&name).join("bundle");
    if !root.join("bundle.cbor").exists() {
        return not_found();
    }
    let files: Vec<Value> = bundle_files(&root)
        .into_iter()
        .map(|f| json!({"path": f, "url": format!("/dumps/local/bundle/{name}/{f}")}))
        .collect();
    json_response(&json!({ "name": name, "files": files }))
}

/// `GET /dumps/local/bundle/{name}/{*path}`: one file of a bundle.
pub async fn bundle_file(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((name, path)): Path<(String, String)>,
) -> Response {
    let dir = match tenant_dir(&app, &origin, &headers).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let by_name = name != "latest";
    let (Some(name), Some(rel)) = (dir.name(&name), bundle_path(&path)) else {
        return not_found();
    };
    let file = dir.dir.join(&name).join("bundle").join(&rel);
    let Ok(f) = tokio::fs::File::open(&file).await else {
        return not_found();
    };
    let len = f
        .metadata()
        .await
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map(|m| m.len());
    let Some(len) = len else {
        return not_found();
    };
    let content_type = match rel.extension().and_then(|e| e.to_str()) {
        Some("cbor") => "application/cbor",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    let mut response = Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(f)));
    let h = response.headers_mut();
    if let Ok(v) = content_type.parse() {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::CONTENT_LENGTH, len.into());
    cached(h, &name, by_name);
    response
}
