//! Uploads over the Action API (0039 §17; 12 §3.1–3.2) against a real database named by
//! `TRIPLESPACE_TEST_DATABASE_URL` and a blob store in a temporary directory; vacuous
//! without the database.

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode as ServerMode, router_with};
use triplespace_cli::instance;

const DB: &str = "tsuploadapi_test";
const TENANT: &str = "wiki";
const HOST: &str = "wiki.example";
mod common;

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

/// A new, empty database; `None` where no test database is named.
async fn empty_database(name: &str) -> Option<String> {
    let admin = admin_config()?;
    let (client, connection) = admin.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await;
    client
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(name);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{name}"))
}

/// Where the blob store at `root` keeps the tenant's file of this hash.
fn object(root: &std::path::Path, hash: &str) -> PathBuf {
    root.join(TENANT)
        .join("sha256")
        .join(&hash[0..2])
        .join(&hash[2..4])
        .join(hash)
}

async fn setup(name: &str) -> Option<(String, PathBuf, PathBuf)> {
    let database = empty_database(name).await?;
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("blobs")).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    let key_file = dir.join("triplespace.key");
    instance::run(instance::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec![],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    Some((database, key_file, dir.join("blobs")))
}

async fn site(database: &str, key_file: &std::path::Path, blobs: &std::path::Path) -> Router {
    site_app(database, key_file, blobs).await.1
}

async fn site_app(
    database: &str,
    key_file: &std::path::Path,
    blobs: &std::path::Path,
) -> (App, Router) {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let signing = triplespace_cli::common::signing_key(key_file).unwrap();
    let app = App::new(
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&signing.to_bytes()),
        ServerConfig {
            mode: ServerMode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm,
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    app.set_blobs(scatter_blob::BlobStore::filesystem(blobs).unwrap());
    (
        app.clone(),
        router_with(app, triplespace_api_rest::routes()),
    )
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

struct Browser {
    router: Router,
    cookie: Option<String>,
}

impl Browser {
    async fn send(&mut self, method: &str, path: &str, body: Option<(String, Vec<u8>)>) -> Value {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("https://{HOST}"));
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match body {
            Some((ct, b)) => req
                .header(header::CONTENT_TYPE, ct)
                .body(Body::from(b))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let r = self.router.clone().oneshot(req).await.unwrap();
        for sc in r.headers().get_all(header::SET_COOKIE) {
            if let Some(v) = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
            {
                self.cookie = (!v.is_empty()).then(|| v.to_string());
            }
        }
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    /// A request answered raw: the status, the headers and the body's bytes.
    async fn raw(
        &mut self,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        body: Option<Value>,
    ) -> (axum::http::StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("https://{HOST}"));
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b.to_string()))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let r = self.router.clone().oneshot(req).await.unwrap();
        let (status, headers) = (r.status(), r.headers().clone());
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (status, headers, bytes.to_vec())
    }

    /// A page of the site, as HTML.
    async fn page(&mut self, path: &str) -> String {
        let (status, _, body) = self.raw("GET", path, &[], None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{path}");
        String::from_utf8_lossy(&body).into_owned()
    }

    /// A form posted to the site: the status and the body.
    async fn form(&mut self, path: &str, body: String) -> (axum::http::StatusCode, String) {
        let mut req = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("https://{HOST}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let r = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn api(&mut self, query: &str) -> Value {
        self.send(
            "GET",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            None,
        )
        .await
    }

    async fn post_api(&mut self, query: &str, form: &str) -> Value {
        self.send(
            "POST",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            Some((
                "application/x-www-form-urlencoded".into(),
                form.as_bytes().to_vec(),
            )),
        )
        .await
    }

    /// `action={action}` as a multipart post: the fields, then the bytes as `file`.
    async fn multipart(
        &mut self,
        action: &str,
        fields: &[(&str, &str)],
        file: Option<&[u8]>,
    ) -> Value {
        const B: &str = "----triplespace-upload-test";
        let mut body = Vec::new();
        for (k, v) in fields {
            body.extend_from_slice(
                format!("--{B}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                    .as_bytes(),
            );
        }
        if let Some(f) = file {
            body.extend_from_slice(
                format!("--{B}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"upload.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n")
                    .as_bytes(),
            );
            body.extend_from_slice(f);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{B}--\r\n").as_bytes());
        self.send(
            "POST",
            &format!("/w/api.php?action={action}&format=json&formatversion=2"),
            Some((format!("multipart/form-data; boundary={B}"), body)),
        )
        .await
    }

    async fn login(&mut self, name: &str, password: &str) {
        let token =
            self.api("action=query&meta=tokens&type=login").await["query"]["tokens"]["logintoken"]
                .as_str()
                .unwrap()
                .to_string();
        let r = self
            .post_api(
                "action=clientlogin",
                &format!(
                    "username={}&password={}&logintoken={}&loginreturnurl=https://{HOST}/",
                    enc(name),
                    enc(password),
                    enc(&token)
                ),
            )
            .await;
        assert_eq!(r["clientlogin"]["status"], "PASS", "{r}");
    }

    async fn csrf(&mut self) -> String {
        self.api("action=query&meta=tokens&type=csrf").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

fn png(fill: u8) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    b.extend_from_slice(&[0, 0, 0, 32, 0, 0, 0, 16, 8, 6, 0, 0, 0]);
    b.extend_from_slice(&[fill; 40]);
    b
}

const II: &str = "action=query&prop=imageinfo&titles=File:Logo.png\
                  &iiprop=timestamp|user|comment|url|size|sha1|sha256|mime|mediatype|archivename";

// 0039 §17: `action=upload`, `action=filerevert` and `prop=imageinfo`; 0039 §5: the
// stash, the checks and the warnings; 0039 §2: the page's `create` with the first upload.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_file_is_uploaded_overwritten_and_reverted() {
    let Some((database, key_file, blobs)) = setup(DB).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let router = site(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router: router.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let (first, second) = (png(1), png(2));
    let sha = |b: &[u8]| scatter_blob::Sha256::of(b).hex();

    // A reader who is not logged in may not upload.
    let mut anon = Browser {
        router: router.clone(),
        cookie: None,
    };
    let anon_token = anon.csrf().await;
    let r = anon
        .multipart(
            "upload",
            &[("filename", "Logo.png"), ("token", &anon_token)],
            Some(&first),
        )
        .await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");

    // The first upload creates the page with its text, and the version.
    let r = owner
        .multipart(
            "upload",
            &[
                ("filename", "File:Logo.png"),
                ("comment", "The logo"),
                ("text", "The site's logo."),
                ("token", &token),
            ],
            Some(&first),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    assert_eq!(r["upload"]["filename"], "Logo.png");
    assert_eq!(r["upload"]["imageinfo"]["sha256"], sha(&first));
    assert_eq!(r["upload"]["imageinfo"]["width"], 32);
    let r = owner.api(II).await;
    let page = &r["query"]["pages"][0];
    assert_eq!(page["title"], "File:Logo.png", "{r}");
    assert_eq!(page["imagerepository"], "local");
    let ii = &page["imageinfo"][0];
    assert_eq!(ii["user"], "Owner", "{r}");
    assert_eq!(ii["comment"], "The logo");
    assert_eq!(ii["mime"], "image/png");
    assert_eq!(ii["mediatype"], "BITMAP");
    assert_eq!(ii["size"], first.len());
    assert_eq!(
        ii["url"],
        format!("https://{HOST}/media/file/{}/Logo.png", sha(&first))
    );
    assert!(ii.get("archivename").is_none());
    let text = owner
        .api("action=query&prop=revisions&rvprop=content&rvslots=main&titles=File:Logo.png")
        .await;
    assert_eq!(
        text["query"]["pages"][0]["revisions"][0]["slots"]["main"]["content"], "The site's logo.",
        "{text}"
    );
    let stored = blobs
        .join(TENANT)
        .join("sha256")
        .join(&sha(&first)[0..2])
        .join(&sha(&first)[2..4])
        .join(sha(&first));
    assert_eq!(std::fs::read(&stored).unwrap(), first);

    // The same bytes again are refused; other bytes stop at a warning with a file key.
    let r = owner
        .multipart(
            "upload",
            &[("filename", "Logo.png"), ("token", &token)],
            Some(&first),
        )
        .await;
    assert_eq!(r["error"]["code"], "fileexists-no-change", "{r}");
    let r = owner
        .multipart(
            "upload",
            &[("filename", "Logo.png"), ("token", &token)],
            Some(&second),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Warnings", "{r}");
    assert_eq!(r["upload"]["warnings"]["exists"], "Logo.png");
    let key = r["upload"]["filekey"].as_str().unwrap().to_string();
    // Another caller's file key names nothing.
    let r = anon
        .multipart(
            "upload",
            &[
                ("filename", "Logo.png"),
                ("filekey", &key),
                ("token", &anon_token),
            ],
            None,
        )
        .await;
    assert!(r["error"]["code"].is_string(), "{r}");
    let r = owner
        .multipart(
            "upload",
            &[
                ("filename", "Logo.png"),
                ("filekey", &key),
                ("ignorewarnings", "1"),
                ("comment", "A new logo"),
                ("token", &token),
            ],
            None,
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    assert_eq!(r["upload"]["imageinfo"]["sha256"], sha(&second));
    // The key is spent.
    let r = owner
        .multipart(
            "upload",
            &[
                ("filename", "Other.png"),
                ("filekey", &key),
                ("token", &token),
            ],
            None,
        )
        .await;
    assert_eq!(r["error"]["code"], "stashfailed", "{r}");

    // Both versions, newest first; the older has its archive name.
    let r = owner.api(&format!("{II}&iilimit=5")).await;
    let list = r["query"]["pages"][0]["imageinfo"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{r}");
    assert_eq!(list[0]["sha256"], sha(&second));
    assert_eq!(list[0]["comment"], "A new logo");
    assert_eq!(list[1]["sha256"], sha(&first));
    let archive = list[1]["archivename"].as_str().unwrap().to_string();
    assert!(archive.ends_with("!Logo.png"), "{archive}");

    // A revert writes a third version with the first one's bytes, and stores none.
    let r = owner
        .post_api(
            "action=filerevert",
            &format!(
                "filename=Logo.png&archivename={}&comment=Back&token={}",
                enc(&archive),
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["filerevert"]["result"], "Success", "{r}");
    let r = owner.api(&format!("{II}&iilimit=5")).await;
    let list = r["query"]["pages"][0]["imageinfo"].as_array().unwrap();
    assert_eq!(list.len(), 3, "{r}");
    assert_eq!(list[0]["sha256"], sha(&first));
    assert_eq!(list[0]["comment"], "Back");
    let r = owner
        .post_api(
            "action=filerevert",
            &format!(
                "filename=Logo.png&archivename=20010101000000!Logo.png&token={}",
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["error"]["code"], "filerevert-badversion", "{r}");

    // The REST route answers with the current version in MediaWiki REST's shape.
    for path in [
        "/w/rest.php/triplespace/v0/file/Logo.png",
        "/w/rest.php/triplespace/v0/file/File:Logo.png",
    ] {
        let r = owner.send("GET", path, None).await;
        assert_eq!(r["title"], "Logo.png", "{path}: {r}");
        assert_eq!(r["latest"]["user"]["name"], "Owner");
        assert_eq!(r["original"]["mediatype"], "BITMAP");
        assert_eq!(r["original"]["width"], 32);
        assert_eq!(
            r["original"]["url"],
            format!("https://{HOST}/media/file/{}/Logo.png", sha(&first))
        );
        assert_eq!(r["preferred"], r["original"]);
    }
    let r = owner
        .send("GET", "/w/rest.php/triplespace/v0/file/Nothing.png", None)
        .await;
    assert_eq!(r["code"], "ts-no-file", "{r}");

    // A stash, then a publish under a name; a duplicate of another file is a warning.
    let r = owner
        .multipart(
            "upload",
            &[("filename", "Draft.png"), ("stash", "1"), ("token", &token)],
            Some(&first),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Warnings", "{r}");
    assert_eq!(r["upload"]["warnings"]["duplicate"][0], "Logo.png");
    let key = r["upload"]["filekey"].as_str().unwrap().to_string();
    let r = owner
        .multipart(
            "upload",
            &[
                ("filename", "copy of logo.png"),
                ("filekey", &key),
                ("ignorewarnings", "1"),
                ("token", &token),
            ],
            None,
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    assert_eq!(r["upload"]["filename"], "Copy_of_logo.png");

    // The checks refuse a file, and nothing of it is kept.
    for (name, bytes, code) in [
        ("Page.html", b"<html>".to_vec(), "filetype-banned"),
        ("Logo.gif", png(3), "filetype-mime-mismatch"),
        ("Bad|name.png", png(3), "illegal-filename"),
    ] {
        let r = owner
            .multipart(
                "upload",
                &[("filename", name), ("token", &token)],
                Some(&bytes),
            )
            .await;
        assert_eq!(r["error"]["code"], code, "{name}: {r}");
    }
    let client = triplespace_cli::common::connect(&database).await.unwrap();
    let stashed: i64 = client
        .query_one("SELECT count(*) FROM ops.upload_stash", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(stashed, 0);
    let counted: (i64, i64) = {
        let row = client
            .query_one(
                "SELECT refs::bigint, readable_refs::bigint FROM view.blob WHERE sha256 = $1",
                &[&sha(&first)],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    // `Logo.png` twice (the upload and the revert) and the copy.
    assert_eq!(counted, (3, 3));
}

// 0039 §7: the media base serves a version after the access check, with its headers,
// ranges and validators; 0085 §8: a site asset is public while a setting names it.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn files_and_site_assets_are_served() {
    use axum::http::StatusCode;
    let Some((database, key_file, blobs)) = setup("tsmediaserve_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let router = site(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router: router.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let mut anon = Browser {
        router: router.clone(),
        cookie: None,
    };
    let bytes = png(7);
    let sha256 = scatter_blob::Sha256::of(&bytes).hex();
    let sha1 = scatter_blob::Sha1::of(&bytes).hex();
    let other = png(8);
    for (name, b) in [("Logo.png", &bytes), ("Other.png", &other)] {
        let r = owner
            .multipart("upload", &[("filename", name), ("token", &token)], Some(b))
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
    }
    let head = |h: &axum::http::HeaderMap, name: &str| {
        h.get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };

    // The original, to anyone: the bytes and the headers of 12 §4.4.
    let path = format!("/media/file/{sha256}/Logo.png");
    let (status, h, body) = anon.raw("GET", &path, &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
    assert_eq!(head(&h, "content-type"), "image/png");
    assert_eq!(head(&h, "x-content-type-options"), "nosniff");
    assert_eq!(head(&h, "cross-origin-resource-policy"), "cross-origin");
    assert!(head(&h, "content-security-policy").ends_with("sandbox"));
    assert!(head(&h, "content-disposition").starts_with("inline; filename=\"Logo.png\""));
    // 0127 §1 (A10): with no purge address set, a proxy keeps the bytes as long as any
    // other answer; the thirty days are given only where it is purged.
    assert_eq!(
        head(&h, "cache-control"),
        "public, max-age=86400, s-maxage=60"
    );
    assert_eq!(head(&h, "etag"), format!("\"{sha256}\""));
    // 0127 A5: the one writer's form, the tags in the order of their text.
    assert!(head(&h, "cache-tag").starts_with(&format!("blob:{TENANT}:{sha256}, file:{TENANT}:")));
    // 12 §4.4 (0039 A24): the page's and the tenant's tags too, which hiding or deleting
    // the file and making the wiki private purge.
    let tags = head(&h, "cache-tag").replace(", ", ",");
    let page_tag = tags
        .split(',')
        .find_map(|t| t.strip_prefix(&format!("file:{TENANT}:")))
        .map(|id| format!("page:{id}"))
        .unwrap();
    assert!(tags.split(',').any(|t| t == page_tag), "{tags}");
    assert!(
        tags.split(',').any(|t| t == format!("tenant:{TENANT}")),
        "{tags}"
    );
    assert_eq!(head(&h, "content-length"), bytes.len().to_string());
    // What a session opened stays in its own cache.
    let (_, h, _) = owner.raw("GET", &path, &[], None).await;
    assert_eq!(head(&h, "cache-control"), "private, max-age=86400");

    // A range, a validator, and what is not there.
    let (status, h, body) = anon
        .raw("GET", &path, &[("range", "bytes=1-3")], None)
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, b"PNG");
    assert_eq!(
        head(&h, "content-range"),
        format!("bytes 1-3/{}", bytes.len())
    );
    let (status, _, _) = anon
        .raw("GET", &path, &[("range", "bytes=9999-")], None)
        .await;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    let etag = format!("\"{sha256}\"");
    let (status, _, body) = anon
        .raw("GET", &path, &[("if-none-match", &etag)], None)
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    for missing in [
        format!("/media/file/{}/Logo.png", "0".repeat(64)),
        "/media/file/nothex/Logo.png".to_string(),
    ] {
        let (status, _, _) = anon.raw("GET", &missing, &[], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    }

    // A site asset: named by a setting, with the version pinned by its SHA-1.
    let rest = "/w/rest.php/triplespace/v0/settings";
    let bad = serde_json::json!({
        "set": {"site.logo": {"title": "File:Logo.png", "sha1": "0".repeat(40)}},
        "token": token,
    });
    let (status, _, body) = owner.raw("PATCH", rest, &[], Some(bad)).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(String::from_utf8_lossy(&body).contains("ts-invalid-setting"));
    // The icon takes PNG, ICO or SVG; the logo's version is of a listed type.
    let good = serde_json::json!({
        "set": {"site.logo": {"title": "File:Logo.png", "sha1": sha1}},
        "token": token,
    });
    let (status, _, body) = owner.raw("PATCH", rest, &[], Some(good)).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    // 0129 A9: the title written another way names the same file.
    let respelled = serde_json::json!({
        "set": {"site.logo": {"title": "file:logo.png", "sha1": sha1}},
        "token": token,
    });
    let (status, _, body) = owner.raw("PATCH", rest, &[], Some(respelled)).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let info = anon.api("action=query&meta=siteinfo&siprop=general").await;
    let general = &info["query"]["general"];
    assert_eq!(
        general["logo"],
        format!("https://{HOST}/media/asset/{sha256}/Logo.png"),
        "{info}"
    );
    assert_eq!(general["uploadsenabled"], true);
    assert!(general.get("favicon").is_none());
    let asset = format!("/media/asset/{sha256}/Logo.png");
    let (status, h, body) = anon.raw("GET", &asset, &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
    assert_eq!(
        head(&h, "content-security-policy"),
        "default-src 'none'; style-src 'unsafe-inline'"
    );

    // A deleted file is served to no one from the file route, and its setting resolves
    // as unset, so the asset route and `siteinfo` stop naming it (12 §4.5).
    let other_sha = scatter_blob::Sha256::of(&other).hex();
    for title in ["File:Logo.png", "File:Other.png"] {
        let r = owner
            .post_api(
                "action=delete",
                &format!("title={title}&reason=test&token={}", enc(&token)),
            )
            .await;
        assert!(r["error"].is_null(), "{r}");
    }
    for gone in [
        path,
        asset,
        format!("/media/file/{other_sha}/Other.png"),
        format!("/media/asset/{other_sha}/Other.png"),
    ] {
        for who in [&mut anon, &mut owner] {
            let (status, _, _) = who.raw("GET", &gone, &[], None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{gone}");
        }
    }
    let info = anon.api("action=query&meta=siteinfo&siprop=general").await;
    assert!(info["query"]["general"].get("logo").is_none(), "{info}");
}

// 12 §5.2, §5.3 (0039 A23): erasing a version's upload record takes its bytes out of the
// file tables: the media route and `prop=imageinfo` no longer find them, the version keeps
// its place in the history, and a hash no version names any more is queued for deletion.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_erased_version_is_served_to_no_one() {
    use axum::http::StatusCode;
    let Some((database, key_file, blobs)) = setup("tsuploaderase_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let router = site(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router: router.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let mut anon = Browser {
        router: router.clone(),
        cookie: None,
    };
    let (first, second) = (png(21), png(22));
    let sha = |b: &[u8]| scatter_blob::Sha256::of(b).hex();
    for (bytes, comment) in [(&first, "A libellous logo"), (&second, "A new logo")] {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", "Logo.png"),
                    ("comment", comment),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(bytes),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
    }
    let old = format!("/media/file/{}/Logo.png", sha(&first));
    let (status, _, _) = anon.raw("GET", &old, &[], None).await;
    assert_eq!(status, StatusCode::OK, "the old version is served before");

    let (db, connection) = tokio_postgres::connect(&database, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let row = db
        .query_one(
            "SELECT partition, \"offset\" FROM view.file_version
              WHERE tenant = $1 AND sha256 = $2",
            &[&TENANT, &sha(&first)],
        )
        .await
        .unwrap();
    let partition = scatter_log_postgres::ids::partition_from_db(row.get::<_, i64>(0));
    let offset: i64 = row.get(1);
    let (status, _, body) = owner
        .raw(
            "POST",
            &format!("/w/rest.php/triplespace/v0/record/{partition}/{offset}/erase"),
            &[],
            Some(serde_json::json!({
                "reason": "legal", "authority": "court:7", "token": token,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let erased: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        erased["erased"]["parts"],
        serde_json::json!(["content", "comment", "attestation"]),
        "{erased}"
    );

    // The bytes are served to no one, and the history keeps the version without them.
    for who in [&mut anon, &mut owner] {
        let (status, _, _) = who.raw("GET", &old, &[], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let history = "action=query&prop=imageinfo&titles=File:Logo.png\
                   &iiprop=sha256|url|comment|user&iilimit=10";
    let r = owner.api(history).await;
    let kept = r["query"]["pages"][0]["imageinfo"].as_array().unwrap();
    assert_eq!(kept.len(), 2, "the erased version keeps its place: {r}");
    let shown = r.to_string();
    assert!(!shown.contains(&sha(&first)), "{shown}");
    assert!(!shown.contains("A libellous logo"), "{shown}");
    assert!(
        shown.contains(&sha(&second)) || shown.contains("A new logo"),
        "{shown}"
    );
    let (status, _, _) = anon
        .raw(
            "GET",
            &format!("/media/file/{}/Logo.png", sha(&second)),
            &[],
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the current version is still served"
    );
    let queued: i64 = db
        .query_one(
            "SELECT count(*) FROM ops.blob_delete WHERE scope = $1 AND sha256 = $2",
            &[&TENANT, &sha(&first)],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        queued, 1,
        "the bytes no version names are queued for deletion"
    );
    // A hash no version names has no row, as a rebuild derives (0039 A25).
    let counted = db
        .query_opt(
            "SELECT refs FROM view.blob WHERE scope = $1 AND sha256 = $2",
            &[&TENANT, &sha(&first)],
        )
        .await
        .unwrap();
    assert!(counted.is_none());
    // 0126 §2 (A70): the file's history shows that a version was erased, as it showed the
    // version, and the activity table, which never listed the upload, does not; so a
    // rebuild gives every row as the erasure left it.
    let listed: i64 = db
        .query_one(
            "SELECT count(*) FROM view.activity
              WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3",
            &[
                &TENANT,
                &scatter_log_postgres::ids::partition_to_db(partition),
                &offset,
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(listed, 0, "an upload is no row of the activity table");
    common::rebuilds_alike(&database, TENANT).await;
    assert_eq!(owner.api(history).await, r, "after a rebuild");
}

/// A hidden field of a page's first form that has it.
fn hidden(page: &str, name: &str) -> String {
    let marker = format!("name=\"{name}\" value=\"");
    let at = page.find(&marker).unwrap_or_else(|| panic!("no {name}")) + marker.len();
    page[at..at + page[at..].find('"').unwrap()].to_string()
}

// 0085 §8: Special:WikiSettings names a site asset by its file's title; the value pins
// the version, and only "Use the newest version" moves the pin after a new upload.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_settings_form_names_and_re_pins_a_site_asset() {
    use axum::http::StatusCode;
    use triplespace_client::{Client, ServiceTransport};
    let Some((database, key_file, blobs)) = setup("tsasseteditor_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let api = site(&database, &key_file, &blobs).await;
    let router = api
        .clone()
        .fallback_service(triplespace_ui::router(Client::new(ServiceTransport::new(
            api.clone(),
        ))));
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let upload = |fill: u8| png(fill);
    let (first, second) = (upload(3), upload(4));
    let r = owner
        .multipart(
            "upload",
            &[("filename", "Logo.png"), ("token", &token)],
            Some(&first),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let logo = |v: &Value| v["query"]["general"]["logo"].as_str().map(str::to_string);
    let url = |bytes: &[u8]| {
        format!(
            "https://{HOST}/media/asset/{}/Logo.png",
            scatter_blob::Sha256::of(bytes).hex()
        )
    };

    // The page offers the title's field; with nothing named there is no box to tick.
    let page = owner.page("/wiki/Special:WikiSettings").await;
    assert!(page.contains("name=\"v.site.logo\""), "{page}");
    assert!(!page.contains("name=\"n.site.logo\""));
    // 12 §4.5; 19 §2.8: Public files, with nothing named.
    assert!(page.contains("id=\"public-files\""), "{page}");
    assert!(page.contains("the wiki has no public files"), "{page}");
    let save = |page: &str, fields: &[(&str, &str)]| {
        let mut pairs = vec![
            ("section", "site".to_string()),
            ("base", hidden(page, "base")),
            ("token", hidden(page, "token")),
            ("keys", "site.logo".to_string()),
        ];
        pairs.extend(fields.iter().map(|(k, v)| (*k, (*v).to_string())));
        pairs
            .iter()
            .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
            .collect::<Vec<_>>()
            .join("&")
    };

    // A file that is not there is refused on the row.
    let (status, body) = owner
        .form(
            "/w/index.php?title=Special:WikiSettings",
            save(&page, &[("v.site.logo", "Nothing.png")]),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.contains("There is no file named File:Nothing.png"),
        "{body}"
    );

    // The title alone, without its namespace: the current version is pinned.
    let (status, body) = owner
        .form(
            "/w/index.php?title=Special:WikiSettings",
            save(&page, &[("v.site.logo", "Logo.png")]),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    let info = owner.api("action=query&meta=siteinfo&siprop=general").await;
    assert_eq!(logo(&info), Some(url(&first)), "{info}");
    // The file is now listed as public, with the setting that names it.
    let listed = owner.page("/wiki/Special:WikiSettings").await;
    assert!(
        listed.contains("<ul class=\"ts-settings__public-files\"><li><a href=\"/wiki/File:Logo.png\">File:Logo.png</a>")
            && listed.contains("<code class=\"ts-setting__key\">site.logo</code> <span class=\"ts-setting__help\">Pinned to version"),
        "{listed}"
    );

    // A new version is uploaded. Saving the form as it stands keeps the pin.
    let r = owner
        .multipart(
            "upload",
            &[
                ("filename", "Logo.png"),
                ("ignorewarnings", "1"),
                ("token", &token),
            ],
            Some(&second),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let page = owner.page("/wiki/Special:WikiSettings").await;
    assert!(page.contains("value=\"File:Logo.png\""), "{page}");
    assert!(page.contains("name=\"n.site.logo\""));
    assert!(page.contains("Pinned to version"));
    let (status, body) = owner
        .form(
            "/w/index.php?title=Special:WikiSettings",
            save(&page, &[("v.site.logo", "File:Logo.png")]),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    let info = owner.api("action=query&meta=siteinfo&siprop=general").await;
    assert_eq!(logo(&info), Some(url(&first)), "{info}");

    // The box ticked: the pin moves to the newest version.
    let (status, body) = owner
        .form(
            "/w/index.php?title=Special:WikiSettings",
            save(
                &page,
                &[("v.site.logo", "File:Logo.png"), ("n.site.logo", "1")],
            ),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    let info = owner.api("action=query&meta=siteinfo&siprop=general").await;
    assert_eq!(logo(&info), Some(url(&second)), "{info}");
}

// 0122 §10, A8, A11; 25 §1, §5.2, §6: a credential registry takes `json` uploads, and
// serves an award's stored credential with its status, and a status list, as the bytes
// uploaded, once it has checked that an issuer of the registry signed them.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_registry_serves_its_stored_credentials() {
    use axum::http::StatusCode;
    const REST: &str = "/w/rest.php/triplespace/v0";
    let Some((database, key_file, blobs)) = setup("tscredserve_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let router = site(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router: router.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let mut anon = Browser {
        router: router.clone(),
        cookie: None,
    };
    let head = |h: &axum::http::HeaderMap, name: &str| {
        h.get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };

    // An award and the properties its roles name.
    let created = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "new=item&data={}&token={}",
                enc(r#"{"labels":{"en":{"language":"en","value":"An award"}}}"#),
                enc(&token)
            ),
        )
        .await;
    let award = created["entity"]["id"]
        .as_str()
        .expect("{created}")
        .to_string();
    let mut property = Vec::new();
    for (label, datatype) in [
        ("credential", "localMedia"),
        ("expires", "time"),
        ("revoked", "time"),
    ] {
        let data = serde_json::json!({
            "labels": {"en": {"language": "en", "value": label}},
            "datatype": datatype,
        });
        let r = owner
            .post_api(
                "action=wbeditentity",
                &format!(
                    "new=property&data={}&token={}",
                    enc(&data.to_string()),
                    enc(&token)
                ),
            )
            .await;
        property.push(
            r["entity"]["id"]
                .as_str()
                .unwrap_or_else(|| panic!("{r}"))
                .to_string(),
        );
    }
    let (p_credential, p_expires, p_revoked) = (&property[0], &property[1], &property[2]);

    // A wiki that is no registry takes no JSON and serves no credential.
    // An issuer: a subsidiary with a signing key. The registry's own documents are
    // signed with it, here as the issuer command will.
    let seed = [11; 32];
    let public = ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .to_bytes();
    let key_url = format!(
        "https://{HOST}{REST}/credential/key/{}",
        scatter_zbase32::KeyId::of(&public)
    );
    // 25 §6 (0122 A22): a proof made by a clock that is behind the time the log gives the
    // key's registration, below.
    let made = triplespace_api_action::entity_json::iso8601(
        u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_micros(),
        )
        .unwrap(),
    );
    let made = made.as_str();
    let (status, _, body) = owner
        .raw(
            "POST",
            &format!("{REST}/account/subsidiaries"),
            &[],
            Some(serde_json::json!({"name": "Issuer", "token": token})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let (status, _, body) = owner
        .raw(
            "POST",
            &format!("{REST}/account/subsidiaries/Issuer/signing-keys"),
            &[],
            Some(serde_json::json!({
                "public_key": base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD,
                    public
                ),
                "token": token,
            })),
        )
        .await;
    assert!(status.is_success(), "{}", String::from_utf8_lossy(&body));
    let name = format!("Credential {award}.json");
    let unsigned = serde_json::json!({
        "@context": [
            "https://www.w3.org/ns/credentials/v2",
            "https://purl.imsglobal.org/spec/ob/v3p0/context-3.0.3.json"
        ],
        "id": format!("https://{HOST}{REST}/credential/{award}"),
        "type": ["VerifiableCredential", "OpenBadgeCredential"],
        "issuer": format!("https://{HOST}{REST}/credential/issuer"),
        "validFrom": made,
        // 0128 §2; 25 §5.4: the entry the award's ID gives, without which nothing is served.
        "credentialStatus": triplespace_credentials::Position::of_award(&award)
            .unwrap()
            .entry(&triplespace_credentials::Registry {
                base: &format!("https://{HOST}{REST}"),
                name: "",
            }),
        "credentialSubject": {
            "id": format!("https://{HOST}/user/1"),
            "type": ["AchievementSubject"],
            "achievement": {
                "id": format!("https://{HOST}{REST}/credential/achievement/Q1"),
                "type": ["Achievement"],
                "name": "An achievement",
                "criteria": {"narrative": "Pass."}
            }
        }
    });
    let sign = |doc: &serde_json::Value| {
        triplespace_credentials::sign(
            doc,
            &triplespace_credentials::ProofOptions {
                created: made.to_owned(),
                verification_method: key_url.clone(),
            },
            &triplespace_credentials::Contexts::pinned(),
            &ed25519_dalek::SigningKey::from_bytes(&seed),
        )
        .unwrap()
        .to_string()
    };
    let signed = sign(&unsigned);
    let r = owner
        .multipart(
            "upload",
            &[("filename", &name), ("token", &token)],
            Some(signed.as_bytes()),
        )
        .await;
    assert!(r["error"]["code"].is_string(), "{r}");
    let path = format!("{REST}/credential/{award}");
    let (status, _, _) = anon.raw("GET", &path, &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A registry: the roles set, the credential uploaded and named by the award.
    let (_, _, body) = owner
        .raw("GET", &format!("{REST}/settings"), &[], None)
        .await;
    let base = serde_json::from_slice::<Value>(&body).unwrap()["base"].clone();
    let registry_on = serde_json::json!({
        "set": {
            "credentials.registry": true,
            "credentials.property.credential": p_credential,
            "credentials.property.expires": p_expires,
            "credentials.property.revoked": p_revoked,
        },
        "base": base,
        "token": token,
    });
    let (status, _, body) = owner
        .raw("PATCH", &format!("{REST}/settings"), &[], Some(registry_on))
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let r = owner
        .multipart(
            "upload",
            &[("filename", &name), ("token", &token)],
            Some(signed.as_bytes()),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    // An award with no credential yet has none to serve.
    let (status, _, _) = anon.raw("GET", &path, &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let claim = |property: &str, value: Value| {
        format!(
            "entity={award}&property={property}&snaktype=value&value={}&token={}",
            enc(&value.to_string()),
            enc(&token)
        )
    };
    let time = |t: &str| {
        serde_json::json!({
            "time": t, "timezone": 0, "before": 0, "after": 0, "precision": 11,
            "calendarmodel": "http://www.wikidata.org/entity/Q1985727",
        })
    };
    let r = owner
        .post_api(
            "action=wbcreateclaim",
            &claim(p_credential, Value::String(name.clone())),
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");

    // 25 §6: signed by a key that is no issuer's, the credential is not served.
    let (status, _, _) = anon.raw("GET", &path, &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let rights = owner
        .api("action=query&meta=tokens&type=userrights")
        .await["query"]["tokens"]["userrightstoken"]
        .as_str()
        .unwrap()
        .to_string();
    let r = owner
        .post_api(
            "action=userrights",
            &format!("user=Issuer&add=credential-issuer&token={}", enc(&rights)),
        )
        .await;
    assert!(r.get("error").is_none(), "{r}");

    // The bytes as uploaded, to anyone, with the award's status.
    let sha256 = scatter_blob::Sha256::of(signed.as_bytes()).hex();
    let (status, h, body) = anon.raw("GET", &path, &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, signed.as_bytes());
    assert_eq!(head(&h, "content-type"), "application/vc+ld+json");
    assert_eq!(head(&h, "credential-status"), "valid");
    assert_eq!(head(&h, "cache-control"), "public, no-cache");
    let etag = format!("\"{sha256}-valid\"");
    assert_eq!(head(&h, "etag"), etag);
    let (status, _, body) = anon
        .raw("GET", &path, &[("if-none-match", &etag)], None)
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    let (status, h, body) = anon
        .raw("GET", &format!("{path}?status=1"), &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(head(&h, "content-type").starts_with("application/json"));
    let wrapped: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(wrapped["status"], "valid");
    assert_eq!(
        wrapped["credential"],
        serde_json::from_str::<Value>(&signed).unwrap()
    );

    // An expiry that has passed, then a revocation: the status changes and the stored
    // credential does not, so the validator a client held no longer matches.
    let r = owner
        .post_api(
            "action=wbcreateclaim",
            &claim(p_expires, time("+2020-01-01T00:00:00Z")),
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let (status, h, body) = anon
        .raw("GET", &path, &[("if-none-match", &etag)], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(head(&h, "credential-status"), "expired");
    assert_eq!(body, signed.as_bytes());
    let r = owner
        .post_api(
            "action=wbcreateclaim",
            &claim(p_revoked, time("+2026-12-01T00:00:00Z")),
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let (_, h, body) = anon.raw("GET", &path, &[], None).await;
    assert_eq!(head(&h, "credential-status"), "revoked");
    assert_eq!(body, signed.as_bytes());

    // What is no award with a credential.
    for missing in ["Q999999", "P1", "Example", &format!("{award}x")] {
        let (status, _, _) = anon
            .raw("GET", &format!("{REST}/credential/{missing}"), &[], None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    }

    // 0122 A19: another award whose statement names this award's file is not served it,
    // since the credential's `id` is this award's route.
    let other = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "new=item&data={}&token={}",
                enc(r#"{"labels":{"en":{"language":"en","value":"Another award"}}}"#),
                enc(&token)
            ),
        )
        .await["entity"]["id"]
        .as_str()
        .expect("another award")
        .to_string();
    let r = owner
        .post_api(
            "action=wbcreateclaim",
            &format!(
                "entity={other}&property={p_credential}&snaktype=value&value={}&token={}",
                enc(&Value::String(name.clone()).to_string()),
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let (status, _, _) = anon
        .raw("GET", &format!("{REST}/credential/{other}"), &[], None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A status list: the newest version an issuer uploaded.
    let list = format!("{REST}/credential/status/0");
    let (status, _, _) = anon.raw("GET", &list, &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let list_of = |encoded: &str| {
        serde_json::json!({
            "@context": ["https://www.w3.org/ns/credentials/v2"],
            "id": format!("https://{HOST}{REST}/credential/status/0"),
            "type": ["VerifiableCredential", "BitstringStatusListCredential"],
            "issuer": format!("https://{HOST}{REST}/credential/issuer"),
            "validFrom": made,
            "credentialSubject": {
                "id": format!("https://{HOST}{REST}/credential/status/0#list"),
                "type": "BitstringStatusList",
                "statusPurpose": "revocation",
                "encodedList": encoded,
            }
        })
    };
    let lists = ["uH4sIAAAA", "uH4sIBBBB"].map(|encoded| sign(&list_of(encoded)));
    for version in &lists {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", "Credential status 0.json"),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(version.as_bytes()),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
        let (status, h, body) = anon.raw("GET", &list, &[], None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, version.as_bytes());
        assert_eq!(head(&h, "content-type"), "application/vc+ld+json");
        assert_eq!(head(&h, "credential-status"), "");
    }
    // 25 §6: a newer version nobody signed, or that was changed after signing, takes the
    // list out of service: nothing older is served in its place.
    let mut changed: Value = serde_json::from_str(&lists[1]).unwrap();
    changed["credentialSubject"]["encodedList"] = serde_json::json!("uH4sICCCC");
    for bad in [list_of("uH4sIDDDD").to_string(), changed.to_string()] {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", "Credential status 0.json"),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(bad.as_bytes()),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
        let (status, _, _) = anon.raw("GET", &list, &[], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
    }
    // 0122 A19: a list an issuer signed before one already stored is not served, so an
    // older list cannot undo a revocation; nor is list 1 served as list 0. A list signed
    // at the same time as the newest stored one is.
    let mut earlier = list_of("uH4sIEEEE");
    earlier["validFrom"] = serde_json::json!("2020-01-01T00:00:00Z");
    let mut list_1 = list_of("uH4sIFFFF");
    list_1["id"] = serde_json::json!(format!("https://{HOST}{REST}/credential/status/1"));
    list_1["credentialSubject"]["id"] =
        serde_json::json!(format!("https://{HOST}{REST}/credential/status/1#list"));
    for (version, served) in [
        (sign(&earlier), false),
        (sign(&list_1), false),
        (lists[1].clone(), true),
    ] {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", "Credential status 0.json"),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(version.as_bytes()),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
        let (status, _, body) = anon.raw("GET", &list, &[], None).await;
        if served {
            assert_eq!(status, StatusCode::OK, "{version}");
            assert_eq!(body, version.as_bytes());
        } else {
            assert_eq!(status, StatusCode::NOT_FOUND, "{version}");
        }
    }
    for missing in ["1", "00", "-0", "x"] {
        let (status, _, _) = anon
            .raw(
                "GET",
                &format!("{REST}/credential/status/{missing}"),
                &[],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    }
}

/// 12 §5.2, §5.3 (0039 §9, §14, A25; 0083 §6): erasing a version's content takes its
/// hash from the count; while another version names the hash the bytes stay, and once
/// none does the hash is queued and the job deletes the object, after which nothing
/// serves it. A version's bytes go only for a legal or a privacy reason. The job keeps the bytes of a queued hash that is referenced, the
/// orphan sweep takes an object no record names once it is older than the grace, and the
/// same bytes may be uploaded again.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erased_version_loses_its_bytes() {
    use axum::http::StatusCode;
    use serde_json::json;
    use triplespace_api_action::blob_worker;
    const REST: &str = "/w/rest.php/triplespace/v0";
    /// The deletion queue's row of `GET /version`'s queue report: how many wait, and how
    /// many the store has refused as often as the worker's attempt limit.
    async fn waiting_to_go(owner: &mut Browser) -> (u64, u64) {
        let (status, _, version) = owner
            .raw("GET", &format!("{REST}/version"), &[], None)
            .await;
        assert_eq!(status, StatusCode::OK);
        let version: Value = serde_json::from_slice(&version).unwrap();
        let row = version["queues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["consumer"] == "blob-delete")
            .cloned()
            .unwrap_or_else(|| panic!("{version}"));
        assert_eq!(row["tenant"], TENANT, "{row}");
        (
            row["waiting"].as_u64().unwrap(),
            row["failed"].as_u64().unwrap(),
        )
    }

    let Some((database, key_file, blobs)) = setup("tsblobdestroy_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (app, router) = site_app(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let (first, second) = (png(11), png(12));
    let sha = |b: &[u8]| scatter_blob::Sha256::of(b).hex();
    let at = |hash: &str| {
        blobs
            .join(TENANT)
            .join("sha256")
            .join(&hash[0..2])
            .join(&hash[2..4])
            .join(hash)
    };
    let (uploader, cookie) = (owner.router.clone(), owner.cookie.clone());
    let upload = |name: &'static str, bytes: Vec<u8>| {
        let (mut owner, token) = (
            Browser {
                router: uploader.clone(),
                cookie: cookie.clone(),
            },
            token.clone(),
        );
        async move {
            let r = owner
                .multipart(
                    "upload",
                    &[
                        ("filename", name),
                        ("ignorewarnings", "1"),
                        ("token", &token),
                    ],
                    Some(&bytes),
                )
                .await;
            assert_eq!(r["upload"]["result"], "Success", "{name}: {r}");
        }
    };
    // `Old.png` holds the first bytes and then the second; `Copy.png` the first.
    upload("Old.png", first.clone()).await;
    upload("Old.png", second.clone()).await;
    upload("Copy.png", first.clone()).await;

    let client = triplespace_cli::common::connect(&database).await.unwrap();
    let versions = |title: &'static str| {
        let client = &client;
        async move {
            client
                .query(
                    "SELECT v.partition, v.\"offset\", v.page_id
                       FROM view.page p JOIN view.file_version v
                         ON v.tenant = p.tenant AND v.page_id = p.page_id
                      WHERE p.title = $1 ORDER BY v.\"offset\"",
                    &[&title],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| {
                    // A partition ID is stored as the same 64 bits, signed.
                    let partition = u64::from_ne_bytes(r.get::<_, i64>(0).to_ne_bytes());
                    (partition, r.get::<_, i64>(1), r.get::<_, i64>(2))
                })
                .collect::<Vec<_>>()
        }
    };
    let refs = |hash: String| {
        let client = &client;
        async move {
            client
                .query_opt(
                    "SELECT refs::bigint, state FROM view.blob WHERE sha256 = $1",
                    &[&hash],
                )
                .await
                .unwrap()
                .map(|r| (r.get::<_, i64>(0), r.get::<_, String>(1)))
        }
    };
    let queued = || {
        let client = &client;
        async move {
            client
                .query_one("SELECT count(*) FROM ops.blob_delete", &[])
                .await
                .unwrap()
                .get::<_, i64>(0)
        }
    };
    let body = json!({"reason": "privacy", "authority": "ticket:7", "token": token});
    let old = versions("Old.png").await;
    let copy = versions("Copy.png").await;
    assert_eq!((old.len(), copy.len()), (2, 1));
    assert_eq!(refs(sha(&first)).await, Some((2, "present".into())));

    // A version's bytes go for a legal or a privacy reason, and for no other.
    let mut other = body.clone();
    other["reason"] = json!("operational");
    for path in [
        format!("{REST}/record/{}/{}/erase", old[0].0, old[0].1),
        format!("{REST}/page/{}/erase", copy[0].2),
    ] {
        let (status, _, answer) = owner.raw("POST", &path, &[], Some(other.clone())).await;
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {answer}");
        assert_eq!(answer["code"], "ts-erase-reason", "{path}: {answer}");
    }

    // An old version is erased: its hash is counted once less, and the bytes stay, since
    // `Copy.png` still names them.
    let (status, _, answer) = owner
        .raw(
            "POST",
            &format!("{REST}/record/{}/{}/erase", old[0].0, old[0].1),
            &[],
            Some(body.clone()),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    assert_eq!(refs(sha(&first)).await, Some((1, "present".into())));
    assert_eq!(queued().await, 0);
    assert_eq!(blob_worker::drain(&app).await.unwrap().destroyed, 0);
    assert!(at(&sha(&first)).exists());

    // The page erased whole takes its one version, and no version names the hash now: it
    // is queued, and the job deletes the object.
    let (status, _, answer) = owner
        .raw(
            "POST",
            &format!("{REST}/page/{}/erase", copy[0].2),
            &[],
            Some(body.clone()),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    assert_eq!(refs(sha(&first)).await, None);
    assert_eq!(queued().await, 1);
    assert!(at(&sha(&first)).exists(), "destroying is the job's");
    // 0126 §1 (A39); 03 §9.9: the object waiting to be destroyed is in the queue report,
    // and one the store keeps refusing is counted as failed there, though it is still
    // tried: the row has no ceiling, so a deletion that does not happen is to be seen.
    assert_eq!(waiting_to_go(&mut owner).await, (1, 0));
    client
        .execute("UPDATE ops.blob_delete SET attempts = 1000000", &[])
        .await
        .unwrap();
    assert_eq!(waiting_to_go(&mut owner).await, (0, 1));
    client
        .execute("UPDATE ops.blob_delete SET attempts = 0", &[])
        .await
        .unwrap();
    // 0013 A134: while a rebuild waits for the views or empties them, which it does under
    // this lock alone, nothing is destroyed for want of a row that names it.
    let rebuilding = triplespace_db::rebuild::LOCK;
    client
        .execute("SELECT pg_advisory_lock($1)", &[&rebuilding])
        .await
        .unwrap();
    let pass = blob_worker::drain(&app).await.unwrap();
    assert_eq!((pass.destroyed, pass.deferred, pass.failed), (0, 1, 0));
    assert!(at(&sha(&first)).exists());
    client
        .execute("SELECT pg_advisory_unlock($1)", &[&rebuilding])
        .await
        .unwrap();
    let pass = blob_worker::drain(&app).await.unwrap();
    assert_eq!((pass.destroyed, pass.kept, pass.failed), (1, 0, 0));
    assert!(!at(&sha(&first)).exists());
    assert_eq!(refs(sha(&first)).await, None);
    assert_eq!(queued().await, 0);
    let (status, _, _) = owner
        .raw(
            "GET",
            &format!("/media/file/{}/Old.png", sha(&first)),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A queued hash that a version names keeps its bytes: the job checks the count.
    client
        .execute(
            "INSERT INTO ops.blob_delete (scope, sha256, reason) VALUES ($1, $2, 'erase')",
            &[&TENANT, &sha(&second)],
        )
        .await
        .unwrap();
    let pass = blob_worker::drain(&app).await.unwrap();
    assert_eq!((pass.destroyed, pass.kept, pass.failed), (0, 1, 0));
    assert!(at(&sha(&second)).exists());
    assert_eq!(queued().await, 0);

    // An object no record names is left within the grace and swept after it; what a
    // version names is not touched, and a path outside the layout is reported.
    let stray = scatter_blob::BlobStore::filesystem(&blobs).unwrap();
    let scope = scatter_blob::Scope::parse(TENANT).unwrap();
    let orphan = stray
        .put(&scope, scatter_blob::Bytes::from_static(b"left behind"))
        .await
        .unwrap();
    let orphan = at(&orphan.digest.sha256.hex());
    std::fs::write(blobs.join(TENANT).join("note.txt"), b"not ours").unwrap();
    let now = std::time::SystemTime::now();
    let done = blob_worker::sweep(&app, now).await.unwrap();
    let ours = |done: &[(String, blob_worker::Swept)]| {
        done.iter().find(|(t, _)| t == TENANT).unwrap().1.clone()
    };
    assert_eq!(ours(&done).orphans, 0);
    assert!(orphan.exists());
    let later = now + std::time::Duration::from_hours(25);
    client
        .execute("SELECT pg_advisory_lock($1)", &[&rebuilding])
        .await
        .unwrap();
    let done = ours(&blob_worker::sweep(&app, later).await.unwrap());
    assert_eq!((done.orphans, done.behind), (0, true));
    assert!(orphan.exists());
    client
        .execute("SELECT pg_advisory_unlock($1)", &[&rebuilding])
        .await
        .unwrap();
    let done = ours(&blob_worker::sweep(&app, later).await.unwrap());
    assert_eq!((done.orphans, done.behind), (1, false));
    assert_eq!(done.strays.len(), 1, "{:?}", done.strays);
    assert!(!orphan.exists());
    assert!(at(&sha(&second)).exists());
    assert!(blobs.join(TENANT).join("note.txt").exists());

    // The same bytes are uploaded again: they are stored and counted as before.
    upload("Again.png", first.clone()).await;
    assert!(at(&sha(&first)).exists());
    assert_eq!(refs(sha(&first)).await, Some((1, "present".into())));

    // A rebuild derives the same rows, queues nothing and destroys nothing (0083 §6).
    common::rebuilds_alike(&database, TENANT).await;
    assert_eq!(queued().await, 0);
    let pass = blob_worker::drain(&app).await.unwrap();
    assert_eq!((pass.destroyed, pass.kept, pass.failed), (0, 0, 0));
    assert!(at(&sha(&first)).exists() && at(&sha(&second)).exists());

    // Nor is a file swept whose record the log has lost: nothing names its bytes any more,
    // and they are as whole as they were (01 §8.3; 0006 A86).
    client
        .batch_execute(
            "ALTER TABLE log.record DISABLE TRIGGER append_only_delete;
             DELETE FROM log.record WHERE (partition, \"offset\") =
               (SELECT partition, next_offset - 1 FROM log.partition
                 WHERE tenant IS NOT NULL AND name = 'pages');
             ALTER TABLE log.record ENABLE TRIGGER append_only_delete",
        )
        .await
        .unwrap();
    triplespace_cli::status::rebuild(triplespace_cli::status::Rebuild {
        database: database.clone(),
        accept_lost: true,
        wait_for_reads: 0,
    })
    .await
    .unwrap();
    assert!(!matches!(refs(sha(&first)).await, Some((1, _))));
    let done = ours(&blob_worker::sweep(&app, later).await.unwrap());
    assert_eq!((done.orphans, done.behind), (0, true));
    assert_eq!(
        done.strays.len(),
        1,
        "the rest is looked at: {:?}",
        done.strays
    );
    assert!(at(&sha(&first)).exists() && at(&sha(&second)).exists());
}

/// 0126 §3; 03 §9.11 steps 2 and 3, for an upload: a file is uploaded twice with a marker
/// in its name, in each version's comment and in its description page's text and
/// category, and each version's hash is a marker too. The old version's record is erased,
/// then the comment of the record that created the page, and then the page whole; after
/// each, no column of any table of `view`, `private`, `log` or `ops` holds a text that
/// was erased, when the erasure answers and once the workers have run.
///
/// A first upload writes two records in one request, the page's creation and the version,
/// and each carries the upload's comment (12 §3.1): erasing the version's record takes the
/// creation record's comment with it (0126 A29, A35). An erased version's hash is named
/// by the two queues that act on it, and the test says where (0126 A8): the one that
/// destroys the bytes, until its job has run, and the purge queue, whose tag for the bytes
/// is the hash, until the queue is pruned (0126 A29, A34).
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erased_upload_is_in_no_store() {
    use axum::http::StatusCode;
    use serde_json::json;
    use triplespace_api_action::blob_worker;
    const REST: &str = "/w/rest.php/triplespace/v0";
    const NAME: &str = "Batteryfile9130";
    const FIRST_COMMENT: &str = "batteryupload9131";
    const TEXT: &str = "batteryfiletext9132";
    const CATEGORY: &str = "Batteryfilecat9133";
    const COMMENT: &str = "batteryupload9134";

    let Some((database, key_file, blobs)) = setup("tsuploadbattery_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (app, router) = site_app(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let (first, second) = (png(31), png(32));
    let sha = |b: &[u8]| scatter_blob::Sha256::of(b).hex();
    let (old_hash, new_hash) = (sha(&first), sha(&second));
    let filename = format!("{NAME}.png");
    let text = format!("{TEXT} [[Category:{CATEGORY}]]");
    for (bytes, comment) in [(&first, FIRST_COMMENT), (&second, COMMENT)] {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", &filename),
                    ("comment", comment),
                    ("text", &text),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(bytes),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
    }
    let drain = || async {
        triplespace_cli::worker::run(triplespace_cli::worker::WorkerCommand::Run(
            triplespace_cli::worker::Run {
                at: triplespace_cli::worker::At {
                    database: database.clone(),
                },
                workers: 1,
                until_idle: true,
                idle_ms: 10,
            },
        ))
        .await
        .expect("the worker runs until idle");
        blob_worker::drain(&app).await.expect("the blob job runs");
    };
    drain().await;

    let client = triplespace_cli::common::connect(&database).await.unwrap();
    let row = client
        .query_one(
            "SELECT partition, \"offset\", page_id FROM view.file_version
              WHERE tenant = $1 AND sha256 = $2",
            &[&TENANT, &old_hash],
        )
        .await
        .unwrap();
    let partition = scatter_log_postgres::ids::partition_from_db(row.get::<_, i64>(0));
    let (offset, page): (i64, i64) = (row.get(1), row.get(2));
    let all: &[&str] = &[
        NAME,
        FIRST_COMMENT,
        TEXT,
        CATEGORY,
        COMMENT,
        &old_hash,
        &new_hash,
    ];
    common::held_first(&database, all).await;

    // The old version's record, whole: its comment and its hash are in no store, and
    // what the page and the current version say stays.
    let body = json!({"reason": "privacy", "authority": "ticket:7", "token": token});
    let (status, _, answer) = owner
        .raw(
            "POST",
            &format!("{REST}/record/{partition}/{offset}/erase"),
            &[],
            Some(body.clone()),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    let (destroy, purge) = ("ops.blob_delete.sha256", "ops.purge.tag");
    common::held_only(
        &database,
        &[&old_hash],
        &[destroy, purge],
        "when the version's erasure answers",
    )
    .await;
    // 0126 A29, A35: the record that created the page held the same comment, and lost
    // it in the same erasure; the answer names it.
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    let also = answer["erased"]["also"].as_array().expect("the creation");
    assert_eq!(also.len(), 1, "{answer}");
    assert_eq!(also[0]["parts"], json!(["comment"]), "{answer}");
    let creation = client
        .query_one(
            "SELECT payload_type FROM log.record WHERE partition = $1 AND \"offset\" = $2",
            &[
                &scatter_log_postgres::ids::partition_to_db(partition),
                &also[0]["offset"].as_i64().unwrap(),
            ],
        )
        .await
        .unwrap();
    assert_eq!(creation.get::<_, String>(0), "scatter:v0/page");
    common::held_only(
        &database,
        &[FIRST_COMMENT],
        &[],
        "when the version's erasure answers",
    )
    .await;
    common::rebuilds_alike(&database, TENANT).await;
    drain().await;
    common::held_only(&database, &[&old_hash], &[purge], "after the workers ran").await;
    common::held_only(&database, &[FIRST_COMMENT], &[], "after the workers ran").await;
    // 0126 A29, A34: the queue's row leaves once it is old enough and every consumer has
    // passed it. A consumer that has sent nothing keeps every row; one the server does
    // not run keeps none.
    client
        .execute(
            "INSERT INTO ops.purge_hook (url, position) VALUES ('https://cdn.example/purge', 0)",
            &[],
        )
        .await
        .unwrap();
    let behind = ["https://cdn.example/purge".to_string()];
    let age = std::time::Duration::ZERO;
    let kept = triplespace_projections::purges::prune(&client, age, &behind)
        .await
        .expect("the queue is pruned");
    assert_eq!(kept, 0, "a consumer has not passed the rows");
    let pruned = triplespace_projections::purges::prune(&client, age, &[])
        .await
        .expect("the queue is pruned");
    assert!(pruned > 0, "the queue held rows");
    common::held_only(&database, &[&old_hash], &[], "after the queue was pruned").await;
    common::held_first(&database, &[NAME, TEXT, CATEGORY, COMMENT, &new_hash]).await;

    // The page, whole: nothing of the file is in any store.
    let (status, _, answer) = owner
        .raw(
            "POST",
            &format!("{REST}/page/{page}/erase"),
            &[],
            Some(body.clone()),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    let texts = [NAME, FIRST_COMMENT, TEXT, CATEGORY, COMMENT];
    let hashes = [old_hash.as_str(), new_hash.as_str()];
    common::held_only(&database, &texts, &[], "when the page's erasure answers").await;
    common::held_only(
        &database,
        &hashes,
        &[destroy, purge],
        "when the page's erasure answers",
    )
    .await;
    drain().await;
    common::held_only(&database, &texts, &[], "after the workers ran").await;
    common::held_only(&database, &hashes, &[purge], "after the workers ran").await;
    common::rebuilds_alike(&database, TENANT).await;
}

/// 0126 A29, A36; 01 §5.1: an upload that gives no `text` makes its comment the
/// description page's first text. Erasing the first version takes the creation record's
/// comment and, with it, that text, once the page has a later revision; the text of a
/// page's latest revision stays, and the answer says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_uploads_comment_goes_from_the_pages_first_text() {
    use axum::http::StatusCode;
    use serde_json::json;
    const REST: &str = "/w/rest.php/triplespace/v0";
    const EDITED: &str = "firsttext9151";
    const CURRENT: &str = "firsttext9152";

    let Some((database, key_file, blobs)) = setup("tsuploadtext_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (_app, router) = site_app(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let client = triplespace_cli::common::connect(&database).await.unwrap();
    let mut versions = Vec::new();
    for (name, comment, seed) in [
        ("Edited9151.png", EDITED, 41),
        ("Current9152.png", CURRENT, 42),
    ] {
        let bytes = png(seed);
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", name),
                    ("comment", comment),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(&bytes),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
        let row = client
            .query_one(
                "SELECT partition, \"offset\" FROM view.file_version
                  WHERE tenant = $1 AND sha256 = $2",
                &[&TENANT, &scatter_blob::Sha256::of(&bytes).hex()],
            )
            .await
            .unwrap();
        versions.push((
            scatter_log_postgres::ids::partition_from_db(row.get::<_, i64>(0)),
            row.get::<_, i64>(1),
        ));
    }
    let r = owner
        .post_api(
            "action=edit",
            &format!(
                "title=File:Edited9151.png&text=A+description.&token={}",
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");

    let body = json!({"reason": "privacy", "authority": "ticket:8", "token": token});
    let mut also = Vec::new();
    for (partition, offset) in versions {
        let (status, _, answer) = owner
            .raw(
                "POST",
                &format!("{REST}/record/{partition}/{offset}/erase"),
                &[],
                Some(body.clone()),
            )
            .await;
        let answer = String::from_utf8_lossy(&answer).into_owned();
        assert_eq!(status, StatusCode::OK, "{answer}");
        let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
        also.push(answer["erased"]["also"][0].clone());
    }
    // The page that was edited since: its first text went with the comment.
    assert_eq!(also[0]["parts"], json!(["text", "comment"]), "{}", also[0]);
    assert!(also[0].get("kept").is_none(), "{}", also[0]);
    common::held_only(&database, &[EDITED], &[], "when the erasure answers").await;
    // The page whose first revision is its latest: the comment went, and the text is
    // what the page says now.
    assert_eq!(also[1]["parts"], json!(["comment"]), "{}", also[1]);
    assert_eq!(also[1]["kept"], json!(["text"]), "{}", also[1]);
    let holders: i64 = client
        .query_one(
            "SELECT count(*) FROM log.record WHERE encode(body, 'escape') LIKE '%' || $1 || '%'",
            &[&CURRENT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(holders, 1, "one record holds the text");
    common::rebuilds_alike(&database, TENANT).await;
}

/// What a public answer at `path` carries in `Cache-Tag` beside its tenant's tag.
async fn carried(anon: &mut Browser, path: &str) -> Vec<String> {
    let (status, h, body) = anon.raw("GET", path, &[], None).await;
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "{path}: {}",
        String::from_utf8_lossy(&body)
    );
    let head = |name: &str| {
        h.get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    assert!(head("cache-control").starts_with("public"), "{path}");
    let tenant = format!("tenant:{TENANT}");
    let tags: Vec<String> = head("cache-tag")
        .split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && *t != tenant)
        .collect();
    assert!(!tags.is_empty(), "{path} carries no tag of its subject");
    tags
}

/// 0127 §2; 03 §10.5: a subject of every kind, a page, an entity, a record and a file
/// version: hiding it and erasing it each queue every tag that a public answer about it
/// carries, since both take them from the one function. No route writes a record's ACL
/// on an upload record yet, so a file version's hiding is checked where its projection
/// is (`triplespace-projections/tests/files.rs`), and its erasure here.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn hiding_or_erasing_a_subject_queues_every_tag_its_answers_carry() {
    use axum::http::StatusCode;
    use serde_json::json;
    const REST: &str = "/w/rest.php/triplespace/v0";
    const FILE: &str = "Tagfile9142.png";

    let Some((database, key_file, blobs)) = setup("tsuploadtags_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let router = site(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router: router.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let mut anon = Browser {
        router,
        cookie: None,
    };
    let client = triplespace_cli::common::connect(&database).await.unwrap();

    // A page; a second page, whose first revision is the record; an entity; a file with
    // two versions, the older of which is the file version.
    let mut pages = Vec::new();
    let mut first_revid = 0;
    for (title, text) in [
        ("Project:Tagged9140", "First."),
        ("Project:Record9141", "First."),
        ("Project:Record9141", "Second."),
    ] {
        let r = owner
            .post_api(
                "action=edit",
                &format!("title={title}&text={text}&token={}", enc(&token)),
            )
            .await;
        let page = r["edit"]["pageid"]
            .as_u64()
            .unwrap_or_else(|| panic!("{r}"));
        if !pages.contains(&page) {
            pages.push(page);
            first_revid = r["edit"]["newrevid"]
                .as_u64()
                .unwrap_or_else(|| panic!("{r}"));
        }
    }
    let page = pages[0];
    let revision = client
        .query_one(
            "SELECT partition, \"offset\" FROM view.activity WHERE tenant = $1 AND revid = $2",
            &[&TENANT, &i64::try_from(first_revid).unwrap()],
        )
        .await
        .unwrap();
    let record = (
        scatter_log_postgres::ids::partition_from_db(revision.get::<_, i64>(0)),
        revision.get::<_, i64>(1),
    );
    let created = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "new=item&data={}&token={}",
                enc(r#"{"labels":{"en":{"language":"en","value":"Tagged 9143"}}}"#),
                enc(&token)
            ),
        )
        .await;
    let entity = created["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_string();
    let (older, newer) = (png(41), png(42));
    for bytes in [&older, &newer] {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", FILE),
                    ("comment", "a version"),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(bytes),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
    }
    let hash = scatter_blob::Sha256::of(&older).hex();
    let uploaded = client
        .query_one(
            "SELECT partition, \"offset\" FROM view.file_version
              WHERE tenant = $1 AND sha256 = $2",
            &[&TENANT, &hash],
        )
        .await
        .unwrap();
    let version = (
        scatter_log_postgres::ids::partition_from_db(uploaded.get::<_, i64>(0)),
        uploaded.get::<_, i64>(1),
    );

    // What a public answer about each carries.
    let of_page = carried(
        &mut anon,
        "/w/api.php?action=parse&page=Project:Tagged9140&prop=text&format=json&formatversion=2",
    )
    .await;
    assert_eq!(of_page, [format!("page:{page}")]);
    let of_entity = carried(
        &mut anon,
        &format!("/w/api.php?action=wbgetentities&ids={entity}&format=json"),
    )
    .await;
    assert!(
        of_entity.contains(&format!("entity:{entity}")),
        "{of_entity:?}"
    );
    let of_record = carried(
        &mut anon,
        &format!("{REST}/record/{}/{}", record.0, record.1),
    )
    .await;
    // 0127 §2 (A14): the record's answer carries the tag of the page it was written to
    // beside its own, so that a restriction on the page purges it.
    assert_eq!(
        of_record,
        [
            format!("page:{}", pages[1]),
            format!("record:{}:{}", record.0, record.1)
        ]
    );
    let of_version = carried(&mut anon, &format!("/media/file/{hash}/{FILE}")).await;
    assert_eq!(of_version.len(), 4, "{of_version:?}");
    for prefix in ["blob:", "file:", "record:", "page:"] {
        assert!(
            of_version.iter().any(|t| t.starts_with(prefix)),
            "{prefix} in {of_version:?}"
        );
    }

    // What a path queued since `after`.
    let last = || async {
        client
            .query_one("SELECT coalesce(max(id), 0) FROM ops.purge", &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
    };
    let queued = |reason: &'static str, after: i64| {
        let client = &client;
        async move {
            client
                .query(
                    "SELECT tag FROM ops.purge
                      WHERE tenant = $1 AND reason = $2 AND id > $3 ORDER BY id",
                    &[&TENANT, &reason, &after],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get::<_, String>(0))
                .collect::<Vec<String>>()
        }
    };
    let holds = |queued: &[String], carried: &[String], what: &str| {
        for tag in carried {
            assert!(queued.contains(tag), "{what}: {tag} is not in {queued:?}");
        }
    };

    // The moderation path: a `read` restriction on the page and on the entity, and the
    // record's content hidden.
    let restriction = json!({
        "restrictions": {"read": {"group": "owner"}}, "reason": "test", "token": token,
    });
    for (path, carried, what) in [
        (
            format!("{REST}/acl/page/{page}"),
            &of_page,
            "hiding the page",
        ),
        (
            format!("{REST}/acl/entity/{entity}"),
            &of_entity,
            "hiding the entity",
        ),
    ] {
        let at = last().await;
        let (status, _, body) = owner
            .raw("PUT", &path, &[], Some(restriction.clone()))
            .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        holds(&queued("acl", at).await, carried, what);
    }
    let at = last().await;
    let r = owner
        .post_api(
            "action=revisiondelete",
            &format!(
                "type=revision&ids={first_revid}&hide=content&reason=test&token={}",
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["revisiondelete"]["items"][0]["texthidden"], true, "{r}");
    holds(&queued("acl", at).await, &of_record, "hiding the record");

    // The erasure path, for each of the four.
    let ask = json!({"reason": "privacy", "authority": "ticket:7", "token": token});
    for (path, carried, what) in [
        (
            format!("{REST}/page/{page}/erase"),
            &of_page,
            "erasing the page",
        ),
        (
            format!("{REST}/entity/{entity}/erase"),
            &of_entity,
            "erasing the entity",
        ),
        (
            format!("{REST}/record/{}/{}/erase", record.0, record.1),
            &of_record,
            "erasing the record",
        ),
        (
            format!("{REST}/record/{}/{}/erase", version.0, version.1),
            &of_version,
            "erasing the file version",
        ),
    ] {
        let at = last().await;
        let (status, _, body) = owner.raw("POST", &path, &[], Some(ask.clone())).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{what}: {}",
            String::from_utf8_lossy(&body)
        );
        holds(&queued("erase", at).await, carried, what);
    }
}

/// 12 §9; 01 §8.2, §8.3 (0039 §14, A25): a bundle written with `--blobs include` lists
/// what its records name and carries the bytes; `verify` holds the list to the records
/// and the bytes to their hashes, and fails on an object that is missing or changed; a
/// backup lists its files by default and an export carries nothing; the file step of a
/// restore copies the bytes into another store. `verify-blobs` checks the running
/// instance's store against its log, where an erased version's bytes are not missed, an
/// object nothing names is an orphan, and a named object that is gone is a failure.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_bundle_carries_the_files_its_records_name() {
    use triplespace_cli::blobs::{self, Carry, Checked, Depth, VerifyBlobs};
    use triplespace_cli::log_bundle::{self, Export, Scope};

    let Some((database, key_file, store)) = setup("tsblobbundle_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (app, router) = site_app(&database, &key_file, &store).await;
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let (first, second) = (png(21), png(22));
    let sha = |b: &[u8]| scatter_blob::Sha256::of(b).hex();
    for bytes in [&first, &second] {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", "Kept.png"),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(bytes),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
    }
    let dir = store.parent().unwrap().to_path_buf();
    let export = |scope: Scope, carry: Option<Carry>, name: &'static str| {
        let (database, store, out) = (database.clone(), store.clone(), dir.join(name));
        async move {
            log_bundle::export(&Export {
                database,
                scope,
                tenant: Some(TENANT.into()),
                out: out.clone(),
                without_private: true,
                blobs: carry,
                blob_dir: Some(store),
            })
            .await
            .unwrap();
            out
        }
    };
    let live = |depth: Depth| {
        let (database, blob_dir) = (database.clone(), store.clone());
        async move {
            blobs::verify_blobs(&VerifyBlobs {
                database,
                blob_dir,
                tenant: None,
                depth,
            })
            .await
            .unwrap()
        }
    };

    // The running instance: both versions' bytes are there and intact.
    let report = live(Depth::Full).await;
    assert!(report.is_clean(), "{report:?}");
    assert_eq!((report.named, report.orphans.len()), (2, 0));

    // A backup with the bytes: listed, carried, and verified at both depths.
    let bundle = export(Scope::Backup, Some(Carry::Include), "with-bytes").await;
    let listed = blobs::read_list(&bundle).unwrap().unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|(_, s, h)| (s.as_str(), h.clone()))
            .collect::<Vec<_>>(),
        {
            let mut both = vec![(TENANT, sha(&first)), (TENANT, sha(&second))];
            both.sort();
            both
        }
    );
    let carried = bundle.join(blobs::DIR);
    assert_eq!(
        std::fs::read(object(&carried, &sha(&first))).unwrap(),
        first
    );
    for depth in [Depth::Presence, Depth::Full] {
        let Checked::Report(report) = blobs::verify_bundle(&bundle, None, depth).await.unwrap()
        else {
            panic!("the bundle carries its files");
        };
        assert!(report.is_clean(), "{report:?}");
        assert_eq!((report.named, report.orphans.len()), (2, 0));
    }

    // The file step of a restore copies them into another store, and again is a no-op.
    let elsewhere = dir.join("restored-blobs");
    let done = triplespace_cli::restore::restore_files(&bundle, Some(&elsewhere))
        .await
        .unwrap();
    assert_eq!(done, triplespace_cli::restore::Files::Copied(2));
    assert_eq!(
        std::fs::read(object(&elsewhere, &sha(&second))).unwrap(),
        second
    );
    let done = triplespace_cli::restore::restore_files(&bundle, Some(&elsewhere))
        .await
        .unwrap();
    assert_eq!(done, triplespace_cli::restore::Files::Copied(0));
    let done = triplespace_cli::restore::restore_files(&bundle, None)
        .await
        .unwrap();
    assert_eq!(done, triplespace_cli::restore::Files::Carried(2));

    // 01 §8.3 (0103 A24): the bundle says that it was written with them, and with which
    // list, so either is missed where it is gone; unless the bytes are in a store named
    // apart, which holds them to the list.
    let wrong = async |store: bool| {
        let opened = scatter_integrity::bundle::Bundle::open(&bundle).unwrap();
        triplespace_cli::backup::check(&opened, &bundle, true, store)
            .await
            .problems
            .into_iter()
            .filter(|p| p.contains("blobs"))
            .collect::<Vec<_>>()
    };
    assert_eq!(wrong(false).await, Vec::<String>::new());
    let aside = dir.join("aside");
    std::fs::rename(&carried, &aside).unwrap();
    let gone = "it was written with the bytes of 2 file references, and `blobs/` is gone";
    assert_eq!(wrong(false).await, [gone]);
    assert_eq!(wrong(true).await, Vec::<String>::new());
    let files_alone = triplespace_cli::restore::RestoreBlobs {
        bundle: bundle.clone(),
        blob_dir: dir.join("files-alone"),
    };
    let e = triplespace_cli::restore::run_blobs(files_alone).await;
    assert!(e.unwrap_err().to_string().contains(gone));
    std::fs::rename(&aside, &carried).unwrap();
    std::fs::rename(bundle.join(blobs::LIST), &aside).unwrap();
    for store in [false, true] {
        assert_eq!(wrong(store).await, ["`blobs.txt` is missing"]);
    }
    std::fs::rename(&aside, bundle.join(blobs::LIST)).unwrap();

    // Bytes changed in the bundle pass `presence` and fail `full`; bytes gone fail both;
    // a list that names what no record does fails; an object nothing names is an orphan.
    std::fs::write(object(&carried, &sha(&first)), b"not the file").unwrap();
    let check = |depth: Depth| {
        let bundle = bundle.clone();
        async move {
            match blobs::verify_bundle(&bundle, None, depth).await.unwrap() {
                Checked::Report(report) => report,
                other => panic!("{other:?}"),
            }
        }
    };
    assert!(check(Depth::Presence).await.is_clean());
    let report = check(Depth::Full).await;
    assert_eq!(report.corrupt, vec![format!("{TENANT}/{}", sha(&first))]);
    // A restore refuses the changed bytes, and leaves nothing at the address they claim.
    let refused = dir.join("refused-blobs");
    let e = triplespace_cli::restore::restore_files(&bundle, Some(&refused))
        .await
        .unwrap_err();
    assert!(
        format!("{e:#}").contains("does not hash to its key"),
        "{e:#}"
    );
    assert!(!object(&refused, &sha(&first)).exists());
    std::fs::remove_file(object(&carried, &sha(&first))).unwrap();
    let report = check(Depth::Presence).await;
    assert_eq!(report.missing, vec![format!("{TENANT}/{}", sha(&first))]);
    std::fs::write(object(&carried, &sha(&first)), &first).unwrap();
    let extra = scatter_blob::BlobStore::filesystem(&carried).unwrap();
    extra
        .put(
            &scatter_blob::Scope::parse(TENANT).unwrap(),
            scatter_blob::Bytes::from_static(b"nobody's"),
        )
        .await
        .unwrap();
    let report = check(Depth::Full).await;
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(report.orphans.len(), 1);
    let list = std::fs::read_to_string(bundle.join(blobs::LIST)).unwrap();
    let partition = list.split(' ').next().unwrap().to_owned();
    std::fs::write(
        bundle.join(blobs::LIST),
        format!("{list}{partition} {TENANT} {}\n", sha(b"never uploaded")),
    )
    .unwrap();
    let report = check(Depth::Presence).await;
    assert_eq!(report.unlisted.len(), 1, "{report:?}");
    assert!(!report.is_clean());

    // A backup lists its files unless told otherwise, and is checked against a store that
    // is named; an export carries nothing of them.
    let bundle = export(Scope::Backup, None, "listed").await;
    assert!(!bundle.join(blobs::DIR).exists());
    assert_eq!(
        blobs::verify_bundle(&bundle, None, Depth::Presence)
            .await
            .unwrap(),
        Checked::ListOnly(2)
    );
    let Checked::Report(report) = blobs::verify_bundle(&bundle, Some(&store), Depth::Full)
        .await
        .unwrap()
    else {
        panic!("a store was named");
    };
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(
        triplespace_cli::restore::restore_files(&bundle, Some(&elsewhere))
            .await
            .unwrap(),
        triplespace_cli::restore::Files::Listed(2)
    );
    let bundle = export(Scope::Export, None, "public").await;
    assert!(!bundle.join(blobs::LIST).exists());
    assert_eq!(
        blobs::verify_bundle(&bundle, None, Depth::Presence)
            .await
            .unwrap(),
        Checked::NotListed
    );

    // The old version erased and its bytes destroyed: the log no longer names them, so
    // neither the running instance nor a new bundle misses them.
    let client = triplespace_cli::common::connect(&database).await.unwrap();
    let old = client
        .query_one(
            "SELECT partition, \"offset\" FROM view.file_version WHERE sha256 = $1",
            &[&sha(&first)],
        )
        .await
        .unwrap();
    let partition = u64::from_ne_bytes(old.get::<_, i64>(0).to_ne_bytes());
    let (status, _, answer) = owner
        .raw(
            "POST",
            &format!(
                "/w/rest.php/triplespace/v0/record/{partition}/{}/erase",
                old.get::<_, i64>(1)
            ),
            &[],
            Some(serde_json::json!({"reason": "legal", "authority": "court:1", "token": token})),
        )
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    // Queued and not yet destroyed, the object is one nothing names.
    let report = live(Depth::Presence).await;
    assert!(report.is_clean(), "{report:?}");
    assert_eq!((report.named, report.orphans.len()), (1, 1));
    let pass = triplespace_api_action::blob_worker::drain(&app)
        .await
        .unwrap();
    assert_eq!(pass.destroyed, 1);
    let report = live(Depth::Full).await;
    assert!(report.is_clean(), "{report:?}");
    assert_eq!((report.named, report.orphans.len()), (1, 0));
    let bundle = export(Scope::Backup, Some(Carry::Include), "after-erasure").await;
    assert_eq!(blobs::read_list(&bundle).unwrap().unwrap().len(), 1);
    assert!(!object(&bundle.join(blobs::DIR), &sha(&first)).exists());

    // A named object that is gone with no erasure to account for it is a failure, and a
    // bundle cannot be written with its bytes.
    std::fs::remove_file(object(&store, &sha(&second))).unwrap();
    let report = live(Depth::Presence).await;
    assert_eq!(report.missing, vec![format!("{TENANT}/{}", sha(&second))]);
    let e = log_bundle::export(&Export {
        database: database.clone(),
        scope: Scope::Backup,
        tenant: Some(TENANT.into()),
        out: dir.join("cannot"),
        without_private: true,
        blobs: Some(Carry::Include),
        blob_dir: Some(store.clone()),
    })
    .await
    .unwrap_err();
    assert!(format!("{e:#}").contains("holds no object"), "{e:#}");
}

/// 12 §9 (0039 A30): a backup that carries files' bytes is refused, before the database is
/// touched, unless a store is named for them or they are left on purpose; one that carries
/// none is restored without either.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_restore_asks_where_the_files_a_backup_carries_go() {
    use triplespace_cli::blobs::{self, Carry};
    use triplespace_cli::log_bundle::{self, Export, Scope};
    use triplespace_cli::restore::{Files, Restore, restore};

    let Some((database, key_file, store)) = setup("tsblobrestore_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let dir = store.parent().unwrap().to_path_buf();
    let export = |name: &'static str| {
        let args = Export {
            database: database.clone(),
            scope: Scope::Backup,
            tenant: None,
            out: dir.join(name),
            without_private: true,
            blobs: Some(Carry::Include),
            blob_dir: Some(store.clone()),
        };
        async move {
            log_bundle::export(&args).await.unwrap();
            args.out
        }
    };
    let no_files = export("no-files").await;
    let (_app, router) = site_app(&database, &key_file, &store).await;
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let bytes = png(41);
    let r = owner
        .multipart(
            "upload",
            &[("filename", "Kept.png"), ("token", &token)],
            Some(&bytes),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let carries = export("carries").await;
    let gone = export("gone").await;
    std::fs::remove_dir_all(gone.join(blobs::DIR)).unwrap();
    // 0103 A24: a list that is not the backup's own, one naming an object the backup lacks
    // and one that does not read.
    let (other, torn) = (export("other-list").await, export("torn-list").await);
    let list = std::fs::read_to_string(other.join(blobs::LIST)).unwrap();
    let absent = list.replace(
        &scatter_blob::Sha256::of(&bytes).hex(),
        &scatter_blob::Sha256::of(b"never uploaded").hex(),
    );
    std::fs::write(other.join(blobs::LIST), format!("{list}{absent}")).unwrap();
    std::fs::write(torn.join(blobs::LIST), &list[..list.len() / 2]).unwrap();

    let into = async |name: &str, bundle: &PathBuf, blob_dir: Option<PathBuf>, without: bool| {
        let args = Restore {
            database: empty_database(name).await.unwrap(),
            bundle: bundle.clone(),
            shares: vec![],
            without_private: true,
            blob_dir,
            without_blobs: without,
            accept_lost: false,
        };
        (restore(&args).await, args.database)
    };
    let hash = scatter_blob::Sha256::of(&bytes).hex();
    let (left, copied) = (dir.join("left"), dir.join("copied"));
    let (refused, without, with, listed, none) = tokio::join!(
        into("tsblobrestore_refused", &carries, None, false),
        // The store's directory may come from the environment, so leaving the bytes wins.
        into("tsblobrestore_without", &carries, Some(left.clone()), true),
        into("tsblobrestore_with", &carries, Some(copied.clone()), false),
        into("tsblobrestore_gone", &gone, None, false),
        into("tsblobrestore_none", &no_files, None, false),
    );

    let e = format!("{:#}", refused.0.unwrap_err());
    for part in ["1 file references", "--blob-dir", "--without-blobs"] {
        assert!(e.contains(part), "{e}");
    }
    let schemas: i64 = triplespace_cli::common::connect(&refused.1)
        .await
        .unwrap()
        .query_one(
            "SELECT count(*) FROM pg_namespace
             WHERE nspname IN ('log', 'ops', 'view', 'private')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(schemas, 0, "refused before the database was touched");

    assert_eq!(without.0.unwrap().files, Files::Carried(1));
    assert!(!left.exists());
    assert_eq!(with.0.unwrap().files, Files::Copied(1));
    assert_eq!(std::fs::read(object(&copied, &hash)).unwrap(), bytes);
    let listed = listed.0.unwrap();
    assert_eq!(listed.files, Files::Listed(1));
    assert!(listed.files_gone.is_some());
    none.0.unwrap();

    // The log of each is whole, so it is restored, no file is copied by its list, and no
    // store is asked for.
    let unread = dir.join("unread");
    let (named, torn, unnamed) = tokio::join!(
        into("tsblobrestore_other", &other, Some(unread.clone()), false),
        into("tsblobrestore_torn", &torn, Some(unread.clone()), false),
        into("tsblobrestore_unnamed", &other, None, false),
    );
    for (restored, _) in [named, torn, unnamed] {
        let restored = restored.unwrap();
        assert_eq!(restored.files, Files::None);
        assert!(
            restored
                .files_gone
                .unwrap()
                .contains("`blobs.txt` is changed")
        );
    }
    assert!(!unread.exists());
}

/// 12 §9 (0039 A25): a public export carries nothing of a file version the anonymous
/// reader may not see: a version whose content is hidden has its content withheld and
/// its hash left out of the list, a deleted file's versions are withheld whole, and an
/// export refuses to carry bytes at all.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_public_export_carries_no_hidden_or_deleted_version() {
    use triplespace_cli::blobs::{self, Carry};
    use triplespace_cli::log_bundle::{self, Export, Scope};

    let Some((database, key_file, store)) = setup("tsblobexport_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (_app, router) = site_app(&database, &key_file, &store).await;
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let (hidden, shown, gone) = (png(31), png(32), png(33));
    let sha = |b: &[u8]| scatter_blob::Sha256::of(b).hex();
    for (name, bytes) in [
        ("Kept.png", &hidden),
        ("Kept.png", &shown),
        ("Gone.png", &gone),
    ] {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", name),
                    ("comment", "A version"),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(bytes),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
    }
    let (db, connection) = tokio_postgres::connect(&database, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    // The bits a `record` ACL on the version's upload record sets (0023 §10): content and
    // comment hidden. No route writes one on an upload record yet (`revisiondelete` finds
    // the description page's revision), so the view's row is set as the moderation
    // projection would set it.
    let n = db
        .execute(
            "UPDATE view.file_version SET visibility = 3 WHERE tenant = $1 AND sha256 = $2",
            &[&TENANT, &sha(&hidden)],
        )
        .await
        .unwrap();
    assert_eq!(n, 1);
    let r = owner
        .post_api(
            "action=delete",
            &format!("title=File:Gone.png&reason=test&token={}", enc(&token)),
        )
        .await;
    assert!(r["error"].is_null(), "{r}");

    let dir = store.parent().unwrap().to_path_buf();
    let export = |carry: Option<Carry>, name: &'static str| {
        let args = Export {
            database: database.clone(),
            scope: Scope::Export,
            tenant: Some(TENANT.into()),
            out: dir.join(name),
            without_private: true,
            blobs: carry,
            blob_dir: Some(store.clone()),
        };
        async move { log_bundle::export(&args).await }
    };

    // The list names the one version anyone may read.
    export(Some(Carry::List), "public-list").await.unwrap();
    let listed: Vec<String> = blobs::read_list(&dir.join("public-list"))
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|(_, _, h)| h)
        .collect();
    assert_eq!(listed, vec![sha(&shown)]);

    // No bytes leave in a public export, whatever is asked.
    let e = export(Some(Carry::Include), "public-bytes")
        .await
        .unwrap_err();
    assert!(
        format!("{e:#}").contains("carries no files' bytes"),
        "{e:#}"
    );
    assert!(!dir.join("public-bytes").exists());
}

/// A browser with a new account, made through the API with the cheapest challenge.
async fn new_account(router: &Router, name: &str, password: &str) -> Browser {
    let mut a = Browser {
        router: router.clone(),
        cookie: None,
    };
    let v = a
        .api("action=query&meta=authmanagerinfo&amirequestsfor=create&amimergerequestfields=1")
        .await;
    let challenge = v["query"]["authmanagerinfo"]["fields"]["tschallengeid"]["value"]
        .as_str()
        .map(|id| {
            let bits = scatter_challenge::Challenge::parse(id).unwrap().bits;
            format!(
                "&tschallengeid={}&tschallengesolution={}",
                enc(id),
                scatter_challenge::solve(id, bits)
            )
        })
        .unwrap_or_default();
    let token = a.api("action=query&meta=tokens&type=createaccount").await["query"]["tokens"]
        ["createaccounttoken"]
        .as_str()
        .unwrap()
        .to_string();
    let r = a
        .post_api(
            "action=createaccount",
            &format!(
                "username={}&password={}&retype={}&createtoken={}&createreturnurl=https://{HOST}/{challenge}",
                enc(name),
                enc(password),
                enc(password),
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["createaccount"]["status"], "PASS", "{r}");
    a.login(name, password).await;
    a
}

/// 09 §6.3 (0122 A7): an uploader whose name is hidden is named by none of the answers
/// that describe a file version, `prop=imageinfo` and `GET /file/{title}`, to anyone
/// outside the group the name is hidden from; that group still reads it.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_hidden_uploader_is_named_to_no_one() {
    use triplespace_cli::settings;

    let Some((database, key_file, store)) = setup("tsuploadhidden_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    for (key, value) in [("challenge.bits", "8"), ("challenge.max_bits", "10")] {
        settings::run(settings::Settings::Set(settings::Set {
            at: settings::Where {
                key_file: key_file.clone(),
                database: database.clone(),
                tenant: Some(TENANT.into()),
                instance: false,
            },
            key: key.into(),
            value: value.into(),
            default: false,
            lock: false,
            tenancy: false,
            summary: None,
        }))
        .await
        .expect("settings set");
    }
    let router = site(&database, &key_file, &store).await;
    let mut owner = Browser {
        router: router.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let mut uploader = new_account(&router, "Uploader", "uploader-secret-1234").await;
    let rights = owner.api("action=query&meta=tokens&type=userrights").await["query"]["tokens"]
        ["userrightstoken"]
        .as_str()
        .unwrap()
        .to_string();
    for (user, group) in [("Uploader", "sysop"), ("Owner", "suppress")] {
        let r = owner
            .post_api(
                "action=userrights",
                &format!("user={user}&add={group}&token={}", enc(&rights)),
            )
            .await;
        assert!(r["error"].is_null(), "{r}");
    }
    let up_token = uploader.csrf().await;
    let r = uploader
        .multipart(
            "upload",
            &[
                ("filename", "Hidden.png"),
                ("ignorewarnings", "1"),
                ("token", &up_token),
            ],
            Some(&png(41)),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let mut anon = Browser {
        router: router.clone(),
        cookie: None,
    };
    let info = "action=query&prop=imageinfo&iiprop=user%7Cuserid&titles=File:Hidden.png";
    let i = anon.api(info).await;
    assert_eq!(
        i["query"]["pages"][0]["imageinfo"][0]["user"], "Uploader",
        "{i}"
    );

    let r = owner
        .post_api(
            "action=block",
            &format!("user=Uploader&hidename=1&token={}", enc(&token)),
        )
        .await;
    assert_eq!(r["block"]["hidename"], true, "{r}");
    let i = anon.api(info).await;
    let version = &i["query"]["pages"][0]["imageinfo"][0];
    assert_eq!(version["userhidden"], true, "{i}");
    assert!(version.get("user").is_none(), "{i}");
    assert!(version.get("userid").is_none(), "{i}");
    let r = anon
        .send("GET", "/w/rest.php/triplespace/v0/file/Hidden.png", None)
        .await;
    assert_eq!(r["title"], "Hidden.png", "{r}");
    assert_eq!(r["latest"]["user"]["name"], Value::Null, "{r}");
    assert_eq!(r["latest"]["user"]["id"], Value::Null, "{r}");
    assert!(!r.to_string().contains("Uploader"), "{r}");
    // The suppression group, which the name is hidden for, reads it.
    let i = owner.api(info).await;
    assert_eq!(
        i["query"]["pages"][0]["imageinfo"][0]["user"], "Uploader",
        "{i}"
    );
}

/// 16 §2.3; 10 §2.5: a file's page is moved after a version of it was uploaded. The move is
/// in the page's history and in the move log, from the title it left: the title before a
/// move is read from the page's own records, and an upload among them is not one.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_page_moved_after_an_upload_has_its_move_in_the_feed() {
    let Some((database, key_file, blobs)) = setup("tsuploadmove_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (_app, router) = site_app(&database, &key_file, &blobs).await;
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let r = owner
        .multipart(
            "upload",
            &[
                ("filename", "Before.png"),
                ("comment", "a scan"),
                ("ignorewarnings", "1"),
                ("token", &token),
            ],
            Some(&png(81)),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let r = owner
        .post_api(
            "action=move",
            &format!(
                "from=File:Before.png&to=File:After.png&noredirect=1&token={}",
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["move"]["to"], "File:After.png", "{r}");
    let log = owner
        .api("action=query&list=logevents&letype=move&leprop=title|details|type")
        .await;
    let event = &log["query"]["logevents"][0];
    assert_eq!(event["title"], "File:Before.png", "{log}");
    assert_eq!(event["params"]["target_title"], "File:After.png", "{log}");
    let h = owner
        .api("action=query&prop=revisions&titles=File:After.png&rvprop=ids|comment&rvlimit=10")
        .await;
    let latest = &h["query"]["pages"][0]["revisions"][0];
    assert!(
        latest["comment"]
            .as_str()
            .is_some_and(|c| c.contains("move")),
        "the newest revision is the move: {h}"
    );

    // 0126 §2 (A70): the upload's record erased after the move, a rebuild makes the page,
    // its move and its files as the erasure left them.
    let db = triplespace_cli::common::connect(&database).await.unwrap();
    let version = db
        .query_one(
            "SELECT partition, \"offset\" FROM view.file_version WHERE tenant = $1",
            &[&TENANT],
        )
        .await
        .unwrap();
    let (partition, offset) = (
        scatter_log_postgres::ids::partition_from_db(version.get(0)),
        version.get::<_, i64>(1),
    );
    let (status, _, answer) = owner
        .raw(
            "POST",
            &format!("/w/rest.php/triplespace/v0/record/{partition}/{offset}/erase"),
            &[],
            Some(serde_json::json!({
                "reason": "legal", "authority": "court:7", "token": token,
            })),
        )
        .await;
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    common::rebuilds_alike(&database, TENANT).await;
}

/// 12 §3.1; 0023 §5: the newest record of a file's page is often an upload,
/// which has no text. What reads the page's text without naming a revision, `action=parse`
/// and `appendtext`, reads its newest revision that has one, after the first upload, after
/// another version and after a move, and is refused only where that text is hidden.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_pages_text_is_read_past_its_uploads() {
    let Some((database, key_file, blobs)) = setup("tsuploadparse_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (_app, router) = site_app(&database, &key_file, &blobs).await;
    let mut anon = Browser {
        router: router.clone(),
        cookie: None,
    };
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let mut upload = async |fill: u8| {
        let r = owner
            .multipart(
                "upload",
                &[
                    ("filename", "Scan.png"),
                    ("text", "A scanned page."),
                    ("ignorewarnings", "1"),
                    ("token", &token),
                ],
                Some(&png(fill)),
            )
            .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
    };
    let mut parsed = async |title: &str, when: &str| {
        let r = anon
            .api(&format!(
                "action=parse&page={}&prop=wikitext|revid",
                enc(title)
            ))
            .await;
        assert_eq!(r["parse"]["wikitext"], "A scanned page.", "{when}: {r}");
    };
    upload(91).await;
    parsed("File:Scan.png", "after the first upload").await;
    upload(92).await;
    parsed("File:Scan.png", "after another version").await;

    // Text is added to what the page says, and not refused as missing.
    let r = owner
        .post_api(
            "action=edit",
            &format!(
                "title=File:Scan.png&appendtext=+More.&token={}",
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    let text = r["edit"]["newrevid"].as_u64().unwrap();
    let r = owner
        .multipart(
            "upload",
            &[
                ("filename", "Scan.png"),
                ("ignorewarnings", "1"),
                ("token", &token),
            ],
            Some(&png(93)),
        )
        .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let parse = "action=parse&page=File:Scan.png&prop=wikitext";
    let r = anon.api(parse).await;
    assert_eq!(r["parse"]["wikitext"], "A scanned page. More.", "{r}");

    // The text is hidden: the upload after it does not show it, nor the text before it.
    let r = owner
        .post_api(
            "action=revisiondelete",
            &format!(
                "type=revision&ids={text}&hide=content&token={}",
                enc(&token)
            ),
        )
        .await;
    assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    let r = anon.api(parse).await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
    common::rebuilds_alike(&database, TENANT).await;
    let r = anon.api(parse).await;
    assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
}
