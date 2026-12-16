//! The layout of an L1 key (0119 §6; 03 §9.4): `c{epoch}:{tenant}:{key}`.
//!
//! `{epoch}` is the instance-wide cache epoch ([`crate::epoch`]), so a key written before
//! a projection rebuild never matches a body after it. `{tenant}` is the tenant's slug for
//! a tenant-specific value and empty for a shared one (`c7::e:Q42:…`), so that one pattern
//! finds an ID's keys across tenants. `{key}` is one of the keys of 03 §12.1. The keys of
//! 03 §12.3, which are not caches, carry neither prefix.

/// A cache key: `c{epoch}:{tenant}:{key}`, `tenant` `None` for a shared value.
#[must_use]
pub fn cached(epoch: i64, tenant: Option<&str>, key: &str) -> String {
    format!("c{epoch}:{}:{key}", tenant.unwrap_or_default())
}

/// The pattern that finds `key`'s prefix under `epoch` for every tenant and the shared
/// value: `c{epoch}:*:{prefix}*`, for `SCAN … MATCH` (03 §9.6 step 2). Glob metacharacters
/// in `prefix` are escaped, so an ID matches only itself.
#[must_use]
pub fn every_tenant(epoch: i64, prefix: &str) -> String {
    format!("c{epoch}:*:{}*", escape(prefix))
}

/// `s` with the glob metacharacters of `MATCH` (`*`, `?`, `[`, `]`, `\`) escaped.
#[must_use]
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `s` as one segment of a key, whatever it holds: `%` and `:` percent-encoded (`%25`,
/// `%3A`), so that a `:` in free text never splits it into two segments and two segment
/// lists never make one key, then the glob metacharacters [`escape`]d, so that a pattern
/// over the key's other segments matches it only as itself.
#[must_use]
pub fn segment(s: &str) -> String {
    escape(&s.replace('%', "%25").replace(':', "%3A"))
}

/// Whether `key` matches the glob `pattern` as `MATCH` reads it, for the patterns this
/// crate writes: `*`, `?` and `\`-escapes (no classes). Used to match one scan's keys
/// against a batch of patterns in the process (03 §9.6 step 2).
#[must_use]
pub fn matches(pattern: &str, key: &str) -> bool {
    fn go(p: &[u8], k: &[u8]) -> bool {
        match p.split_first() {
            None => k.is_empty(),
            Some((b'*', rest)) => (0..=k.len()).any(|i| go(rest, &k[i..])),
            Some((b'?', rest)) => !k.is_empty() && go(rest, &k[1..]),
            Some((b'\\', rest)) if !rest.is_empty() => {
                k.first() == Some(&rest[0]) && go(&rest[1..], &k[1..])
            }
            Some((c, rest)) => k.first() == Some(c) && go(rest, &k[1..]),
        }
    }
    go(pattern.as_bytes(), key.as_bytes())
}

/// The keys of §12.1 that begin with a page's ID, which a `page:{id}` tag deletes.
const PAGE_KEYS: [&str; 6] = ["p", "css", "th", "tp", "sc", "sp"];

/// The patterns of the keys a purge-queue tag deletes, under `epoch` and every tenant
/// segment (03 §9.6 step 2): `entity:{id}` the ID's `e:`, `t:` and `prov:` keys;
/// `page:{id}` every key that begins with the page's ID; `record:{partition}:{offset}` the
/// record's `d:` keys; `file:{tenant}:{page id}` the file's `fi:` keys;
/// `suggest:{tenant}` the tenant's `sug:` keys, which name no entity and are queued by an
/// erasure of an entity's terms, since no generation or epoch in them moves with it. Any
/// other tag, a tenant's, a namespace's or a set's, deletes nothing, since its visibility
/// epoch or the generations it bumped have already made every entry under it unreachable.
#[must_use]
pub fn purge_patterns(epoch: i64, tag: &str) -> Vec<String> {
    let under = |rest: String| format!("c{epoch}:*:{rest}:*");
    let Some((kind, rest)) = tag.split_once(':') else {
        return Vec::new();
    };
    let id = escape(rest);
    match kind {
        "entity" => vec![
            under(format!("e:{id}")),
            under(format!("t:*:{id}")),
            under(format!("prov:{id}")),
        ],
        "page" => PAGE_KEYS
            .iter()
            .map(|k| under(format!("{k}:{id}")))
            .collect(),
        "record" => vec![under(format!("d:{id}"))],
        "file" => vec![under(format!("fi:{id}"))],
        "suggest" => vec![format!("c{epoch}:{id}:sug:*")],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{cached, escape, every_tenant, matches, purge_patterns, segment};

    // 0119 §6: the epoch, then the tenant, empty for a shared value, then the key.
    #[test]
    fn layout() {
        assert_eq!(cached(7, Some("lb"), "e:Q42:0:3"), "c7:lb:e:Q42:0:3");
        assert_eq!(cached(7, None, "e:WDQ42:0:3"), "c7::e:WDQ42:0:3");
    }

    // 03 §9.6 step 2: one pattern finds an ID's keys under every tenant and the shared
    // value, and no other ID's.
    #[test]
    fn a_pattern_finds_every_tenants_keys_and_only_them() {
        let p = every_tenant(7, "e:Q42:");
        assert!(matches(&p, "c7:lb:e:Q42:0:3"));
        assert!(matches(&p, "c7::e:Q42:1:9"));
        assert!(!matches(&p, "c7:lb:e:Q420:0:3"));
        assert!(!matches(&p, "c6:lb:e:Q42:0:3"));
        assert!(!matches(&p, "c7:lb:t:en:Q42:0:3"));
    }

    #[test]
    fn metacharacters_are_escaped() {
        assert_eq!(escape("a*b?[c]\\"), "a\\*b\\?\\[c\\]\\\\");
        let p = every_tenant(1, "sug:en:item:Q*");
        assert!(matches(&p, "c1::sug:en:item:Q*x"));
        assert!(!matches(&p, "c1::sug:en:item:Qx"));
    }

    // 03 §12.1: a segment holding `:` stays one segment, so free text in the middle of a
    // key cannot make it collide with another segment list's key.
    #[test]
    fn a_segment_holds_its_colons() {
        assert_eq!(segment("en"), "en");
        assert_eq!(segment("a:b"), "a%3Ab");
        assert_eq!(segment("50%:*"), "50%25%3A\\*");
        let join = |parts: &[&str]| {
            parts
                .iter()
                .map(|p| segment(p))
                .collect::<Vec<_>>()
                .join(":")
        };
        assert_ne!(join(&["a:b", "c"]), join(&["a", "b:c"]));
        assert_ne!(join(&["a%3Ab"]), join(&["a:b"]));
    }

    // 03 §9.6 step 2: each tag deletes its keys under the current epoch and every tenant
    // segment, and nothing beyond them; a tenant's or a namespace's tag deletes nothing.
    #[test]
    fn purge_tags_match_their_keys() {
        let deletes = |tag: &str, key: &str| purge_patterns(7, tag).iter().any(|p| matches(p, key));
        assert!(deletes("entity:Q42", "c7:lb:e:Q42:0:-3:17"));
        assert!(deletes("entity:Q42", "c7::e:Q42:0:-:17"));
        assert!(deletes("entity:Q42", "c7:lb:t:en:Q42:0:-3:17"));
        assert!(deletes("entity:Q42", "c7:lb:prov:Q42:1:-3:17"));
        assert!(!deletes("entity:Q42", "c7:lb:e:Q420:0:-3:17"));
        assert!(!deletes("entity:Q42", "c6:lb:e:Q42:0:-3:17"));
        assert!(deletes("page:17", "c7:lb:p:17:0:-3:5:1:1:en"));
        assert!(deletes("page:17", "c7:lb:tp:17:0:-3:99"));
        assert!(!deletes("page:17", "c7:lb:p:170:0:-3:5:1:1:en"));
        assert!(deletes("record:12:345", "c7:lb:d:12:345:0:-3"));
        assert!(!deletes("record:12:345", "c7:lb:d:12:3456:0:-3"));
        assert!(deletes("file:lb:17", "c7:lb:fi:lb:17:0:-3"));
        // An erasure's `suggest:` tag deletes the tenant's suggestion lists, and only its.
        assert!(deletes("suggest:lb", "c7:lb:sug:en:all.4:-3:Lib"));
        assert!(!deletes("suggest:lb", "c7:lbx:sug:en:all.4:-3:Lib"));
        assert!(!deletes("suggest:lb", "c7:lb:e:Q42:0:-3:17"));
        assert!(!deletes("suggest:lb", "c6:lb:sug:en:all.4:-3:Lib"));
        assert!(purge_patterns(7, "tenant:lb").is_empty());
        assert!(purge_patterns(7, "ns:4").is_empty());
        // An ID's glob metacharacters match only themselves.
        assert!(!deletes("entity:Q*", "c7:lb:e:Q42:0:-3:17"));
    }
}
