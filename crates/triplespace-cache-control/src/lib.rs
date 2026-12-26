//! The `Cache-Control` of a public answer (0014 §6; 03 §10.1): the default `s-maxage` and
//! `stale-while-revalidate`, and the rule that puts a deployment's `s-maxage` in place of
//! the default. The API sends its public answers by it with `cache.s_maxage` (0014 A43),
//! and the site its public pages, the embedded site with the same setting and the
//! standalone web tier with `web.cache.s_maxage` (0014 A48). It is a crate of its own,
//! pure and building for WebAssembly, because the site's crates may depend on no API crate
//! (0005 §3 rule 10), so that the API and the site follow one rule (0005 A140).
//!
//! It also holds the one type a response's caching is a value of, [`CachePolicy`], with
//! the one function that writes the headers (0127 §1; 03 §10.4), and the one vocabulary of
//! cache tags, [`Tag`], which a [`Subject`] gives to a response about it and to a purge of
//! it alike (0127 §2; 03 §10.5).

#![forbid(unsafe_code)]

pub mod policy;
pub mod tag;

pub use policy::{
    CACHE_TAG, CachePolicy, Cacheable, Headers, Proxy, Request, STABLE_MAX_AGE, TenantWide,
};
pub use tag::{Subject, Tag, tags_of};

/// How long a shared cache keeps a public answer or page by default (0014 §6), and the
/// value a deployment's `cache.s_maxage` or `web.cache.s_maxage` replaces
/// ([`with_s_maxage`]).
pub const S_MAXAGE: u32 = 60;

/// How long a shared cache may serve a public answer or page past `s-maxage` while it
/// fetches it again, at the default `s-maxage`.
pub const STALE_WHILE_REVALIDATE: u32 = 300;

/// `cache_control` with a deployment's `s-maxage` (`cache.s_maxage`, `web.cache.s_maxage`;
/// 03 §9.6 step 3, §10.1) in place of the default, or `None` where nothing changes: a value
/// that is not public, or carries an `s-maxage` other than the default, is left as it is. A
/// proxy that cannot purge by tag is given a shorter one, so that a restriction reaches it
/// sooner; one that can may be given a longer one. `stale-while-revalidate` is at most five
/// times the `s-maxage`, so that a short one is not undone by serving a stale answer for
/// five minutes, and is left out at 0 (0014 A43).
#[must_use]
pub fn with_s_maxage(cache_control: &str, s_maxage: u32) -> Option<String> {
    let default = format!("s-maxage={S_MAXAGE}");
    if s_maxage == S_MAXAGE
        || !cache_control.starts_with("public")
        || !cache_control.split(',').any(|d| d.trim() == default)
    {
        return None;
    }
    let stale = STALE_WHILE_REVALIDATE.min(s_maxage.saturating_mul(5));
    let directives: Vec<String> = cache_control
        .split(',')
        .map(str::trim)
        .filter_map(|d| {
            if d == default {
                Some(format!("s-maxage={s_maxage}"))
            } else if d.starts_with("stale-while-revalidate=") {
                (stale > 0).then(|| format!("stale-while-revalidate={stale}"))
            } else {
                Some(d.to_string())
            }
        })
        .collect();
    Some(directives.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0014 A43: the deployment's `s-maxage` replaces the default on a public value, with
    // `stale-while-revalidate` at most five times it, and nothing else changes.
    #[test]
    fn a_deployment_s_s_maxage_replaces_the_default() {
        let public = format!(
            "public, max-age=0, s-maxage={S_MAXAGE}, stale-while-revalidate={STALE_WHILE_REVALIDATE}"
        );
        assert_eq!(with_s_maxage(&public, S_MAXAGE), None);
        assert_eq!(
            with_s_maxage(&public, 10).as_deref(),
            Some("public, max-age=0, s-maxage=10, stale-while-revalidate=50")
        );
        assert_eq!(
            with_s_maxage(&public, 0).as_deref(),
            Some("public, max-age=0, s-maxage=0")
        );
        assert_eq!(
            with_s_maxage(&public, 3600).as_deref(),
            Some("public, max-age=0, s-maxage=3600, stale-while-revalidate=300")
        );
        assert_eq!(with_s_maxage("private, no-cache", 10), None);
        assert_eq!(with_s_maxage("public, s-maxage=86400", 10), None);
        assert_eq!(
            with_s_maxage("public, max-age=31536000, immutable", 10),
            None
        );
    }
}

/// The directives of `Cache-Control` a reader of a response looks for, named here so
/// that no other crate writes one as text (`cargo xtask cache`).
pub mod directive {
    /// `no-store`.
    pub const NO_STORE: &str = "no-store";
    /// `max-age=`, before its seconds.
    pub const MAX_AGE: &str = "max-age=";
}
