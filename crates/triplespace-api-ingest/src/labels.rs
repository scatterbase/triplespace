//! The label cache (0070 §4, A13; 05 §5.6): labels of foreign and source entities the
//! instance does not hold, read from the provider's or source's wiki with
//! `wbgetentities&props=labels` for display, and kept for `entities.label_ttl` (default
//! seven days). A label from it is never a term: it is not written to `view.term`, to
//! search or to RDF.
//!
//! The cache is in the process, keyed by the entity as stored and the language chain, and
//! by tenant for a source's entities, whose names are the tenant's (05 §6.4). An entity
//! the wiki reports missing is kept as having no labels, so that it is not asked for again
//! until the entry expires. A request is bounded: at most [`MAX_FETCH`] entities are asked
//! upstream per call, each request within [`TIMEOUT`], and what a failed or slow request
//! leaves out is shown as its bare ID and asked again next time. The requests carry no
//! `maxlag`: a reader is waiting for them (0070 A13).
//!
//! **Titles of remote pages** are kept the same way (0110 A11): a remote key
//! (`remote:wikimedia:enwiki-p12`) with no stored label is shown by its page's title, read
//! from its site's Action API with `action=query` by page or revision number. A title is
//! in its site's language and not in a chain, so its entry has no chain; a page the site
//! does not have is kept as having no title.
//!
//! implements 0070 §4 (A13)

use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use scatter_keyed::remote::{HostRegistry, Kind, RemoteKey, SiteList};
use scatter_providers::Registry;
use scatter_wikibase_model::id::EntityId;
use tokio_postgres::GenericClient;
use triplespace_upstream::Wiki;

/// The most entities one call asks upstream for.
pub const MAX_FETCH: usize = 100;

/// How long one upstream request may take before its entities are left bare.
pub const TIMEOUT: Duration = Duration::from_secs(3);

/// `entities.label_ttl`'s default (0070 §4).
pub const LABEL_TTL: Duration = Duration::from_hours(7 * 24);

/// Entries kept before the expired ones are swept out.
const SWEEP_AT: usize = 50_000;

/// (tenant for a source's entity, else `""`; the stored ID; the chain, `|`-joined).
type Key = (String, String, String);

/// Labels by language, and when they were read.
type Entry = (Instant, BTreeMap<String, String>);

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    /// Labels a test has put in place of upstream's, by stored ID, in every chain.
    pinned: HashMap<String, BTreeMap<String, String>>,
    /// One client per API endpoint, so that requests share connections.
    wikis: HashMap<String, Wiki>,
}

impl Cache {
    /// The labels held for a key: those a test put in place, else an unexpired entry.
    fn held(&self, key: &Key, ttl: Duration) -> Option<&BTreeMap<String, String>> {
        self.pinned.get(&key.1).or_else(|| {
            self.entries
                .get(key)
                .filter(|(at, _)| at.elapsed() < ttl)
                .map(|(_, labels)| labels)
        })
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `entities.label_ttl` for `tenant`, else the instance's, else seven days.
async fn ttl<C: GenericClient>(client: &C, tenant: &str) -> Duration {
    crate::shallow::site_value(client, tenant, "entities.label_ttl")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_string))
        .and_then(|s| triplespace_accounts::settings::value::duration_seconds(&s))
        .map_or(LABEL_TTL, Duration::from_secs_f64)
}

/// The labels in `chain` of `ids` (stored IDs, `WDQ42` or `lb:Q42`) that belong to a
/// provider or source with an `api`, from the cache or, for at most [`MAX_FETCH`] of
/// them, from upstream; `agent` is the User-Agent upstream sees. An ID left out has no
/// label to show, for now.
pub async fn labels<C: GenericClient>(
    client: &C,
    registry: &Registry,
    tenant: &str,
    ids: &[EntityId],
    chain: &[String],
    agent: &str,
) -> BTreeMap<String, BTreeMap<String, String>> {
    let joined = chain.join("|");
    let ttl = ttl(client, tenant).await;
    let mut out = BTreeMap::new();
    // Per API endpoint: (stored ID, upstream ID, key) to ask for.
    let mut wanted: BTreeMap<String, Vec<(String, String, Key)>> = BTreeMap::new();
    let mut asking = 0;
    {
        let c = cache();
        for id in ids {
            let Ok(f) = registry.parse_foreign_id(id.as_str()) else {
                continue;
            };
            let p = f.provider();
            let Some(api) = p.api.as_ref().filter(|_| !p.retired) else {
                continue;
            };
            let scope = if p.source { tenant } else { "" };
            let key: Key = (scope.to_string(), id.as_str().to_string(), joined.clone());
            match c.held(&key, ttl) {
                Some(labels) => {
                    out.insert(id.as_str().to_string(), labels.clone());
                }
                _ if asking < MAX_FETCH => {
                    asking += 1;
                    wanted.entry(api.clone()).or_default().push((
                        id.as_str().to_string(),
                        f.upstream_id(),
                        key,
                    ));
                }
                _ => {}
            }
        }
    }
    for (api, entities) in wanted {
        let wiki = {
            let mut c = cache();
            match c.wikis.get(&api) {
                Some(w) => w.clone(),
                None => match Wiki::new(&api, agent) {
                    Ok(w) => {
                        c.wikis.insert(api.clone(), w.clone());
                        w
                    }
                    Err(_) => continue,
                },
            }
        };
        for chunk in entities.chunks(wiki.ids_limit()) {
            let params = [
                ("action", "wbgetentities".into()),
                ("props", "labels".into()),
                ("languages", joined.clone()),
                (
                    "ids",
                    chunk
                        .iter()
                        .map(|(_, u, _)| u.as_str())
                        .collect::<Vec<_>>()
                        .join("|"),
                ),
            ];
            let Ok(Ok(body)) = tokio::time::timeout(TIMEOUT, wiki.get_interactive(&params)).await
            else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) else {
                continue;
            };
            let mut c = cache();
            if c.entries.len() >= SWEEP_AT {
                c.entries.retain(|_, (at, _)| at.elapsed() < ttl);
                if c.entries.len() >= SWEEP_AT {
                    c.entries.clear();
                }
            }
            for (stored, upstream, key) in chunk {
                let Some(e) = v.pointer(&format!("/entities/{upstream}")) else {
                    continue;
                };
                let labels: BTreeMap<String, String> = e
                    .get("labels")
                    .and_then(serde_json::Value::as_object)
                    .into_iter()
                    .flatten()
                    .filter_map(|(lang, l)| {
                        l.get("value")
                            .and_then(serde_json::Value::as_str)
                            .map(|s| (lang.clone(), s.to_string()))
                    })
                    .collect();
                c.entries
                    .insert(key.clone(), (Instant::now(), labels.clone()));
                out.insert(stored.clone(), labels);
            }
        }
    }
    out
}

/// The chain slot of a title's cache entry: no language code holds `#`.
const TITLE_SLOT: &str = "#title";

/// A remote page's title, as its site gives it (0110 A11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Title {
    /// The title, with its namespace prefix where it has one.
    pub title: String,
    /// The site's content language, where its site list names one.
    pub language: Option<String>,
}

/// Where a remote key's site is asked: its Action API and its content language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The API's URL.
    pub api: String,
    /// The site's content language.
    pub language: Option<String>,
}

/// The endpoint of a remote key's site (0110 A11): the host's API template over the base
/// URL its site list gives the site. `None` for a host without a template or a site its
/// list does not name, whose keys are then shown by number.
#[must_use]
pub fn endpoint(key: &RemoteKey<'_>) -> Option<Endpoint> {
    let site = match key.host.sites? {
        SiteList::SiteAliases => {
            scatter_wikibase_model::SiteRegistry::default_registry().by_id(&key.site)?
        }
    };
    Some(Endpoint {
        api: key.host.api(&format!("https://{}", site.host))?,
        language: site.language.clone(),
    })
}

/// The remote key an entity ID holds; `None` for any other ID.
fn remote_key(id: &EntityId) -> Option<RemoteKey<'static>> {
    let (prefix, key) = id.as_str().split_once(':')?;
    (prefix == "remote")
        .then(|| HostRegistry::default_registry().parse_key(key).ok())
        .flatten()
}

/// The titles in an `action=query` answer (`formatversion=2`), by the number asked: a
/// page's by its page ID, or by each of its revisions' IDs where revisions were asked for.
/// A number the site does not have is left out.
#[must_use]
pub fn titles_in(body: &serde_json::Value, kind: Kind) -> BTreeMap<u64, String> {
    let mut out = BTreeMap::new();
    let pages = body
        .pointer("/query/pages")
        .and_then(serde_json::Value::as_array);
    for page in pages.into_iter().flatten() {
        if page.get("missing").is_some() || page.get("invalid").is_some() {
            continue;
        }
        let Some(title) = page.get("title").and_then(serde_json::Value::as_str) else {
            continue;
        };
        match kind {
            Kind::Page => {
                if let Some(n) = page.get("pageid").and_then(serde_json::Value::as_u64) {
                    out.insert(n, title.to_string());
                }
            }
            Kind::Revision => {
                let revisions = page.get("revisions").and_then(serde_json::Value::as_array);
                for r in revisions.into_iter().flatten() {
                    if let Some(n) = r.get("revid").and_then(serde_json::Value::as_u64) {
                        out.insert(n, title.to_string());
                    }
                }
            }
        }
    }
    out
}

/// A remote key to ask its site about: the stored ID, the page's or revision's number, and
/// the site's language.
type Asked = (String, u64, Option<String>);

/// The client for an API endpoint, one per endpoint so that requests share connections.
fn wiki_for(api: &str, agent: &str) -> Option<Wiki> {
    let mut c = cache();
    if let Some(w) = c.wikis.get(api) {
        return Some(w.clone());
    }
    let w = Wiki::new(api, agent).ok()?;
    c.wikis.insert(api.to_string(), w.clone());
    Some(w)
}

/// One request for the titles of `chunk`, all pages or all revisions of one site, by
/// number. `None` where the site did not answer in time or answered with something other
/// than the API's result (an error, a block), which is then not kept as "no such page".
async fn ask_titles(wiki: &Wiki, kind: Kind, chunk: &[Asked]) -> Option<BTreeMap<u64, String>> {
    let numbers = chunk
        .iter()
        .map(|(_, n, _)| n.to_string())
        .collect::<Vec<_>>()
        .join("|");
    let mut params = vec![("action", "query".to_string())];
    match kind {
        Kind::Page => params.push(("pageids", numbers)),
        Kind::Revision => {
            params.push(("revids", numbers));
            params.push(("prop", "revisions".into()));
            params.push(("rvprop", "ids".into()));
        }
    }
    let body = tokio::time::timeout(TIMEOUT, wiki.get_interactive(&params))
        .await
        .ok()?
        .ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&body).ok()?;
    v.get("query")?;
    Some(titles_in(&v, kind))
}

/// The titles of the remote keys among `ids`, from the cache or, for at most
/// [`MAX_FETCH`] of them, from their sites; `agent` is the User-Agent the sites see. An
/// ID left out has no title to show, for now or because its site has no such page.
pub async fn titles<C: GenericClient>(
    client: &C,
    tenant: &str,
    ids: &[EntityId],
    agent: &str,
) -> BTreeMap<String, Title> {
    titles_from(client, tenant, ids, agent, &endpoint).await
}

/// [`titles`], with where each key's site is asked given by `endpoint`: a tenant's own
/// hosts will bring their own (0110 A3), and a test names a site it serves itself.
pub async fn titles_from<C: GenericClient>(
    client: &C,
    tenant: &str,
    ids: &[EntityId],
    agent: &str,
    endpoint: &(dyn Fn(&RemoteKey<'_>) -> Option<Endpoint> + Sync),
) -> BTreeMap<String, Title> {
    let ttl = ttl(client, tenant).await;
    let mut out = BTreeMap::new();
    // Per API endpoint and kind, what to ask for.
    let mut wanted: BTreeMap<(String, bool), Vec<Asked>> = BTreeMap::new();
    let mut asking = 0;
    {
        let c = cache();
        for id in ids {
            let Some(key) = remote_key(id) else { continue };
            let Some(at) = endpoint(&key) else { continue };
            let slot: Key = (String::new(), id.as_str().to_string(), TITLE_SLOT.into());
            match c.entries.get(&slot) {
                Some((read, held)) if read.elapsed() < ttl => {
                    if let Some(title) = held.values().next() {
                        out.insert(
                            id.as_str().to_string(),
                            Title {
                                title: title.clone(),
                                language: at.language,
                            },
                        );
                    }
                }
                _ if asking < MAX_FETCH => {
                    asking += 1;
                    wanted
                        .entry((at.api, key.kind == Kind::Revision))
                        .or_default()
                        .push((id.as_str().to_string(), key.number, at.language));
                }
                _ => {}
            }
        }
    }
    for ((api, revisions), keys) in wanted {
        let Some(wiki) = wiki_for(&api, agent) else {
            continue;
        };
        let kind = if revisions {
            Kind::Revision
        } else {
            Kind::Page
        };
        for chunk in keys.chunks(wiki.ids_limit()) {
            let Some(found) = ask_titles(&wiki, kind, chunk).await else {
                continue;
            };
            let mut c = cache();
            if c.entries.len() >= SWEEP_AT {
                c.entries.retain(|_, (at, _)| at.elapsed() < ttl);
                if c.entries.len() >= SWEEP_AT {
                    c.entries.clear();
                }
            }
            for (stored, number, language) in chunk {
                let slot: Key = (String::new(), stored.clone(), TITLE_SLOT.into());
                let mut held = BTreeMap::new();
                if let Some(title) = found.get(number) {
                    held.insert(String::new(), title.clone());
                    out.insert(
                        stored.clone(),
                        Title {
                            title: title.clone(),
                            language: language.clone(),
                        },
                    );
                }
                c.entries.insert(slot, (Instant::now(), held));
            }
        }
    }
    out
}

/// Forgets the cached titles of `ids`, so that the next read asks their sites again: what a
/// purge does to the remote pages it names (0110 A12).
pub fn forget_titles(ids: &[EntityId]) {
    let mut c = cache();
    for id in ids {
        c.entries
            .remove(&(String::new(), id.as_str().to_string(), TITLE_SLOT.into()));
    }
}

/// Forgets every cached label and title, and every label [`remember`] put in place: for
/// tests, which share the process's cache.
#[doc(hidden)]
pub fn forget() {
    let mut c = cache();
    c.entries.clear();
    c.pinned.clear();
}

/// Puts an entity's labels, by language, in place of its wiki's, in every chain and
/// until [`forget`]: for tests, so that a page naming a foreign entity is drawn the same
/// whether or not its wiki can be reached.
#[doc(hidden)]
pub fn remember(id: &str, labels: &[(&str, &str)]) {
    cache().pinned.insert(
        id.to_string(),
        labels
            .iter()
            .map(|(lang, value)| ((*lang).to_string(), (*value).to_string()))
            .collect(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 0110 A11: a Wikimedia site is asked at its own API, in its own language.
    #[test]
    fn a_site_is_asked_at_its_own_api() {
        let hosts = HostRegistry::default_registry();
        let en = endpoint(&hosts.parse_key("wikimedia:enwiki-p12").unwrap()).unwrap();
        assert_eq!(en.api, "https://en.wikipedia.org/w/api.php");
        assert_eq!(en.language.as_deref(), Some("en"));
        let de = endpoint(&hosts.parse_key("wikimedia:dewiki-r7").unwrap()).unwrap();
        assert_eq!(de.api, "https://de.wikipedia.org/w/api.php");
        // A site the list does not name is not asked, and is shown by number.
        assert_eq!(
            endpoint(&hosts.parse_key("wikimedia:nosuchwiki-p1").unwrap()),
            None
        );
    }

    /// 0110 A11: a page's title by its page ID; a missing page has none.
    #[test]
    fn titles_of_pages() {
        let body = json!({"batchcomplete": true, "query": {"pages": [
            {"pageid": 12, "ns": 0, "title": "Anarchism"},
            {"pageid": 148_809, "ns": 1, "title": "Talk:Judith Butler"},
            {"pageid": 999_999_999, "missing": true},
        ]}});
        let found = titles_in(&body, Kind::Page);
        assert_eq!(found.get(&12).map(String::as_str), Some("Anarchism"));
        assert_eq!(
            found.get(&148_809).map(String::as_str),
            Some("Talk:Judith Butler")
        );
        assert_eq!(found.len(), 2);
    }

    /// 0110 A11: a revision's title is its page's, by the revision's own ID.
    #[test]
    fn titles_of_revisions() {
        let body = json!({"batchcomplete": true, "query": {
        "badrevids": {"5": {"revid": 5, "missing": true}},
        "pages": [
            {"pageid": 12, "ns": 0, "title": "Anarchism",
             "revisions": [{"revid": 345, "parentid": 344}, {"revid": 346, "parentid": 345}]},
        ]}});
        let found = titles_in(&body, Kind::Revision);
        assert_eq!(found.get(&345).map(String::as_str), Some("Anarchism"));
        assert_eq!(found.get(&346).map(String::as_str), Some("Anarchism"));
        assert!(!found.contains_key(&5) && !found.contains_key(&12));
        assert!(titles_in(&json!({"error": {"code": "ratelimited"}}), Kind::Page).is_empty());
    }

    #[test]
    fn only_remote_keys_are_asked() {
        let id = |s: &str| EntityId::parse(s).unwrap();
        assert!(remote_key(&id("remote:wikimedia:enwiki-p12")).is_some());
        assert!(remote_key(&id("domain:example.org")).is_none());
        assert!(remote_key(&id("Q5")).is_none());
        assert!(remote_key(&id("remote:wikimedia:enwiki-p012")).is_none());
    }
}
