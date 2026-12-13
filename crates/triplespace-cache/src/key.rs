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

#[cfg(test)]
mod tests {
    use super::{cached, escape, every_tenant, matches};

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
}
