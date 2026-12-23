//! One policy type for every response (0127 §1; 03 §10.4).

use std::collections::BTreeSet;

use http::header::{CACHE_CONTROL, HeaderMap, HeaderName, HeaderValue, VARY as VARY_HEADER};

use crate::tag::{Subject, Tag};
use crate::{S_MAXAGE, STALE_WHILE_REVALIDATE};

/// How long a client keeps bytes no purge can change the meaning of, and how long a shared
/// cache does, resting on the purge of their subject (0039 §7).
const IMMUTABLE: &str = "public, max-age=86400, s-maxage=2592000";

/// What a response varies by where a shared cache may keep it (03 §10.1).
const VARY: &str = "Accept, Accept-Language";

/// The name of the `Cache-Tag` header, for what reads or forwards one: only
/// [`CachePolicy::write`] writes it.
pub const CACHE_TAG: HeaderName = HeaderName::from_static("cache-tag");

/// Proof that a request's answer may be kept by a shared cache (03 §10.1). Its field is
/// private and [`Cacheable::test`] is its only maker, so a handler cannot make an
/// authenticated or failed answer public.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cacheable(());

/// What [`Cacheable::test`] is asked.
// The five facts of 03 §10.1, each named where it is given: five positional arguments
// would be easier to misorder.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// Whether the method is `GET`.
    pub get: bool,
    /// Whether the request carried a credential: a session, a bearer, a cookie.
    pub credentialed: bool,
    /// Whether the answer sets a cookie.
    pub sets_cookie: bool,
    /// Whether the answer is an error.
    pub failed: bool,
    /// Whether the answer's visibility is empty: it holds what an outsider is shown.
    pub open: bool,
}

impl Cacheable {
    /// The test of 03 §10.1: a credential-free `GET` that sets no cookie, did not fail and
    /// whose answer has an empty visibility.
    #[must_use]
    pub fn test(request: Request) -> Option<Self> {
        let Request {
            get,
            credentialed,
            sets_cookie,
            failed,
            open,
        } = request;
        (get && !credentialed && !sets_cookie && !failed && open).then_some(Self(()))
    }
}

/// Why an answer about no one target is public (03 §10.4): a closed set, so that each
/// such route shows in review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TenantWide {
    /// A list, which is about none of the targets it lists (03 §12.4).
    List,
    /// The tenant's settings.
    Settings,
    /// The instance's version.
    Version,
    /// A registry.
    Registry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Private,
    NoStore,
    Public(BTreeSet<Subject>),
    TenantWide(TenantWide),
    Immutable(Subject),
}

/// A response's caching. Its constructors are the only ways to make one, and
/// [`CachePolicy::headers`] is the one function that writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachePolicy {
    tenant: String,
    kind: Kind,
}

/// The headers a policy writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headers {
    /// `Cache-Control`.
    pub cache_control: String,
    /// `Cache-Tag`, on a public answer.
    pub cache_tag: Option<String>,
    /// `Vary`, where a shared cache may keep the answer for a short time.
    pub vary: Option<&'static str>,
}

impl Default for CachePolicy {
    /// Unset is private (03 §10.4).
    fn default() -> Self {
        Self::private()
    }
}

impl CachePolicy {
    /// Only the client that asked may keep it, and must revalidate.
    #[must_use]
    pub fn private() -> Self {
        Self {
            tenant: String::new(),
            kind: Kind::Private,
        }
    }

    /// Nobody keeps it: a stream, a health check, a secret shown once.
    #[must_use]
    pub fn no_store() -> Self {
        Self {
            tenant: String::new(),
            kind: Kind::NoStore,
        }
    }

    /// The public form of an answer about `subjects`, or `None` where there are none: an
    /// answer about no one target is [`CachePolicy::tenant_wide`], and says why.
    #[must_use]
    pub fn public(
        _: Cacheable,
        tenant: &str,
        subjects: impl IntoIterator<Item = Subject>,
    ) -> Option<Self> {
        let subjects: BTreeSet<Subject> = subjects.into_iter().collect();
        (!subjects.is_empty()).then(|| Self {
            tenant: tenant.to_owned(),
            kind: Kind::Public(subjects),
        })
    }

    /// The public form of an answer about no one target, tagged with the tenant alone and
    /// held to the default `s-maxage`, since no purge of one target reaches it.
    #[must_use]
    pub fn tenant_wide(_: Cacheable, tenant: &str, why: TenantWide) -> Self {
        Self {
            tenant: tenant.to_owned(),
            kind: Kind::TenantWide(why),
        }
    }

    /// Bytes whose long `s-maxage` rests on the purge of their subject (0039 §7).
    #[must_use]
    pub fn immutable(_: Cacheable, tenant: &str, subject: Subject) -> Self {
        Self {
            tenant: tenant.to_owned(),
            kind: Kind::Immutable(subject),
        }
    }

    /// Whether a shared cache may keep the answer.
    #[must_use]
    pub fn is_public(&self) -> bool {
        !matches!(self.kind, Kind::Private | Kind::NoStore)
    }

    /// The policy of something built from two inputs (03 §10.3): public only if both are,
    /// with the union of their subjects, and never kept longer than either.
    #[must_use]
    pub fn meet(self, other: Self) -> Self {
        let subjects = |kind: Kind| match kind {
            Kind::Public(subjects) => subjects,
            Kind::Immutable(subject) => BTreeSet::from([subject]),
            Kind::TenantWide(_) | Kind::Private | Kind::NoStore => BTreeSet::new(),
        };
        match (&self.kind, &other.kind) {
            (Kind::NoStore, _) | (_, Kind::NoStore) => Self::no_store(),
            (Kind::Private, _) | (_, Kind::Private) => Self::private(),
            // Two tenants' answers on one page have no one tenant's tag to lapse by.
            _ if self.tenant != other.tenant => Self::private(),
            (Kind::TenantWide(why), Kind::TenantWide(_)) => Self {
                tenant: self.tenant,
                kind: Kind::TenantWide(*why),
            },
            _ => {
                let mut all = subjects(self.kind);
                all.extend(subjects(other.kind));
                Self {
                    tenant: self.tenant,
                    kind: Kind::Public(all),
                }
            }
        }
    }

    /// The tags of a public answer: its subjects' and its tenant's, sorted, each once.
    /// Empty for one that is not public.
    #[must_use]
    pub fn tags(&self) -> Vec<Tag> {
        let mut tags: BTreeSet<Tag> = match &self.kind {
            Kind::Private | Kind::NoStore => return Vec::new(),
            Kind::Public(subjects) => subjects.iter().flat_map(Subject::tags).collect(),
            Kind::TenantWide(_) => BTreeSet::new(),
            Kind::Immutable(subject) => subject.tags().into_iter().collect(),
        };
        tags.insert(Tag::Tenant(self.tenant.clone()));
        tags.into_iter().collect()
    }

    /// `Cache-Control`, `Cache-Tag` and `Vary`, with the deployment's `s_maxage`
    /// (`cache.s_maxage`, `web.cache.s_maxage`; 03 §10.1) applied once: to an answer about
    /// subjects, and to no other.
    #[must_use]
    pub fn headers(&self, s_maxage: u32) -> Headers {
        let short = |s_maxage: u32| {
            let stale = STALE_WHILE_REVALIDATE.min(s_maxage.saturating_mul(5));
            if stale == 0 {
                format!("public, max-age=0, s-maxage={s_maxage}")
            } else {
                format!("public, max-age=0, s-maxage={s_maxage}, stale-while-revalidate={stale}")
            }
        };
        let cache_control = match &self.kind {
            Kind::Private => "private, no-cache".to_owned(),
            Kind::NoStore => "private, no-store".to_owned(),
            Kind::Public(_) => short(s_maxage),
            Kind::TenantWide(_) => short(S_MAXAGE),
            Kind::Immutable(_) => IMMUTABLE.to_owned(),
        };
        let tags: Vec<String> = self.tags().iter().map(Tag::to_string).collect();
        Headers {
            cache_control,
            cache_tag: (!tags.is_empty()).then(|| tags.join(", ")),
            vary: matches!(self.kind, Kind::Public(_) | Kind::TenantWide(_)).then_some(VARY),
        }
    }

    /// Writes the policy on a response's headers: the one function that does (03 §10.4).
    /// `Cache-Control` replaces what was there; `Cache-Tag` is the policy's, and is taken
    /// off an answer whose policy has none, so that a response made private or unstorable
    /// after it was built keeps no tag; `Vary` is written where the response has none,
    /// since a surface that varies by more (the site's pages, by the cookie) says so
    /// first. A value that is not a header's is left out: a tag is made of IDs and slugs.
    pub fn write(&self, s_maxage: u32, headers: &mut HeaderMap) {
        let written = self.headers(s_maxage);
        if let Ok(v) = HeaderValue::from_str(&written.cache_control) {
            headers.insert(CACHE_CONTROL, v);
        }
        match written.cache_tag.map(|t| HeaderValue::from_str(&t)) {
            Some(Ok(v)) => {
                headers.insert(CACHE_TAG, v);
            }
            Some(Err(_)) | None => {
                headers.remove(CACHE_TAG);
            }
        }
        if let Some(vary) = written.vary
            && !headers.contains_key(VARY_HEADER)
        {
            headers.insert(VARY_HEADER, HeaderValue::from_static(vary));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPEN: Request = Request {
        get: true,
        credentialed: false,
        sets_cookie: false,
        failed: false,
        open: true,
    };

    fn proof() -> Cacheable {
        Cacheable::test(OPEN).unwrap()
    }

    // 0127 §1; 03 §10.4: public needs proof that the request may be cached, which only a
    // credential-free `GET` with no cookie, no error and an empty visibility gives.
    #[test]
    fn only_an_open_get_may_be_cached() {
        assert!(Cacheable::test(OPEN).is_some());
        for closed in [
            Request { get: false, ..OPEN },
            Request {
                credentialed: true,
                ..OPEN
            },
            Request {
                sets_cookie: true,
                ..OPEN
            },
            Request {
                failed: true,
                ..OPEN
            },
            Request {
                open: false,
                ..OPEN
            },
        ] {
            assert_eq!(Cacheable::test(closed), None, "{closed:?}");
        }
    }

    // 0127 §1: unset is private; a public answer carries its subjects' tags and its
    // tenant's; and the deployment's `s-maxage` is applied once, by the one writer.
    #[test]
    fn a_policy_writes_its_headers() {
        let private = CachePolicy::default().headers(10);
        assert_eq!(private.cache_control, "private, no-cache");
        assert_eq!((private.cache_tag, private.vary), (None, None));
        let none = CachePolicy::no_store().headers(10);
        assert_eq!(none.cache_control, "private, no-store");
        assert_eq!((none.cache_tag, none.vary), (None, None));

        let subjects = [
            Subject::Page(17),
            Subject::Entity("Q42".into()),
            Subject::Page(17),
        ];
        let public = CachePolicy::public(proof(), "lb", subjects).unwrap();
        assert!(public.is_public());
        let h = public.headers(S_MAXAGE);
        assert_eq!(
            h.cache_control,
            "public, max-age=0, s-maxage=60, stale-while-revalidate=300"
        );
        assert_eq!(
            h.cache_tag.as_deref(),
            Some("page:17, entity:Q42, tenant:lb")
        );
        assert_eq!(h.vary, Some("Accept, Accept-Language"));
        assert_eq!(
            public.headers(10).cache_control,
            "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
        );
        assert_eq!(
            public.headers(0).cache_control,
            "public, max-age=0, s-maxage=0"
        );
        // A public answer about nothing cannot be made this way.
        assert_eq!(CachePolicy::public(proof(), "lb", []), None);
    }

    // 0127 §1: an answer about no one target is tagged with the tenant alone and held to
    // the default `s-maxage` whatever the deployment's is; media bytes keep their long one
    // and carry their version's tags.
    #[test]
    fn tenant_wide_and_immutable_answers() {
        let list = CachePolicy::tenant_wide(proof(), "lb", TenantWide::List).headers(3600);
        assert_eq!(
            list.cache_control,
            "public, max-age=0, s-maxage=60, stale-while-revalidate=300"
        );
        assert_eq!(list.cache_tag.as_deref(), Some("tenant:lb"));
        let version = Subject::FileVersion {
            tenant: "lb".into(),
            page: 42,
            scope: "lb".into(),
            sha256: "ab".into(),
            partition: 7,
            offset: 9,
        };
        let media = CachePolicy::immutable(proof(), "lb", version).headers(10);
        assert_eq!(
            media.cache_control,
            "public, max-age=86400, s-maxage=2592000"
        );
        assert_eq!(
            media.cache_tag.as_deref(),
            Some("page:42, tenant:lb, record:7:9, file:lb:42, blob:lb:ab")
        );
    }

    // 0127 §1; 03 §10.3: a page's policy is the meet of its inputs': public only if every
    // input's is, with the union of their subjects.
    #[test]
    fn a_page_is_public_only_if_every_input_is() {
        let page = || CachePolicy::public(proof(), "lb", [Subject::Page(1)]).unwrap();
        let entity = || CachePolicy::public(proof(), "lb", [Subject::Entity("Q1".into())]).unwrap();
        let list = || CachePolicy::tenant_wide(proof(), "lb", TenantWide::List);
        assert_eq!(
            page().meet(entity()).headers(60).cache_tag.as_deref(),
            Some("page:1, entity:Q1, tenant:lb")
        );
        assert_eq!(
            page().meet(list()).headers(60).cache_tag.as_deref(),
            Some("page:1, tenant:lb")
        );
        assert_eq!(list().meet(list()), list());
        assert_eq!(page().meet(CachePolicy::private()), CachePolicy::private());
        assert_eq!(CachePolicy::private().meet(page()), CachePolicy::private());
        assert_eq!(
            page().meet(CachePolicy::no_store()),
            CachePolicy::no_store()
        );
        let other = CachePolicy::public(proof(), "other", [Subject::Page(1)]).unwrap();
        assert_eq!(page().meet(other), CachePolicy::private());
    }

    // 0127 §1; 03 §10.4: one function writes the headers. It replaces `Cache-Control`,
    // takes the tag off an answer made private after it was built, and leaves a `Vary`
    // the surface wrote first.
    #[test]
    fn the_writer_writes_the_three_headers() {
        let mut h = HeaderMap::new();
        CachePolicy::public(proof(), "lb", [Subject::Page(17)])
            .unwrap()
            .write(10, &mut h);
        assert_eq!(
            h[CACHE_CONTROL],
            "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
        );
        assert_eq!(h[CACHE_TAG], "page:17, tenant:lb");
        assert_eq!(h[VARY_HEADER], "Accept, Accept-Language");

        CachePolicy::no_store().write(10, &mut h);
        assert_eq!(h[CACHE_CONTROL], "private, no-store");
        assert!(!h.contains_key(CACHE_TAG));

        let mut site = HeaderMap::new();
        site.insert(
            VARY_HEADER,
            HeaderValue::from_static("Cookie, Accept-Language"),
        );
        CachePolicy::tenant_wide(proof(), "lb", TenantWide::List).write(10, &mut site);
        assert_eq!(site[VARY_HEADER], "Cookie, Accept-Language");

        let mut private = HeaderMap::new();
        CachePolicy::private().write(10, &mut private);
        assert_eq!(private[CACHE_CONTROL], "private, no-cache");
        assert!(!private.contains_key(VARY_HEADER));
    }
}
