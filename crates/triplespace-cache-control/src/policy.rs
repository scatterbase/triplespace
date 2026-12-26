//! One policy type for every response (0127 §1; 03 §10.4).

use std::collections::BTreeSet;

use http::header::{CACHE_CONTROL, HeaderMap, HeaderName, HeaderValue, VARY as VARY_HEADER};

use crate::tag::{Subject, Tag};
use crate::{S_MAXAGE, STALE_WHILE_REVALIDATE};

/// How long a client keeps bytes no purge can change the meaning of: a day, which no
/// purge reaches and is accepted (0126 A20).
const CLIENT_DAY: u32 = 86_400;

/// How long a shared cache keeps such bytes where the deployment purges it by tag: the
/// long life rests on the purge of their subject (0039 §7), so a cache that is sent no
/// purge is given the deployment's `s-maxage` instead (0127 A10).
const PURGED_S_MAXAGE: u32 = 2_592_000;

/// How long a client keeps the same bytes where its own identity opened them (12 §4.4).
const KEPT: &str = "private, max-age=86400";

/// A file under a name that says its content: kept for a year, and never asked for again.
const FOREVER: &str = "public, max-age=31536000, immutable";

/// How long a client may keep a [`CachePolicy::stable`] answer without revalidating, and
/// the ceiling of the web tier's `web.cache.max_ttl` (0057 §5).
pub const STABLE_MAX_AGE: u32 = 60;

/// How long a dump's listing, or a file asked for as `latest`, is kept (14 §3).
const DUMP_LISTING: u32 = 300;

/// How long one of the site's own files is kept under a name that does not say its
/// content.
const ASSET: u32 = 60;

/// What a response varies by where a shared cache may keep it (03 §10.1).
const VARY: &str = "Accept, Accept-Language";

/// The name of the `Cache-Tag` header, for what reads or forwards one: only
/// [`CachePolicy::write`] writes it.
pub const CACHE_TAG: HeaderName = HeaderName::from_static("cache-tag");

/// The cache in front of the instance, as a policy is written for it (03 §9.6 step 3,
/// §10.1): how long it keeps a public answer, and whether it is sent the purge queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proxy {
    /// `cache.s_maxage`, in seconds.
    pub s_maxage: u32,
    /// Whether a purge address is set (`purge.url`): only then do bytes whose long life
    /// rests on a purge take it (0127 A10).
    pub purges: bool,
}

impl Proxy {
    /// A cache that keeps a public answer for `s_maxage` seconds and is sent no purge.
    #[must_use]
    pub const fn unpurged(s_maxage: u32) -> Self {
        Self {
            s_maxage,
            purges: false,
        }
    }

    /// A cache that is sent the purge queue.
    #[must_use]
    pub const fn purged(s_maxage: u32) -> Self {
        Self {
            s_maxage,
            purges: true,
        }
    }
}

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
    /// An answer that names no subject, from a route that has yet to say which of the
    /// others it is: what the API's central writer gives an answer with no subject. A new
    /// route names one of the others.
    Unsaid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Private,
    NoStore,
    /// The client that asked keeps it for a day: bytes its own identity opened.
    Kept,
    Public(BTreeSet<Subject>),
    TenantWide(TenantWide),
    /// [`Kind::TenantWide`], also kept by clients for [`STABLE_MAX_AGE`].
    Stable(TenantWide),
    Immutable(Subject),
    /// Anyone may keep it and must revalidate it each time.
    Revalidated,
    /// A dump's file: kept long under its dump's name, briefly otherwise.
    Dump {
        name: String,
        named: bool,
    },
    /// One of the site's own files: for good under a hashed name, briefly otherwise.
    Asset {
        hashed: bool,
    },
    /// A page drawn from public answers, with their tags.
    Drawn(BTreeSet<Tag>),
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

    /// Bytes whose long `s-maxage` rests on the purge of their subject (0039 §7), and is
    /// theirs only where the cache is sent that purge ([`Proxy::purges`]).
    #[must_use]
    pub fn immutable(_: Cacheable, tenant: &str, subject: Subject) -> Self {
        Self {
            tenant: tenant.to_owned(),
            kind: Kind::Immutable(subject),
        }
    }

    /// Bytes the caller's own identity opened: the client that asked keeps them for a day
    /// (12 §4.4), and no shared cache does.
    #[must_use]
    pub fn kept() -> Self {
        Self {
            tenant: String::new(),
            kind: Kind::Kept,
        }
    }

    /// [`CachePolicy::tenant_wide`] for an answer no purge, erasure or moderation can
    /// change (`meta=siteinfo`, the version): clients keep it too, for
    /// [`STABLE_MAX_AGE`], so the web tier reuses it without revalidating (0057 §5).
    #[must_use]
    pub fn stable(_: Cacheable, tenant: &str, why: TenantWide) -> Self {
        Self {
            tenant: tenant.to_owned(),
            kind: Kind::Stable(why),
        }
    }

    /// A document anyone may keep and must revalidate each time by its `ETag`: a
    /// credential, whose status may change at any moment (08).
    #[must_use]
    pub fn revalidated(_: Cacheable, tenant: &str) -> Self {
        Self {
            tenant: tenant.to_owned(),
            kind: Kind::Revalidated,
        }
    }

    /// A file of the dump `name` (14 §3; 09 §9.7). A dump never changes once written, but
    /// it may be withdrawn, so a file asked for by its dump's name (`named`) is kept as
    /// bytes that rest on a purge are: long where the cache is sent the purge of the
    /// dump's tag, and a day by a client. `latest` names another dump after the next is
    /// written, so what is asked for through it, or a manifest, is kept briefly. Either
    /// way the answer carries the dump's tag (0118 A28).
    #[must_use]
    pub fn dump(_: Cacheable, tenant: &str, name: &str, named: bool) -> Self {
        Self {
            tenant: tenant.to_owned(),
            kind: Kind::Dump {
                name: name.to_owned(),
                named,
            },
        }
    }

    /// One of the site's own files, the same for every tenant and every caller, so it
    /// takes no proof and no tenant: kept for good under a name that holds its hash
    /// (`hashed`), briefly otherwise.
    #[must_use]
    pub fn asset(hashed: bool) -> Self {
        Self {
            tenant: String::new(),
            kind: Kind::Asset { hashed },
        }
    }

    /// A page of the site drawn from answers that were each public (03 §10.3): kept as an
    /// answer about subjects is, and tagged with `tags`, the answers' own, as the site
    /// read them. The site holds tags and no subjects, since it reaches the instance
    /// only through its API; the tenant's tag is among them, as it is on every public
    /// answer.
    #[must_use]
    pub fn drawn(_: Cacheable, tags: impl IntoIterator<Item = Tag>) -> Self {
        Self {
            tenant: String::new(),
            kind: Kind::Drawn(tags.into_iter().collect()),
        }
    }

    /// Whether a shared cache may keep the answer.
    #[must_use]
    pub fn is_public(&self) -> bool {
        !matches!(self.kind, Kind::Private | Kind::NoStore | Kind::Kept)
    }

    /// The policy of something built from two inputs (03 §10.3): public only if both are,
    /// with the union of their subjects, and never kept longer than either.
    #[must_use]
    pub fn meet(self, other: Self) -> Self {
        let subjects = |kind: Kind| match kind {
            Kind::Public(subjects) => subjects,
            Kind::Immutable(subject) => BTreeSet::from([subject]),
            _ => BTreeSet::new(),
        };
        // An input about no one target says why; the first to say so is kept.
        let why = |kind: &Kind| match kind {
            Kind::TenantWide(why) | Kind::Stable(why) => *why,
            _ => TenantWide::Unsaid,
        };
        match (&self.kind, &other.kind) {
            (Kind::NoStore, _) | (_, Kind::NoStore) => Self::no_store(),
            (Kind::Private | Kind::Kept, _) | (_, Kind::Private | Kind::Kept) => Self::private(),
            // Two tenants' answers on one page have no one tenant's tag to lapse by.
            _ if self.tenant != other.tenant => Self::private(),
            _ => {
                let said = why(&self.kind);
                let mut all = subjects(self.kind);
                all.extend(subjects(other.kind));
                Self {
                    tenant: self.tenant,
                    // The shortest any input is kept for: neither a stable answer's
                    // minute at the client nor a file's long life passes to the page.
                    kind: if all.is_empty() {
                        Kind::TenantWide(said)
                    } else {
                        Kind::Public(all)
                    },
                }
            }
        }
    }

    /// The tags of a public answer: its subjects' and its tenant's, sorted, each once.
    /// Empty for one that is not public.
    #[must_use]
    pub fn tags(&self) -> Vec<Tag> {
        let mut tags: BTreeSet<Tag> = match &self.kind {
            Kind::Private | Kind::NoStore | Kind::Kept | Kind::Asset { .. } => return Vec::new(),
            Kind::Public(subjects) => subjects.iter().flat_map(Subject::tags).collect(),
            Kind::TenantWide(_) | Kind::Stable(_) | Kind::Revalidated => BTreeSet::new(),
            Kind::Dump { name, .. } => std::iter::once(Tag::Dump {
                tenant: self.tenant.clone(),
                name: name.clone(),
            })
            .collect(),
            Kind::Immutable(subject) => subject.tags().into_iter().collect(),
            Kind::Drawn(tags) => tags.clone(),
        };
        // An answer for no tenant, such as one on a host that names none, has no tag of
        // a tenant's to lapse by.
        if !self.tenant.is_empty() {
            tags.insert(Tag::Tenant(self.tenant.clone()));
        }
        tags.into_iter().collect()
    }

    /// `Cache-Control`, `Cache-Tag` and `Vary`, with the deployment's `s_maxage`
    /// (`cache.s_maxage`, `web.cache.s_maxage`; 03 §10.1) applied once: an answer about
    /// subjects takes it, and an answer about no one target takes it where it is under the
    /// default, so that a deployment may shorten such an answer and never lengthen it
    /// (0127 A8).
    #[must_use]
    pub fn headers(&self, proxy: Proxy) -> Headers {
        let s_maxage = proxy.s_maxage;
        // Bytes that never change and may be taken back: a client's day, and at the
        // cache the long life only where a purge reaches it (0127 A10).
        let resting = format!(
            "public, max-age={CLIENT_DAY}, s-maxage={}",
            if proxy.purges {
                PURGED_S_MAXAGE
            } else {
                s_maxage
            }
        );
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
            Kind::Kept => KEPT.to_owned(),
            Kind::Public(_) | Kind::Drawn(_) => short(s_maxage),
            Kind::TenantWide(_) => short(S_MAXAGE.min(s_maxage)),
            Kind::Stable(_) => format!(
                "public, max-age={STABLE_MAX_AGE}, s-maxage={}, \
                 stale-while-revalidate={STALE_WHILE_REVALIDATE}",
                S_MAXAGE.min(s_maxage)
            ),
            Kind::Immutable(_) | Kind::Dump { named: true, .. } => resting,
            Kind::Revalidated => "public, no-cache".to_owned(),
            Kind::Asset { hashed: true } => FOREVER.to_owned(),
            Kind::Dump { named: false, .. } => format!("public, max-age={DUMP_LISTING}"),
            Kind::Asset { hashed: false } => format!("public, max-age={ASSET}"),
        };
        // In the order of their text, which is the order a reader of the header sees.
        let mut tags: Vec<String> = self.tags().iter().map(Tag::to_string).collect();
        tags.sort_unstable();
        Headers {
            cache_control,
            cache_tag: (!tags.is_empty()).then(|| tags.join(", ")),
            vary: matches!(
                self.kind,
                Kind::Public(_) | Kind::TenantWide(_) | Kind::Stable(_) | Kind::Drawn(_)
            )
            .then_some(VARY),
        }
    }

    /// Writes the policy on a response's headers: the one function that does (03 §10.4).
    /// `Cache-Control` replaces what was there; `Cache-Tag` is the policy's, and is taken
    /// off an answer whose policy has none, so that a response made private or unstorable
    /// after it was built keeps no tag; `Vary` is written where the response has none,
    /// since a surface that varies by more (the site's pages, by the cookie) says so
    /// first.
    pub fn write(&self, proxy: Proxy, headers: &mut HeaderMap) {
        write_headers(&self.headers(proxy), headers);
    }
}

/// Writes `written` on a response's headers, for [`CachePolicy::write`]. A `Cache-Tag`
/// that is no header value cannot be carried, and a public answer without one of its tags
/// is an answer that tag's purge never reaches (03 §10.5): it is written private instead.
/// A [`Tag`] is written in ASCII, so none of this crate's is such a value (0127 A9).
fn write_headers(written: &Headers, headers: &mut HeaderMap) {
    let tag = written.cache_tag.as_deref().map(HeaderValue::from_str);
    if matches!(tag, Some(Err(_))) {
        return write_headers(&CachePolicy::private().headers(Proxy::unpurged(0)), headers);
    }
    if let Ok(v) = HeaderValue::from_str(&written.cache_control) {
        headers.insert(CACHE_CONTROL, v);
    }
    match tag {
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
        let private = CachePolicy::default().headers(Proxy::unpurged(10));
        assert_eq!(private.cache_control, "private, no-cache");
        assert_eq!((private.cache_tag, private.vary), (None, None));
        let none = CachePolicy::no_store().headers(Proxy::unpurged(10));
        assert_eq!(none.cache_control, "private, no-store");
        assert_eq!((none.cache_tag, none.vary), (None, None));

        let subjects = [
            Subject::Page(17),
            Subject::Entity("Q42".into()),
            Subject::Page(17),
        ];
        let public = CachePolicy::public(proof(), "lb", subjects).unwrap();
        assert!(public.is_public());
        let h = public.headers(Proxy::unpurged(S_MAXAGE));
        assert_eq!(
            h.cache_control,
            "public, max-age=0, s-maxage=60, stale-while-revalidate=300"
        );
        assert_eq!(
            h.cache_tag.as_deref(),
            Some("entity:Q42, page:17, tenant:lb")
        );
        assert_eq!(h.vary, Some("Accept, Accept-Language"));
        assert_eq!(
            public.headers(Proxy::unpurged(10)).cache_control,
            "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
        );
        assert_eq!(
            public.headers(Proxy::unpurged(0)).cache_control,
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
        let list = CachePolicy::tenant_wide(proof(), "lb", TenantWide::List)
            .headers(Proxy::unpurged(3600));
        assert_eq!(
            list.cache_control,
            "public, max-age=0, s-maxage=60, stale-while-revalidate=300"
        );
        assert_eq!(list.cache_tag.as_deref(), Some("tenant:lb"));
        // 0127 A8: a deployment's shorter value reaches it; a longer one does not.
        let short =
            CachePolicy::tenant_wide(proof(), "lb", TenantWide::List).headers(Proxy::unpurged(10));
        assert_eq!(
            short.cache_control,
            "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
        );
        let version = Subject::FileVersion {
            tenant: "lb".into(),
            page: 42,
            scope: "lb".into(),
            sha256: "ab".into(),
            partition: 7,
            offset: 9,
        };
        // 0127 A10: the long life at a proxy rests on a purge, so it is given only where
        // the proxy is sent one; a client's day is the same either way.
        let media = CachePolicy::immutable(proof(), "lb", version);
        assert_eq!(
            media.headers(Proxy::unpurged(10)).cache_control,
            "public, max-age=86400, s-maxage=10"
        );
        let media = media.headers(Proxy::purged(10));
        assert_eq!(
            media.cache_control,
            "public, max-age=86400, s-maxage=2592000"
        );
        assert_eq!(
            media.cache_tag.as_deref(),
            Some("blob:lb:ab, file:lb:42, page:42, record:7:9, tenant:lb")
        );
    }

    // 0127 §1 (A5); 03 §10.4: the kinds an answer of one of four sorts is written as,
    // each with its own keeping: a stable answer, a revalidated document, a dump's file,
    // one of the site's own files, and bytes the caller's identity opened.
    #[test]
    fn the_kinds_with_a_keeping_of_their_own() {
        let stable =
            CachePolicy::stable(proof(), "lb", TenantWide::Settings).headers(Proxy::unpurged(3600));
        assert_eq!(
            stable.cache_control,
            "public, max-age=60, s-maxage=60, stale-while-revalidate=300"
        );
        // 0127 A8: a proxy keeps it no longer than the deployment's shorter value.
        let short =
            CachePolicy::stable(proof(), "lb", TenantWide::Settings).headers(Proxy::unpurged(10));
        assert_eq!(
            short.cache_control,
            "public, max-age=60, s-maxage=10, stale-while-revalidate=300"
        );
        assert_eq!(stable.cache_tag.as_deref(), Some("tenant:lb"));
        assert_eq!(stable.vary, Some("Accept, Accept-Language"));
        let credential = CachePolicy::revalidated(proof(), "lb").headers(Proxy::unpurged(10));
        assert_eq!(credential.cache_control, "public, no-cache");
        assert_eq!(credential.cache_tag.as_deref(), Some("tenant:lb"));
        // 0118 A28; 0127 A10: a dump's file carries its dump's tag, a client keeps one
        // asked for by name a day, and a proxy keeps it long only where it is purged.
        let dump = |named| {
            CachePolicy::dump(proof(), "lb", "20260101T000000Z", named).headers(Proxy::unpurged(10))
        };
        assert_eq!(
            dump(true).cache_control,
            "public, max-age=86400, s-maxage=10"
        );
        assert_eq!(
            CachePolicy::dump(proof(), "lb", "20260101T000000Z", true)
                .headers(Proxy::purged(10))
                .cache_control,
            "public, max-age=86400, s-maxage=2592000"
        );
        assert_eq!(dump(false).cache_control, "public, max-age=300");
        for named in [true, false] {
            assert_eq!(
                dump(named).cache_tag.as_deref(),
                Some("dump:lb:20260101T000000Z, tenant:lb")
            );
        }
        let asset = |hashed| CachePolicy::asset(hashed).headers(Proxy::unpurged(10));
        assert_eq!(
            asset(true).cache_control,
            "public, max-age=31536000, immutable"
        );
        assert_eq!(asset(false).cache_control, "public, max-age=60");
        assert_eq!(asset(true).cache_tag, None);
        assert!(CachePolicy::asset(true).is_public());
        let kept = CachePolicy::kept();
        assert_eq!(
            kept.headers(Proxy::unpurged(10)).cache_control,
            "private, max-age=86400"
        );
        assert_eq!(kept.headers(Proxy::unpurged(10)).cache_tag, None);
        assert!(!kept.is_public());
        // A page of the site carries the tags of the answers it is drawn from.
        let page = CachePolicy::drawn(
            proof(),
            [Tag::Tenant("lb".into()), Tag::Page(3), Tag::Page(3)],
        )
        .headers(Proxy::unpurged(10));
        assert_eq!(
            page.cache_control,
            "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
        );
        assert_eq!(page.cache_tag.as_deref(), Some("page:3, tenant:lb"));
        // An answer for no tenant carries no tenant's tag.
        let nowhere =
            CachePolicy::tenant_wide(proof(), "", TenantWide::Version).headers(Proxy::unpurged(10));
        assert_eq!(nowhere.cache_tag, None);
        // On a page, a stable input is the tenant's alone, and bytes kept privately make
        // the page private.
        let stable = || CachePolicy::stable(proof(), "lb", TenantWide::Settings);
        let page = || CachePolicy::public(proof(), "lb", [Subject::Page(1)]).unwrap();
        assert_eq!(
            stable().meet(stable()),
            CachePolicy::tenant_wide(proof(), "lb", TenantWide::Settings)
        );
        assert_eq!(page().meet(stable()), page());
        assert_eq!(page().meet(CachePolicy::kept()), CachePolicy::private());
    }

    // 0127 §1; 03 §10.3: a page's policy is the meet of its inputs': public only if every
    // input's is, with the union of their subjects.
    #[test]
    fn a_page_is_public_only_if_every_input_is() {
        let page = || CachePolicy::public(proof(), "lb", [Subject::Page(1)]).unwrap();
        let entity = || CachePolicy::public(proof(), "lb", [Subject::Entity("Q1".into())]).unwrap();
        let list = || CachePolicy::tenant_wide(proof(), "lb", TenantWide::List);
        assert_eq!(
            page()
                .meet(entity())
                .headers(Proxy::unpurged(60))
                .cache_tag
                .as_deref(),
            Some("entity:Q1, page:1, tenant:lb")
        );
        assert_eq!(
            page()
                .meet(list())
                .headers(Proxy::unpurged(60))
                .cache_tag
                .as_deref(),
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

    // 0127 §2 (A9); 03 §10.5: an ID of any text is carried as a header's value, and an
    // answer whose tags could not be is private, never public without them.
    #[test]
    fn a_tag_of_any_text_is_carried_or_the_answer_is_private() {
        let mut h = HeaderMap::new();
        CachePolicy::public(
            proof(),
            "lb",
            [Subject::Entity("keyword:café, au lait".into())],
        )
        .unwrap()
        .write(Proxy::unpurged(10), &mut h);
        assert_eq!(
            h[CACHE_TAG].to_str().unwrap(),
            "entity:keyword:caf%C3%A9%2C%20au%20lait, tenant:lb"
        );
        assert!(h[CACHE_CONTROL].to_str().unwrap().starts_with("public"));

        let mut h = HeaderMap::new();
        h.insert(CACHE_TAG, HeaderValue::from_static("page:1"));
        write_headers(
            &Headers {
                cache_control: "public, max-age=0, s-maxage=10".into(),
                cache_tag: Some("entity:a\nb, tenant:lb".into()),
                vary: Some(VARY),
            },
            &mut h,
        );
        assert_eq!(h[CACHE_CONTROL], "private, no-cache");
        assert!(!h.contains_key(CACHE_TAG));
        assert!(!h.contains_key(VARY_HEADER));
    }

    // 0127 §1; 03 §10.4: one function writes the headers. It replaces `Cache-Control`,
    // takes the tag off an answer made private after it was built, and leaves a `Vary`
    // the surface wrote first.
    #[test]
    fn the_writer_writes_the_three_headers() {
        let mut h = HeaderMap::new();
        CachePolicy::public(proof(), "lb", [Subject::Page(17)])
            .unwrap()
            .write(Proxy::unpurged(10), &mut h);
        assert_eq!(
            h[CACHE_CONTROL],
            "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
        );
        assert_eq!(h[CACHE_TAG], "page:17, tenant:lb");
        assert_eq!(h[VARY_HEADER], "Accept, Accept-Language");

        CachePolicy::no_store().write(Proxy::unpurged(10), &mut h);
        assert_eq!(h[CACHE_CONTROL], "private, no-store");
        assert!(!h.contains_key(CACHE_TAG));

        let mut site = HeaderMap::new();
        site.insert(
            VARY_HEADER,
            HeaderValue::from_static("Cookie, Accept-Language"),
        );
        CachePolicy::tenant_wide(proof(), "lb", TenantWide::List)
            .write(Proxy::unpurged(10), &mut site);
        assert_eq!(site[VARY_HEADER], "Cookie, Accept-Language");

        let mut private = HeaderMap::new();
        CachePolicy::private().write(Proxy::unpurged(10), &mut private);
        assert_eq!(private[CACHE_CONTROL], "private, no-cache");
        assert!(!private.contains_key(VARY_HEADER));
    }
}
