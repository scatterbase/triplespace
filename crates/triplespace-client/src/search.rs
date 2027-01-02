//! `wbsearchentities` and `list=prefixsearch`: the site's search (0010 §3; 0047 §9),
//! entities by label and alias, and document pages by title.

use std::fmt::Write as _;

use percent_encoding::utf8_percent_encode;
use serde_json::Value;

use crate::api::{CacheInfo, Fetched, check};
use crate::entity::QUERY;
use crate::transport::ClientError;
use crate::{Client, Incoming};

/// One search result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hit {
    /// The entity ID.
    pub id: String,
    /// The page title (`Item:Q6`).
    pub title: String,
    /// The label to show, with its language.
    pub label: Option<(String, String)>,
    /// The description to show, with its language.
    pub description: Option<(String, String)>,
    /// What matched: `label`, `alias` or `entityId`.
    pub match_type: String,
    /// The text that matched, with its language.
    pub match_text: (String, String),
}

/// A page of results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hits {
    /// The results.
    pub hits: Vec<Hit>,
    /// The offset of the next page, where there is one.
    pub next: Option<u32>,
}

/// One document page a title search found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageHit {
    /// The title, prefixed (`Project:About`).
    pub title: String,
    /// The namespace.
    pub ns: i64,
    /// The page ID.
    pub page_id: u64,
    /// Where its text holds the words asked for, around the first of them, as plain
    /// text; `list=search` alone gives one.
    pub snippet: Option<String>,
}

/// A page of `list=prefixsearch` or `list=search` results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageHits {
    /// The results.
    pub hits: Vec<PageHit>,
    /// The offset of the next page, where there is one.
    pub next: Option<u32>,
}

/// An API snippet as plain text: the marks around the words taken off, the entities read.
fn plain_snippet(html: &str) -> String {
    html.replace("<span class=\"searchmatch\">", "")
        .replace("</span>", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

/// The results of a `list=prefixsearch` response, or with `list` as `search` and `sr`,
/// of a `list=search` one.
fn page_hits_of(v: &Value, list: &str, prefix: &str) -> PageHits {
    let hits = v["query"][list]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|h| {
                    Some(PageHit {
                        title: h["title"].as_str()?.to_string(),
                        ns: h["ns"].as_i64().unwrap_or(0),
                        page_id: h["pageid"].as_u64().unwrap_or(0),
                        snippet: h["snippet"]
                            .as_str()
                            .map(plain_snippet)
                            .filter(|s| !s.is_empty()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let next = v["continue"][format!("{prefix}offset")]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());
    PageHits { hits, next }
}

fn pair(v: &Value) -> Option<(String, String)> {
    Some((
        v["value"].as_str()?.to_string(),
        v["language"].as_str().unwrap_or_default().to_string(),
    ))
}

/// The results of a `wbsearchentities` response.
fn hits_of(v: &Value) -> Hits {
    let hits = v["search"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|h| {
                    Some(Hit {
                        id: h["id"].as_str()?.to_string(),
                        title: h["title"].as_str().unwrap_or_default().to_string(),
                        label: pair(&h["display"]["label"]),
                        description: pair(&h["display"]["description"]),
                        match_type: h["match"]["type"].as_str().unwrap_or("label").to_string(),
                        match_text: (
                            h["match"]["text"].as_str().unwrap_or_default().to_string(),
                            h["match"]["language"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string(),
                        ),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let next = v["search-continue"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());
    Hits { hits, next }
}

impl Client {
    /// `wbsearchentities` for `search` among entities of `entity_type` (`item`,
    /// `property`, `domain`), labels and aliases in `language` and its fallbacks, from
    /// `offset`, at most `limit`.
    pub async fn search(
        &self,
        incoming: &Incoming,
        search: &str,
        language: &str,
        entity_type: &str,
        limit: u32,
        offset: u32,
    ) -> Result<Fetched<Hits>, ClientError> {
        let mut q = format!(
            "/w/api.php?action=wbsearchentities&format=json&formatversion=2&search={}&language={}&type={}&limit={limit}",
            utf8_percent_encode(search, QUERY),
            utf8_percent_encode(language, QUERY),
            utf8_percent_encode(entity_type, QUERY),
        );
        if offset > 0 {
            let _ = write!(q, "&continue={offset}");
        }
        let r = self.get(incoming, &q).await?;
        let v = check(&r)?;
        Ok(Fetched {
            value: hits_of(&v),
            cache: CacheInfo::of(&r),
        })
    }

    /// `list=prefixsearch` for `search` among document pages: every namespace that holds
    /// pages unless the text begins with a namespace prefix, from `offset`, at most
    /// `limit`.
    ///
    /// # Errors
    ///
    /// The API's refusal, or the API away or unreadable.
    pub async fn prefix_search(
        &self,
        incoming: &Incoming,
        search: &str,
        limit: u32,
        offset: u32,
    ) -> Result<Fetched<PageHits>, ClientError> {
        let mut q = format!(
            "/w/api.php?action=query&list=prefixsearch&format=json&formatversion=2&pssearch={}&psnamespace=*&pslimit={limit}",
            utf8_percent_encode(search, QUERY),
        );
        if offset > 0 {
            let _ = write!(q, "&psoffset={offset}");
        }
        let r = self.get(incoming, &q).await?;
        let v = check(&r)?;
        Ok(Fetched {
            value: page_hits_of(&v, "prefixsearch", "ps"),
            cache: CacheInfo::of(&r),
        })
    }

    /// `list=search` for `search` among document pages: those whose title or text holds
    /// its words, or whose title begins with it, in every namespace that holds pages
    /// unless the text begins with a namespace prefix, from `offset`, at most `limit`.
    ///
    /// # Errors
    ///
    /// The API's refusal, or the API away or unreadable.
    pub async fn text_search(
        &self,
        incoming: &Incoming,
        search: &str,
        limit: u32,
        offset: u32,
    ) -> Result<Fetched<PageHits>, ClientError> {
        let mut q = format!(
            "/w/api.php?action=query&list=search&format=json&formatversion=2&srsearch={}&srnamespace=*&srprop=snippet&srinfo=&srlimit={limit}",
            utf8_percent_encode(search, QUERY),
        );
        if offset > 0 {
            let _ = write!(q, "&sroffset={offset}");
        }
        let r = self.get(incoming, &q).await?;
        let v = check(&r)?;
        Ok(Fetched {
            value: page_hits_of(&v, "search", "sr"),
            cache: CacheInfo::of(&r),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_parse_the_wikibase_shape() {
        let h = hits_of(&serde_json::json!({
            "search": [{
                "id": "Q6", "title": "Item:Q6",
                "display": {"label": {"value": "Six", "language": "en"},
                            "description": {"value": "a number", "language": "en"}},
                "match": {"type": "alias", "language": "en", "text": "half dozen"}
            }, {"id": "Q7", "title": "Item:Q7", "display": {}, "match": {"type": "label", "language": "mul", "text": "Q"}}],
            "search-continue": 7
        }));
        assert_eq!(h.hits.len(), 2);
        assert_eq!(h.hits[0].label, Some(("Six".into(), "en".into())));
        assert_eq!(h.hits[0].match_type, "alias");
        assert_eq!(h.hits[1].label, None);
        assert_eq!(h.next, Some(7));
    }

    #[test]
    fn page_results_parse_the_mediawiki_shape() {
        let h = page_hits_of(
            &serde_json::json!({
                "query": {"prefixsearch": [
                    {"ns": 4, "title": "Project:About", "pageid": 12},
                    {"ns": 0, "title": "Abstract", "pageid": 3}
                ]},
                "continue": {"psoffset": 2, "continue": "-||"}
            }),
            "prefixsearch",
            "ps",
        );
        assert_eq!(h.hits.len(), 2);
        assert_eq!(
            (h.hits[0].ns, h.hits[0].title.as_str(), h.hits[0].page_id),
            (4, "Project:About", 12)
        );
        assert_eq!(h.next, Some(2));
        assert_eq!(h.hits[0].snippet, None);
        assert_eq!(
            page_hits_of(
                &serde_json::json!({"query": {"prefixsearch": []}}),
                "prefixsearch",
                "ps"
            )
            .next,
            None
        );
    }

    // 0014 §8: `list=search` results carry a snippet, read as plain text.
    #[test]
    fn text_results_carry_a_plain_snippet() {
        let h = page_hits_of(
            &serde_json::json!({
                "query": {"search": [
                    {"ns": 4, "title": "Project:About", "pageid": 12,
                     "snippet": "An <span class=\"searchmatch\">open</span> library &amp; more, 1 &lt; 2"},
                    {"ns": 0, "title": "Open", "pageid": 3, "snippet": ""}
                ]},
                "continue": {"sroffset": 20, "continue": "-||"}
            }),
            "search",
            "sr",
        );
        assert_eq!(
            h.hits[0].snippet.as_deref(),
            Some("An open library & more, 1 < 2")
        );
        assert_eq!(h.hits[1].snippet, None);
        assert_eq!(h.next, Some(20));
    }
}
