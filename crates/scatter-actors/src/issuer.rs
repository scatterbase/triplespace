//! The issuer registry (0007 §1): who assigns actors.
//!
//! An actor is namespaced by its **issuer**, the authority that assigns the account, as an
//! entity is namespaced by its provider. The registry of record is
//! `docs/registry/issuers.toml`; this crate embeds it as [`crate::ISSUERS_TOML`]. Two
//! entries are **templates**: `{tenant}`, which every tenant of the instance follows
//! under its own issuer code, derived from its founding record ([`derived_code`], 0079), and `{farm}`, which the farm follows where the tenancy
//! policy gives it identity (0028 §2). [`IssuerRegistry::for_tenant`] and
//! [`IssuerRegistry::for_farm`] instantiate them.

use serde::Deserialize;

/// Which kind of subject an issuer's actor keys carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActorModel {
    /// Subjects are the issuer's own numeric user IDs.
    Numeric,
    /// The issuer has no individual actors: changes are attributed to the provider as a
    /// whole (0007 §6), or, for `instance`, to the operator actor (0040 §2).
    ProviderOnly,
}

/// What an issuer's login subjects number (0088 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubjectKind {
    /// CentralAuth IDs: one account across a wiki farm's wikis.
    Central,
    /// The wiki's own user IDs.
    Local,
    /// The provider's own IDs, kept as given (0122 §2): GitHub's are numbers, LinkedIn's
    /// opaque strings.
    Provider,
}

/// The most bytes a provider's own subject may have (0122 §2).
pub const PROVIDER_SUBJECT_MAX_BYTES: usize = 255;

impl SubjectKind {
    /// The provider name MediaWiki's OAuth writes in `mw:{provider}:{id}`; `None` for
    /// an issuer that is not MediaWiki.
    #[must_use]
    pub fn provider(self) -> Option<&'static str> {
        match self {
            Self::Central => Some("CentralAuth"),
            Self::Local => Some("local"),
            Self::Provider => None,
        }
    }

    /// Normalizes a `sub` claim to the bare number (0007 §3; 0088 §1): `7654321` and
    /// `mw:CentralAuth:7654321` are one subject; a `sub` naming the other numbering, or
    /// that is not a number, is `None`. A provider's own subject (0122 §2) is kept as
    /// given, trimmed: `None` when it is empty, longer than
    /// [`PROVIDER_SUBJECT_MAX_BYTES`], or holds white space or a control character.
    #[must_use]
    pub fn normalize(self, sub: &str) -> Option<String> {
        let sub = sub.trim();
        let Some(mediawiki) = self.provider() else {
            let ok = !sub.is_empty()
                && sub.len() <= PROVIDER_SUBJECT_MAX_BYTES
                && !sub.chars().any(|c| c.is_whitespace() || c.is_control());
            return ok.then(|| sub.to_string());
        };
        let bare = match sub.strip_prefix("mw:") {
            Some(rest) => {
                let (provider, id) = rest.split_once(':')?;
                if !provider.eq_ignore_ascii_case(mediawiki) {
                    return None;
                }
                id
            }
            None => sub,
        };
        let n: u64 = bare.parse().ok()?;
        (n > 0).then(|| n.to_string())
    }
}

/// How an issuer serves login through OAuth 2.0 (0088 §1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthEndpoints {
    /// The authorization endpoint.
    pub authorize: String,
    /// The token endpoint.
    pub token: String,
    /// The endpoint that answers who a token's holder is.
    pub profile: String,
    /// What the subjects number.
    pub subject: SubjectKind,
    /// The profile's field that holds the subject (0122 §2); `sub` by default.
    pub subject_field: String,
    /// The profile's field that holds the username; `username` by default. A profile
    /// without it names the account by its subject.
    pub username_field: String,
    /// The profile's field that holds the display name (0122 §3); `name` by default.
    pub name_field: String,
    /// The `scope` the authorization request asks for, where the provider needs one to
    /// answer the profile call (0122 A1): identity only.
    pub scope: Option<String>,
    /// Where an operator registers a consumer.
    pub register: Option<String>,
    /// What a login button names: "Log in with {label}".
    pub label: String,
    /// The account's own page by username, with `{name}` (0122 §4): where a public link
    /// to the account points a reader. Absent where the provider has no such page.
    pub page: Option<String>,
}

impl OAuthEndpoints {
    /// Whether a public link names the account by its username and never by its subject
    /// (0122 §4): central IDs are not published (0007 §1).
    #[must_use]
    pub fn linked_by_name(&self) -> bool {
        self.subject == SubjectKind::Central
    }

    /// The account's own page for `username`, percent-encoded into the template.
    #[must_use]
    pub fn page_for(&self, username: &str) -> Option<String> {
        use std::fmt::Write as _;
        let template = self.page.as_deref()?;
        let mut encoded = String::with_capacity(username.len());
        for b in username.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                encoded.push(char::from(b));
            } else {
                let _ = write!(encoded, "%{b:02X}");
            }
        }
        Some(template.replace("{name}", &encoded))
    }
}

/// The most bytes an OAuth issuer's `label` may have (0102 §2): with its hyphen, a strict
/// name's prefix is at most 20 bytes, and a 235-byte MediaWiki username fits after it.
pub const LABEL_MAX_BYTES: usize = 19;

/// One issuer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issuer {
    /// The code: a tenant slug, `wikidatawiki`, `password`, `instance`, …
    pub code: String,
    /// The display name.
    pub name: String,
    /// The actor model.
    pub actor_model: ActorModel,
    /// The actor IRI template (0007 §2), with `{id}` for the subject, and `{tenant base}`
    /// or `{farm base}` for the templates. Absent where IDs are never published.
    pub iri: Option<String>,
    /// The API that resolves names and central IDs, where there is one.
    pub users_api: Option<String>,
    /// Whether the issuer may serve as an identity provider for login (0010 §10).
    pub login: bool,
    /// Provider slugs whose adapters attribute actors to this issuer.
    pub providers: Vec<String>,
    /// Operated by the instance itself: `password` and `instance`.
    pub builtin: bool,
    /// A template entry, instantiated per tenant or farm; never an issuer by itself.
    pub template: bool,
    /// For an issuer that serves login through OAuth, its endpoints (0088 §1).
    pub oauth: Option<OAuthEndpoints>,
}

/// Why `issuers.toml` could not be read.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum IssuerRegistryError {
    /// The TOML did not parse or did not have the expected shape.
    #[error("issuers.toml: {0}")]
    Toml(String),
    /// A registry version this crate does not know.
    #[error("issuers.toml: version {0} is not supported (this crate reads version 1)")]
    Version(u32),
    /// A code is not lower-case ASCII letters, digits and hyphens.
    #[error("issuer code `{0}` is not lower-case ASCII letters, digits and hyphens")]
    BadCode(String),
    /// Two entries share a code.
    #[error("issuer code `{0}` is declared twice")]
    Duplicate(String),
    /// A numeric issuer's IRI template does not contain `{id}`.
    #[error("issuer `{0}`: IRI template has no `{{id}}`")]
    BadIriTemplate(String),
    /// A template entry is missing, or an entry other than `{tenant}` and `{farm}` claims
    /// to be one.
    #[error("issuers.toml: {0}")]
    Template(String),
    /// A builtin the crate relies on is missing or has the wrong shape.
    #[error("issuers.toml: builtin issuer `{0}` {1}")]
    Builtin(&'static str, &'static str),
    /// A registered code is longer than [`MAX_REGISTERED_CODE`] characters, so it could
    /// equal a derived one (0079 §2).
    #[error("issuer code `{0}` is longer than 25 characters, the length kept for derived codes")]
    TooLong(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegistry {
    version: u32,
    #[serde(default, rename = "issuer")]
    issuers: Vec<RawIssuer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIssuer {
    code: String,
    name: String,
    actor_model: String,
    #[serde(default)]
    iri: Option<String>,
    #[serde(default)]
    users_api: Option<String>,
    #[serde(default)]
    login: bool,
    #[serde(default)]
    providers: Vec<String>,
    #[serde(default)]
    builtin: bool,
    #[serde(default)]
    template: bool,
    #[serde(default)]
    oauth: Option<RawOAuth>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOAuth {
    authorize: String,
    token: String,
    profile: String,
    subject: String,
    #[serde(default)]
    subject_field: Option<String>,
    #[serde(default)]
    username_field: Option<String>,
    #[serde(default)]
    name_field: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    register: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    page: Option<String>,
}

/// The template code every tenant issuer is instantiated from.
pub const TENANT_TEMPLATE: &str = "{tenant}";
/// The template code the farm issuer is instantiated from.
pub const FARM_TEMPLATE: &str = "{farm}";
/// The built-in password issuer (0007 §3).
pub const PASSWORD: &str = "password";
/// The instance as operator (0040 §2).
pub const INSTANCE: &str = "instance";
/// Reads as the current tenant's issuer (0018 §4); never a registered code.
pub const LOCAL: &str = "local";
/// Reads as the current tenant's surrogates, `actor:{n}` (0007 §5, A27); never a
/// registered code.
pub const ACTOR: &str = "actor";

/// Codes no tenant, provider or issuer may take (0018 §1, 0040 §2, 0007 A27).
pub const RESERVED_CODES: [&str; 4] = [INSTANCE, PASSWORD, LOCAL, ACTOR];

/// The issuer registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuerRegistry {
    version: u32,
    issuers: Vec<Issuer>,
}

/// The longest registered issuer code (0079 §2): one character shorter than a derived
/// code, so the two can never meet.
pub const MAX_REGISTERED_CODE: usize = 25;

/// The length of a derived issuer code (0079 §2): 26 base32 characters, 130 bits.
pub const DERIVED_CODE_LEN: usize = 26;

/// A tenant's issuer code, or the farm code, from its founding record's Merkle leaf
/// (0079 §1, §2, §4): the first 26 characters of the lower-case RFC 4648 base32
/// encoding, without padding, of the leaf hash `H(0x00 ‖ header)`.
#[must_use]
pub fn derived_code(leaf: &[u8; 32]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::with_capacity(DERIVED_CODE_LEN);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &byte in leaf {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
            if out.len() == DERIVED_CODE_LEN {
                return out;
            }
        }
        buffer &= (1 << bits) - 1;
    }
    out
}

/// Whether `s` has the shape of a derived code: 26 characters of `a`–`z` and `2`–`7`.
#[must_use]
pub fn is_derived_code(s: &str) -> bool {
    s.len() == DERIVED_CODE_LEN
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

fn is_code(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

impl IssuerRegistry {
    /// Parses an `issuers.toml`, the profile field map of an `oauth` table included.
    /// With [`SubjectKind::Provider`] and the registry's `github` and `linkedin` entries,
    /// this implements 0122 §2 (A2).
    #[allow(clippy::too_many_lines)]
    pub fn parse(text: &str) -> Result<Self, IssuerRegistryError> {
        let raw: RawRegistry =
            toml::from_str(text).map_err(|e| IssuerRegistryError::Toml(e.to_string()))?;
        if raw.version != 1 {
            return Err(IssuerRegistryError::Version(raw.version));
        }
        let mut issuers = Vec::with_capacity(raw.issuers.len());
        for r in raw.issuers {
            let template = r.template;
            if template {
                if r.code != TENANT_TEMPLATE && r.code != FARM_TEMPLATE {
                    return Err(IssuerRegistryError::Template(format!(
                        "`{}` is not a template code",
                        r.code
                    )));
                }
            } else if !is_code(&r.code) {
                return Err(IssuerRegistryError::BadCode(r.code));
            } else if r.code.len() > MAX_REGISTERED_CODE {
                return Err(IssuerRegistryError::TooLong(r.code));
            }
            if issuers.iter().any(|i: &Issuer| i.code == r.code) {
                return Err(IssuerRegistryError::Duplicate(r.code));
            }
            let actor_model = match r.actor_model.as_str() {
                "numeric" => ActorModel::Numeric,
                "provider-only" => ActorModel::ProviderOnly,
                other => {
                    return Err(IssuerRegistryError::Toml(format!(
                        "issuer `{}`: actor_model must be \"numeric\" or \"provider-only\", not \"{other}\"",
                        r.code
                    )));
                }
            };
            if actor_model == ActorModel::Numeric
                && let Some(iri) = &r.iri
                && !iri.contains("{id}")
            {
                return Err(IssuerRegistryError::BadIriTemplate(r.code));
            }
            let oauth = match r.oauth {
                None => None,
                Some(o) => {
                    let subject = match o.subject.as_str() {
                        "central" => SubjectKind::Central,
                        "local" => SubjectKind::Local,
                        "provider" => SubjectKind::Provider,
                        other => {
                            return Err(IssuerRegistryError::Toml(format!(
                                "issuer `{}`: oauth.subject must be \"central\", \"local\" or \"provider\", not \"{other}\"",
                                r.code
                            )));
                        }
                    };
                    // The profile's field map (0122 §2): each names one top-level field.
                    let field = |given: Option<String>, default: &str, what: &str| {
                        let f = given.unwrap_or_else(|| default.to_string());
                        if f.is_empty() {
                            return Err(IssuerRegistryError::Toml(format!(
                                "issuer `{}`: oauth.{what} must not be empty",
                                r.code
                            )));
                        }
                        Ok(f)
                    };
                    let subject_field = field(o.subject_field, "sub", "subject_field")?;
                    let username_field = field(o.username_field, "username", "username_field")?;
                    let name_field = field(o.name_field, "name", "name_field")?;
                    if o.scope.as_deref().is_some_and(|s| s.trim().is_empty()) {
                        return Err(IssuerRegistryError::Toml(format!(
                            "issuer `{}`: oauth.scope must not be empty",
                            r.code
                        )));
                    }
                    for u in [&o.authorize, &o.token, &o.profile] {
                        if !u.starts_with("https://") {
                            return Err(IssuerRegistryError::Toml(format!(
                                "issuer `{}`: OAuth endpoint `{u}` is not https",
                                r.code
                            )));
                        }
                    }
                    if !r.login || template {
                        return Err(IssuerRegistryError::Toml(format!(
                            "issuer `{}`: an oauth table needs `login = true`",
                            r.code
                        )));
                    }
                    let label = o.label.unwrap_or_else(|| r.name.clone());
                    // A strict name is `{label}-{username}` (0102 §2): the label with its
                    // hyphen is at most LABEL_MAX_BYTES + 1, so that a 235-byte MediaWiki
                    // username fits the 255-byte name limit.
                    if label.len() > LABEL_MAX_BYTES {
                        return Err(IssuerRegistryError::Toml(format!(
                            "issuer `{}`: oauth.label `{label}` is longer than {LABEL_MAX_BYTES} bytes",
                            r.code
                        )));
                    }
                    if label.is_empty() || label.contains('-') || label.contains(' ') {
                        return Err(IssuerRegistryError::Toml(format!(
                            "issuer `{}`: oauth.label `{label}` must be non-empty, with no hyphen or space",
                            r.code
                        )));
                    }
                    // The account's page by username (0122 §4).
                    if let Some(p) = &o.page
                        && (!p.starts_with("https://") || !p.contains("{name}"))
                    {
                        return Err(IssuerRegistryError::Toml(format!(
                            "issuer `{}`: oauth.page `{p}` must be https and contain `{{name}}`",
                            r.code
                        )));
                    }
                    Some(OAuthEndpoints {
                        page: o.page,
                        authorize: o.authorize,
                        token: o.token,
                        profile: o.profile,
                        subject,
                        subject_field,
                        username_field,
                        name_field,
                        scope: o.scope,
                        register: o.register,
                        label,
                    })
                }
            };
            issuers.push(Issuer {
                code: r.code,
                name: r.name,
                actor_model,
                iri: r.iri,
                users_api: r.users_api,
                login: r.login,
                providers: r.providers,
                builtin: r.builtin,
                template,
                oauth,
            });
        }
        let reg = Self {
            version: raw.version,
            issuers,
        };
        for t in [TENANT_TEMPLATE, FARM_TEMPLATE] {
            if reg.find(t).is_none_or(|i| !i.template) {
                return Err(IssuerRegistryError::Template(format!(
                    "the `{t}` template is missing"
                )));
            }
        }
        match reg.find(PASSWORD) {
            None => return Err(IssuerRegistryError::Builtin(PASSWORD, "is missing")),
            Some(p) if !p.builtin || !p.login || p.actor_model != ActorModel::Numeric => {
                return Err(IssuerRegistryError::Builtin(
                    PASSWORD,
                    "must be builtin, numeric and a login provider",
                ));
            }
            Some(_) => {}
        }
        match reg.find(INSTANCE) {
            None => return Err(IssuerRegistryError::Builtin(INSTANCE, "is missing")),
            Some(i) if !i.builtin || i.login || i.actor_model != ActorModel::ProviderOnly => {
                return Err(IssuerRegistryError::Builtin(
                    INSTANCE,
                    "must be builtin, provider-only and never a login provider",
                ));
            }
            Some(_) => {}
        }
        Ok(reg)
    }

    /// The embedded `docs/registry/issuers.toml`.
    ///
    /// # Panics
    ///
    /// If the embedded registry is invalid, which the crate's tests rule out.
    #[must_use]
    pub fn default_registry() -> &'static Self {
        static DEFAULT: std::sync::OnceLock<IssuerRegistry> = std::sync::OnceLock::new();
        DEFAULT.get_or_init(|| Self::parse(crate::ISSUERS_TOML).expect("embedded issuers.toml"))
    }

    /// The registry version.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Every entry, templates included, in registry order.
    #[must_use]
    pub fn issuers(&self) -> &[Issuer] {
        &self.issuers
    }

    fn find(&self, code: &str) -> Option<&Issuer> {
        self.issuers.iter().find(|i| i.code == code)
    }

    /// A registered issuer by code. Templates are not issuers; see [`Self::for_tenant`].
    #[must_use]
    pub fn by_code(&self, code: &str) -> Option<&Issuer> {
        self.find(code).filter(|i| !i.template)
    }

    /// Whether a code is reserved and can never be a tenant, provider or issuer code.
    #[must_use]
    pub fn is_reserved(code: &str) -> bool {
        RESERVED_CODES.contains(&code)
    }

    /// The issuer of a tenant: the `{tenant}` template under the tenant's issuer code
    /// (0079 §1), with the IRI template's `{tenant base}` filled in.
    ///
    /// # Panics
    ///
    /// Never: the constructor checked the template exists.
    #[must_use]
    pub fn for_tenant(&self, code: &str, tenant_base: &str) -> Issuer {
        self.instantiate(TENANT_TEMPLATE, code, "{tenant base}", tenant_base)
    }

    /// The farm as an issuer: the `{farm}` template under the farm code (0079 §4), with
    /// `{farm base}` filled in (0028 §2, 0046 §6–7).
    ///
    /// # Panics
    ///
    /// Never: the constructor checked the template exists.
    #[must_use]
    pub fn for_farm(&self, farm_code: &str, farm_base: &str) -> Issuer {
        self.instantiate(FARM_TEMPLATE, farm_code, "{farm base}", farm_base)
    }

    fn instantiate(&self, template: &str, code: &str, placeholder: &str, base: &str) -> Issuer {
        let t = self.find(template).expect("checked at parse");
        Issuer {
            code: code.to_string(),
            name: t.name.clone(),
            actor_model: t.actor_model,
            iri: t
                .iri
                .as_ref()
                .map(|i| i.replace(placeholder, base.trim_end_matches('/'))),
            users_api: t.users_api.clone(),
            login: t.login,
            providers: Vec::new(),
            builtin: false,
            template: false,
            oauth: None,
        }
    }

    /// The issuers that serve login through OAuth, in registry order (0088 §1).
    pub fn oauth_providers(&self) -> impl Iterator<Item = &Issuer> {
        self.issuers
            .iter()
            .filter(|i| i.login && !i.template && i.oauth.is_some())
    }

    /// The strict-name prefix of an OAuth issuer, `{label}-` (0102 §1, §2).
    #[must_use]
    pub fn name_prefix(issuer: &Issuer) -> Option<String> {
        issuer.oauth.as_ref().map(|o| format!("{}-", o.label))
    }

    /// The OAuth issuer whose strict-name prefix a name begins with, case-insensitively,
    /// if any: every such prefix is reserved for the names derived from that issuer's
    /// usernames, whether or not the instance offers the issuer or has strict names on
    /// (0102 §2, A1). This implements 0102 §2 (A1).
    #[must_use]
    pub fn reserving(&self, name: &str) -> Option<&Issuer> {
        let lower = name.to_lowercase();
        self.oauth_providers()
            .find(|i| Self::name_prefix(i).is_some_and(|p| lower.starts_with(&p.to_lowercase())))
    }

    /// The issuers that may serve as identity providers for login, in registry order.
    pub fn login_providers(&self) -> impl Iterator<Item = &Issuer> {
        self.issuers.iter().filter(|i| i.login && !i.template)
    }

    /// The issuer a provider's adapter attributes actors to, if any.
    #[must_use]
    pub fn for_provider(&self, provider_slug: &str) -> Option<&Issuer> {
        self.issuers
            .iter()
            .find(|i| !i.template && i.providers.iter().any(|p| p == provider_slug))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_codes_are_rfc4648_base32() {
        let leaf: [u8; 32] = core::array::from_fn(|i| u8::try_from(i).unwrap());
        assert_eq!(derived_code(&leaf), "aaaqeayeaudaocajbifqydiob4");
        assert_eq!(derived_code(&[0xff; 32]), "7".repeat(26));
        assert!(is_derived_code(&derived_code(&leaf)));
        assert!(!is_derived_code("librarybase"));
        assert!(!is_derived_code(&"a".repeat(25)));
        assert!(
            !is_derived_code(&"1".repeat(26)),
            "1 is not in the alphabet"
        );
    }

    #[test]
    fn registered_codes_are_shorter_than_derived_ones() {
        let long = "a".repeat(26);
        let toml = format!(
            "{}\n[[issuer]]\ncode = \"{long}\"\nname = \"x\"\nactor_model = \"numeric\"\n",
            crate::ISSUERS_TOML
        );
        assert!(matches!(
            IssuerRegistry::parse(&toml),
            Err(IssuerRegistryError::TooLong(code)) if code == long
        ));
        for i in IssuerRegistry::default_registry().issuers() {
            assert!(
                i.template || i.code.len() <= MAX_REGISTERED_CODE,
                "{}",
                i.code
            );
        }
    }

    #[test]
    fn embedded_registry_parses() {
        let r = IssuerRegistry::default_registry();
        assert_eq!(r.version(), 1);
        let wd = r.by_code("wikidatawiki").unwrap();
        assert_eq!(wd.actor_model, ActorModel::Numeric);
        assert_eq!(r.for_provider("wikidata").unwrap().code, "wikidatawiki");
        assert!(r.by_code("{tenant}").is_none(), "templates are not issuers");
        assert!(
            r.by_code("openalex")
                .is_some_and(|i| i.actor_model == ActorModel::ProviderOnly)
        );
        assert!(r.by_code("password").unwrap().builtin);
        assert!(r.by_code("instance").unwrap().builtin);
        assert!(r.by_code("wikimedia-central").unwrap().iri.is_none());
        let logins: Vec<&str> = r.login_providers().map(|i| i.code.as_str()).collect();
        assert!(logins.contains(&"password") && logins.contains(&"wikimedia-central"));
        assert!(!logins.contains(&"instance"));
    }

    #[test]
    fn wikimedia_serves_login_through_oauth() {
        let r = IssuerRegistry::default_registry();
        let wm = r.by_code("wikimedia-central").unwrap();
        let o = wm.oauth.as_ref().expect("an oauth table");
        assert_eq!(o.subject, SubjectKind::Central);
        assert_eq!(o.label, "Wikimedia");
        assert!(o.authorize.starts_with("https://meta.wikimedia.org/"));
        let codes: Vec<&str> = r.oauth_providers().map(|i| i.code.as_str()).collect();
        assert_eq!(codes, ["wikimedia-central", "github", "linkedin"]);
        // The field map defaults to what MediaWiki's profile calls them (0122 §2).
        assert_eq!(
            (
                o.subject_field.as_str(),
                o.username_field.as_str(),
                o.name_field.as_str()
            ),
            ("sub", "username", "name")
        );
        assert_eq!(o.scope, None);
    }

    #[test]
    fn github_and_linkedin_serve_login() {
        // 0122 §2
        let r = IssuerRegistry::default_registry();
        let gh = r.by_code("github").unwrap();
        let o = gh.oauth.as_ref().expect("an oauth table");
        assert_eq!(o.subject, SubjectKind::Provider);
        assert_eq!(
            (
                o.subject_field.as_str(),
                o.username_field.as_str(),
                o.name_field.as_str()
            ),
            ("id", "login", "name")
        );
        assert_eq!(gh.iri.as_deref(), Some("https://api.github.com/user/{id}"));
        let li = r.by_code("linkedin").unwrap();
        let o = li.oauth.as_ref().expect("an oauth table");
        assert_eq!(o.subject, SubjectKind::Provider);
        assert_eq!(o.subject_field, "sub");
        assert_eq!(o.scope.as_deref(), Some("openid profile"));
        assert!(li.iri.is_none(), "LinkedIn publishes no page for a subject");
        assert_eq!(
            r.reserving("GitHub-octocat").map(|i| i.code.as_str()),
            Some("github")
        );
    }

    #[test]
    fn a_providers_own_subject_is_kept_as_given() {
        // 0122 §2
        let p = SubjectKind::Provider;
        assert_eq!(p.normalize(" 583231 ").as_deref(), Some("583231"));
        assert_eq!(p.normalize("782bbtaQ").as_deref(), Some("782bbtaQ"));
        assert_eq!(
            p.normalize("mw:CentralAuth:7").as_deref(),
            Some("mw:CentralAuth:7")
        );
        assert_eq!(p.normalize(""), None);
        assert_eq!(p.normalize("a b"), None);
        assert_eq!(
            p.normalize(&"x".repeat(PROVIDER_SUBJECT_MAX_BYTES + 1)),
            None
        );
        assert_eq!(p.provider(), None);
    }

    #[test]
    fn subjects_normalize() {
        let c = SubjectKind::Central;
        assert_eq!(c.normalize("7654321").as_deref(), Some("7654321"));
        assert_eq!(
            c.normalize("mw:CentralAuth:7654321").as_deref(),
            Some("7654321")
        );
        assert_eq!(c.normalize("mw:local:7654321"), None, "another numbering");
        assert_eq!(c.normalize("mw:CentralAuth:x"), None);
        assert_eq!(c.normalize("0"), None);
        assert_eq!(
            SubjectKind::Local.normalize("mw:local:42").as_deref(),
            Some("42")
        );
    }

    #[test]
    fn an_oauth_table_is_checked() {
        let base = crate::ISSUERS_TOML;
        let bad_subject = format!(
            "{base}\n[[issuer]]\ncode = \"x\"\nname = \"X\"\nactor_model = \"numeric\"\nlogin = true\n[issuer.oauth]\nauthorize = \"https://a\"\ntoken = \"https://b\"\nprofile = \"https://c\"\nsubject = \"global\"\n"
        );
        assert!(IssuerRegistry::parse(&bad_subject).is_err());
        let no_login = bad_subject
            .replace("login = true", "login = false")
            .replace("\"global\"", "\"local\"");
        assert!(IssuerRegistry::parse(&no_login).is_err());
        let plain_http = bad_subject
            .replace("\"global\"", "\"local\"")
            .replace("https://a", "http://a");
        assert!(IssuerRegistry::parse(&plain_http).is_err());
        let ok = bad_subject.replace("\"global\"", "\"local\"");
        assert!(IssuerRegistry::parse(&ok).is_ok());
        // The field map and the scope (0122 §2).
        let mapped = format!(
            "{}subject_field = \"id\"\nusername_field = \"login\"\nscope = \"openid profile\"\n",
            ok.replace("\"local\"", "\"provider\"")
        );
        let parsed = IssuerRegistry::parse(&mapped).unwrap();
        let o = parsed.by_code("x").unwrap().oauth.clone().unwrap();
        assert_eq!(o.subject, SubjectKind::Provider);
        assert_eq!(
            (o.subject_field.as_str(), o.username_field.as_str()),
            ("id", "login")
        );
        assert_eq!(o.name_field, "name");
        assert!(IssuerRegistry::parse(&format!("{ok}subject_field = \"\"\n")).is_err());
        assert!(IssuerRegistry::parse(&format!("{ok}scope = \" \"\n")).is_err());
        // The label with its hyphen is at most 20 bytes, with no hyphen of its own
        // (0102 §2).
        let long_label = format!("{ok}label = \"{}\"\n", "x".repeat(LABEL_MAX_BYTES + 1));
        assert!(IssuerRegistry::parse(&long_label).is_err());
        let hyphen = format!("{ok}label = \"Wiki-Media\"\n");
        assert!(IssuerRegistry::parse(&hyphen).is_err());
        let fits = format!("{ok}label = \"{}\"\n", "x".repeat(LABEL_MAX_BYTES));
        assert!(IssuerRegistry::parse(&fits).is_ok());
    }

    #[test]
    fn strict_name_prefixes_are_reserved() {
        // 0102 §2
        let r = IssuerRegistry::default_registry();
        assert_eq!(
            r.reserving("Wikimedia-Alice").map(|i| i.code.as_str()),
            Some("wikimedia-central")
        );
        assert_eq!(
            r.reserving("wikimedia-alice").map(|i| i.code.as_str()),
            Some("wikimedia-central"),
            "case-insensitively"
        );
        assert!(
            r.reserving("Wikimedia").is_none(),
            "the hyphen is part of it"
        );
        assert!(r.reserving("Alice").is_none());
        let wm = r.by_code("wikimedia-central").unwrap();
        assert_eq!(
            IssuerRegistry::name_prefix(wm).as_deref(),
            Some("Wikimedia-")
        );
    }

    #[test]
    fn tenant_and_farm_issuers_come_from_the_templates() {
        let r = IssuerRegistry::default_registry();
        let lb = r.for_tenant("librarybase", "https://librarybase.org/");
        assert_eq!(lb.code, "librarybase");
        assert_eq!(lb.iri.as_deref(), Some("https://librarybase.org/user/{id}"));
        assert!(!lb.login && !lb.template);
        let farm = r.for_farm("scatter", "https://scatter.red");
        assert_eq!(
            farm.iri.as_deref(),
            Some("https://scatter.red/instance/user/{id}")
        );
        assert!(farm.login);
        for c in ["instance", "password", "local"] {
            assert!(IssuerRegistry::is_reserved(c));
        }
        assert!(!IssuerRegistry::is_reserved("librarybase"));
    }

    #[test]
    fn rejects_bad_registries() {
        let base = |extra: &str| format!("{}\n{extra}", crate::ISSUERS_TOML);
        assert!(matches!(
            IssuerRegistry::parse(&base(
                "[[issuer]]\ncode = \"Bad Code\"\nname = \"x\"\nactor_model = \"numeric\""
            )),
            Err(IssuerRegistryError::BadCode(_))
        ));
        assert!(matches!(
            IssuerRegistry::parse(&base(
                "[[issuer]]\ncode = \"wikidatawiki\"\nname = \"x\"\nactor_model = \"numeric\""
            )),
            Err(IssuerRegistryError::Duplicate(_))
        ));
        assert!(matches!(
            IssuerRegistry::parse(&base(
                "[[issuer]]\ncode = \"x\"\nname = \"x\"\nactor_model = \"numeric\"\niri = \"https://x/user\""
            )),
            Err(IssuerRegistryError::BadIriTemplate(_))
        ));
        assert!(matches!(
            IssuerRegistry::parse(&base(
                "[[issuer]]\ncode = \"x\"\nname = \"x\"\nactor_model = \"other\""
            )),
            Err(IssuerRegistryError::Toml(_))
        ));
        assert!(matches!(
            IssuerRegistry::parse(&base(
                "[[issuer]]\ncode = \"{other}\"\nname = \"x\"\nactor_model = \"numeric\"\ntemplate = true"
            )),
            Err(IssuerRegistryError::Template(_))
        ));
        assert!(matches!(
            IssuerRegistry::parse("version = 1\n"),
            Err(IssuerRegistryError::Template(_))
        ));
        assert!(matches!(
            IssuerRegistry::parse("version = 2\n"),
            Err(IssuerRegistryError::Version(2))
        ));
    }
}
