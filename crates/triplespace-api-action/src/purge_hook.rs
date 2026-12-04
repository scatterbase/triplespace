//! The purge queue's consumer (03 §9.6; 0056 A30, A32): what reads `ops.purge` and tells
//! the cache in front of the instance to drop the responses a restriction, an erasure or
//! an `action=purge` made stale. Nothing in the instance serves from a cache, and the web
//! tier's own revalidates on every use (03 §10.2), so the one place a stale copy waits is
//! a caching proxy or CDN, and each has its own purge request. The hook is therefore
//! generic: a URL, a method, and the tags either as a JSON body, `{"tags": [...]}`, or
//! space-separated in a header the deployment names; the server's options say which
//! (23 §3.6).
//!
//! - A pass sends the tags queued since the hook's position, a tenant at a time, at most
//!   [`TAGS_PER_REQUEST`] a request, and moves the position only when every request was
//!   answered 2xx. A failed pass sends the same tags again: a purge is idempotent.
//! - The position is a row of `ops.purge_hook` for the hook's URL, locked for the pass, so
//!   that server processes take turns and a URL seen for the first time starts at the
//!   queue's end.
//! - `{tenant}` in the URL is replaced by the slug of the tenant whose tags a request
//!   carries (`_` for the instance's own).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use deadpool_postgres::Pool;

/// The rows of the queue one pass reads.
pub const BATCH: i64 = 500;

/// The tags one request carries: CDNs cap a purge request's tags, and 30 is under the
/// lowest cap in common use.
pub const TAGS_PER_REQUEST: usize = 30;

/// How long one request to the hook may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Where and how purges are sent.
#[derive(Debug, Clone)]
pub struct Hook {
    /// The URL a request goes to; `{tenant}` is replaced by the tenant's slug.
    pub url: String,
    /// The request's method: `POST`, or what the cache asks for (`PURGE`, `BAN`).
    pub method: reqwest::Method,
    /// The header that carries the tags, space-separated, with no body; `None` sends them
    /// as the JSON body `{"tags": [...]}`.
    pub tags_header: Option<String>,
    /// The `Authorization` header's value, if the cache asks for one.
    pub authorization: Option<String>,
}

impl Hook {
    /// The request that purges `tags` of `tenant`.
    fn request(
        &self,
        http: &reqwest::Client,
        tenant: &str,
        tags: &[&str],
    ) -> reqwest::RequestBuilder {
        let slug = if tenant.is_empty() { "_" } else { tenant };
        let url = self.url.replace("{tenant}", slug);
        let mut r = http.request(self.method.clone(), url).timeout(TIMEOUT);
        if let Some(a) = &self.authorization {
            r = r.header(reqwest::header::AUTHORIZATION, a);
        }
        match &self.tags_header {
            Some(h) => r.header(h.as_str(), tags.join(" ")),
            None => r
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(serde_json::json!({ "tags": tags }).to_string()),
        }
    }
}

/// One pass: sends what is queued past the hook's position and moves the position.
/// Answers the number of queue rows it covered; 0 when nothing waits, or when another
/// process holds the hook.
///
/// # Errors
///
/// The database's, or a request the hook did not answer 2xx, as text for the log. The
/// position has not moved, and the next pass sends the same rows.
// implements 0056 §7 (A32)
pub async fn pass(pool: &Pool, http: &reqwest::Client, hook: &Hook) -> Result<usize, String> {
    let sql = |e: tokio_postgres::Error| format!("purge hook: {e}");
    let mut client = pool.get().await.map_err(|e| format!("purge hook: {e}"))?;
    let tx = client.transaction().await.map_err(sql)?;
    tx.execute(
        "INSERT INTO ops.purge_hook (url, position)
         SELECT $1, coalesce(max(id), 0) FROM ops.purge
         ON CONFLICT (url) DO NOTHING",
        &[&hook.url],
    )
    .await
    .map_err(sql)?;
    let Some(row) = tx
        .query_opt(
            "SELECT position FROM ops.purge_hook WHERE url = $1 FOR UPDATE SKIP LOCKED",
            &[&hook.url],
        )
        .await
        .map_err(sql)?
    else {
        return Ok(0);
    };
    let position: i64 = row.get(0);
    let rows = tx
        .query(
            "SELECT id, tenant, tag FROM ops.purge WHERE id > $1 ORDER BY id LIMIT $2",
            &[&position, &BATCH],
        )
        .await
        .map_err(sql)?;
    let Some(last) = rows.last().map(|r| r.get::<_, i64>(0)) else {
        tx.commit().await.map_err(sql)?;
        return Ok(0);
    };
    let mut by_tenant: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in &rows {
        by_tenant.entry(r.get(1)).or_default().insert(r.get(2));
    }
    for (tenant, tags) in &by_tenant {
        let tags: Vec<&str> = tags.iter().map(String::as_str).collect();
        for chunk in tags.chunks(TAGS_PER_REQUEST) {
            let answer = hook
                .request(http, tenant, chunk)
                .send()
                .await
                .map_err(|e| format!("purge hook: {}", e.without_url()))?;
            if !answer.status().is_success() {
                return Err(format!(
                    "purge hook: answered {} for {} tag(s) of tenant {tenant:?}",
                    answer.status(),
                    chunk.len()
                ));
            }
        }
    }
    tx.execute(
        "UPDATE ops.purge_hook SET position = $2, updated = now() WHERE url = $1",
        &[&hook.url, &last],
    )
    .await
    .map_err(sql)?;
    tx.commit().await.map_err(sql)?;
    Ok(rows.len())
}

impl Hook {
    /// A hook from the server's options (`purge.url`, `purge.method`, `purge.tags_header`
    /// and the contents of `purge.authorization_file`).
    ///
    /// # Errors
    ///
    /// A URL that is not `http` or `https`, a method that is not a token, or a header
    /// name or value that HTTP does not allow, as text naming the option.
    pub fn new(
        url: &str,
        method: &str,
        tags_header: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<Self, String> {
        let parsed = url::Url::parse(&url.replace("{tenant}", "t"))
            .map_err(|e| format!("purge.url: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("purge.url: not an http or https URL".into());
        }
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| format!("purge.method: {method:?} is not an HTTP method"))?;
        if let Some(h) = tags_header {
            reqwest::header::HeaderName::from_bytes(h.as_bytes())
                .map_err(|_| format!("purge.tags_header: {h:?} is not a header name"))?;
        }
        if let Some(a) = authorization {
            reqwest::header::HeaderValue::from_str(a)
                .map_err(|_| "purge.authorization_file: not a header value".to_string())?;
        }
        Ok(Self {
            url: url.to_string(),
            method,
            tags_header: tags_header.map(str::to_string),
            authorization: authorization.map(str::to_string),
        })
    }
}

/// The HTTP client a hook's requests go through.
#[must_use]
pub fn client() -> reqwest::Client {
    reqwest::Client::new()
}

/// How long the hook waits before looking at the queue again, when the last pass found
/// nothing or failed: the longest a purge waits to be sent.
pub const IDLE: Duration = Duration::from_secs(2);

/// Runs passes for as long as the server does, at once while a pass was full and every
/// [`IDLE`] otherwise. A failure is reported on standard error, once until the hook
/// answers again, and tried again.
pub async fn run_forever(pool: Pool, hook: Hook) {
    let http = client();
    let mut failing = false;
    loop {
        match pass(&pool, &http, &hook).await {
            Ok(n) => {
                if failing {
                    eprintln!("purge hook: answering again");
                    failing = false;
                }
                if i64::try_from(n).is_ok_and(|n| n >= BATCH) {
                    continue;
                }
            }
            Err(e) => {
                if !failing {
                    eprintln!("{e}");
                    failing = true;
                }
            }
        }
        tokio::time::sleep(IDLE).await;
    }
}
