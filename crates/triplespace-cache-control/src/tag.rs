//! One tag vocabulary for responses and purges (0127 §2; 03 §10.5, §12.4).

use std::fmt;

/// A cache tag: what a public response carries in `Cache-Tag` and what the purge queue
/// holds. There is a variant for each prefix, [`fmt::Display`] is the one way to write a
/// tag and [`Tag::parse`] the one way to read it.
///
/// A tag is written in ASCII, as one token of a header's list (03 §10.5; 0127 A9): of
/// the text it is made of (an ID, a slug, a key) every byte outside printable ASCII, and
/// a space, a comma and a percent sign, is written `%XX`. So a tag is a header value
/// whatever its ID holds, no reader splits it, and the proxy is sent the purge under the
/// spelling the response carried. An ID of printable ASCII with none of the three, which
/// is every minted ID, is written as it is.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tag {
    /// `page:{page ID}`.
    Page(u64),
    /// `entity:{ID}`.
    Entity(String),
    /// `tenant:{slug}`: every public answer of the tenant.
    Tenant(String),
    /// `record:{partition}:{offset}`.
    Record {
        /// The record's partition.
        partition: u64,
        /// Its offset there.
        offset: u64,
    },
    /// `file:{tenant}:{page ID}`: every version of a file.
    File {
        /// The file's tenant.
        tenant: String,
        /// Its page.
        page: u64,
    },
    /// `blob:{scope}:{sha256}`: the bytes of one hash in one scope.
    Blob {
        /// The scope the bytes are stored under.
        scope: String,
        /// Their SHA-256, in hexadecimal.
        sha256: String,
    },
    /// `actor:{key}`.
    Actor(String),
    /// `ns:{number}`: every page of a namespace.
    Ns(i64),
    /// `graph:{name}`.
    Graph(String),
    /// `set:{ID}`.
    Set(String),
    /// `suggest:{tenant}`: the tenant's suggestion lists.
    Suggest(String),
    /// `statement:{GUID}`: what a restriction on one statement queues beside its entity's
    /// tag (03 §9.6). No response carries it.
    Statement(String),
    /// `property:{ID}`: what a restriction on a property queues beside the tenant's tag
    /// (03 §9.6). No response carries it.
    Property(String),
    /// `blob:{takedown ID}`: what a takedown queues (12 §5.4). It names the takedown and
    /// never the hash, which is in no header (0006 §3), and no response carries it.
    Takedown(u64),
    /// `dump:{tenant}:{name}`: the files of one dump, which its withdrawal queues (09
    /// §9.7; 0118 A28).
    Dump {
        /// The tenant's slug.
        tenant: String,
        /// The dump's name.
        name: String,
    },
}

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Page(id) => write!(f, "page:{id}"),
            Self::Entity(id) => write!(f, "entity:{}", Ascii(id)),
            Self::Tenant(slug) => write!(f, "tenant:{}", Ascii(slug)),
            Self::Record { partition, offset } => write!(f, "record:{partition}:{offset}"),
            Self::File { tenant, page } => write!(f, "file:{}:{page}", Ascii(tenant)),
            Self::Blob { scope, sha256 } => {
                write!(f, "blob:{}:{}", Ascii(scope), Ascii(sha256))
            }
            Self::Actor(key) => write!(f, "actor:{}", Ascii(key)),
            Self::Ns(number) => write!(f, "ns:{number}"),
            Self::Graph(name) => write!(f, "graph:{}", Ascii(name)),
            Self::Set(id) => write!(f, "set:{}", Ascii(id)),
            Self::Suggest(tenant) => write!(f, "suggest:{}", Ascii(tenant)),
            Self::Statement(guid) => write!(f, "statement:{}", Ascii(guid)),
            Self::Property(id) => write!(f, "property:{}", Ascii(id)),
            Self::Takedown(id) => write!(f, "blob:{id}"),
            Self::Dump { tenant, name } => write!(f, "dump:{}:{}", Ascii(tenant), Ascii(name)),
        }
    }
}

/// A tag's text as it is written: printable ASCII as it is, and every other byte, a
/// space, a comma and a percent sign as `%XX` (0127 A9).
struct Ascii<'a>(&'a str);

impl fmt::Display for Ascii<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write as _;
        for b in self.0.bytes() {
            if b.is_ascii_graphic() && b != b'%' && b != b',' {
                f.write_char(char::from(b))?;
            } else {
                write!(f, "%{b:02X}")?;
            }
        }
        Ok(())
    }
}

/// The text [`Ascii`] wrote as `part`: each `%XX` is its byte. `None` for a percent sign
/// that begins no such escape and for bytes that are not UTF-8. Any other byte that would
/// have been escaped and is not reads as itself, so a row the purge queue has held since
/// before tags were written in ASCII is read as it was written, unless its ID holds a
/// percent sign.
fn decoded(part: &str) -> Option<String> {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&b) = bytes.get(at) {
        if b == b'%' {
            let hex = |k: usize| char::from(*bytes.get(at + k)?).to_digit(16);
            out.push(u8::try_from(hex(1)? * 16 + hex(2)?).ok()?);
            at += 3;
        } else {
            out.push(b);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl Tag {
    /// The tag a string names, or `None` for one of no known prefix or the wrong shape.
    /// A blob's scope and a file's tenant may hold a colon; a hash and a page ID do not,
    /// so each is read from the end. A `blob:` with a number alone is a takedown's.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (prefix, rest) = text.split_once(':')?;
        if rest.is_empty() {
            return None;
        }
        Some(match prefix {
            "page" => Self::Page(rest.parse().ok()?),
            "entity" => Self::Entity(decoded(rest)?),
            "tenant" => Self::Tenant(decoded(rest)?),
            "record" => {
                let (partition, offset) = rest.split_once(':')?;
                Self::Record {
                    partition: partition.parse().ok()?,
                    offset: offset.parse().ok()?,
                }
            }
            "file" => {
                let (tenant, page) = rest.rsplit_once(':')?;
                Self::File {
                    tenant: decoded(tenant)?,
                    page: page.parse().ok()?,
                }
            }
            "blob" if !rest.contains(':') => Self::Takedown(rest.parse().ok()?),
            "blob" => {
                let (scope, sha256) = rest.rsplit_once(':')?;
                if scope.is_empty() || sha256.is_empty() {
                    return None;
                }
                Self::Blob {
                    scope: decoded(scope)?,
                    sha256: decoded(sha256)?,
                }
            }
            "actor" => Self::Actor(decoded(rest)?),
            "ns" => Self::Ns(rest.parse().ok()?),
            "graph" => Self::Graph(decoded(rest)?),
            "set" => Self::Set(decoded(rest)?),
            "suggest" => Self::Suggest(decoded(rest)?),
            "statement" => Self::Statement(decoded(rest)?),
            "property" => Self::Property(decoded(rest)?),
            "dump" => {
                let (tenant, name) = rest.rsplit_once(':')?;
                if tenant.is_empty() || name.is_empty() {
                    return None;
                }
                Self::Dump {
                    tenant: decoded(tenant)?,
                    name: decoded(name)?,
                }
            }
            _ => return None,
        })
    }
}

/// What a response is about and what a purge names: a target whose hiding or erasure
/// must reach every cache that holds an answer about it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Subject {
    /// A page, by its ID.
    Page(u64),
    /// An entity, by its ID.
    Entity(String),
    /// One record.
    Record {
        /// The record's partition.
        partition: u64,
        /// Its offset there.
        offset: u64,
    },
    /// One version of a file (0039 §7, A24).
    FileVersion {
        /// The file's tenant.
        tenant: String,
        /// The file's page.
        page: u64,
        /// The scope its bytes are stored under.
        scope: String,
        /// The bytes' SHA-256, in hexadecimal.
        sha256: String,
        /// The partition of the version's record.
        partition: u64,
        /// The record's offset.
        offset: u64,
    },
}

/// The tags of `subjects`, each once and in order: what a response about them carries
/// beside its tenant's, and what a purge of them queues (03 §10.5).
#[must_use]
pub fn tags_of(subjects: &[Subject]) -> Vec<Tag> {
    let mut tags: Vec<Tag> = subjects.iter().flat_map(Subject::tags).collect();
    tags.sort();
    tags.dedup();
    tags
}

impl Subject {
    /// The subject's tags: the ones a response about it carries, and the ones a purge of
    /// it queues. This is the one function that gives both (03 §10.5). The tenant's tag is
    /// not among them: the policy adds it to a response, and a purge of one subject does
    /// not take the tenant's answers with it.
    #[must_use]
    pub fn tags(&self) -> Vec<Tag> {
        match self {
            Self::Page(id) => vec![Tag::Page(*id)],
            Self::Entity(id) => vec![Tag::Entity(id.clone())],
            Self::Record { partition, offset } => vec![Tag::Record {
                partition: *partition,
                offset: *offset,
            }],
            Self::FileVersion {
                tenant,
                page,
                scope,
                sha256,
                partition,
                offset,
            } => vec![
                Tag::Blob {
                    scope: scope.clone(),
                    sha256: sha256.clone(),
                },
                Tag::File {
                    tenant: tenant.clone(),
                    page: *page,
                },
                Tag::Record {
                    partition: *partition,
                    offset: *offset,
                },
                Tag::Page(*page),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_tag() -> Vec<(Tag, &'static str)> {
        vec![
            (Tag::Page(17), "page:17"),
            (Tag::Entity("Q42".into()), "entity:Q42"),
            (
                Tag::Entity("domain:example.org".into()),
                "entity:domain:example.org",
            ),
            (Tag::Tenant("lb".into()), "tenant:lb"),
            (
                Tag::Record {
                    partition: 7,
                    offset: 9,
                },
                "record:7:9",
            ),
            (
                Tag::File {
                    tenant: "lb".into(),
                    page: 42,
                },
                "file:lb:42",
            ),
            (
                Tag::Blob {
                    scope: "lb".into(),
                    sha256: "ab".into(),
                },
                "blob:lb:ab",
            ),
            (Tag::Actor("lb:7".into()), "actor:lb:7"),
            (Tag::Ns(-1), "ns:-1"),
            (Tag::Graph("local".into()), "graph:local"),
            (Tag::Set("S3".into()), "set:S3"),
            (Tag::Suggest("lb".into()), "suggest:lb"),
            (Tag::Statement("Q6$1-2".into()), "statement:Q6$1-2"),
            (Tag::Property("P4".into()), "property:P4"),
            (Tag::Takedown(77), "blob:77"),
            (
                Tag::Dump {
                    tenant: "lb".into(),
                    name: "20260101T000000Z".into(),
                },
                "dump:lb:20260101T000000Z",
            ),
        ]
    }

    // 0127 §2; 03 §10.5: a tag has one way to be written and one to be read, and they
    // agree for every prefix.
    #[test]
    fn a_tag_is_read_as_it_is_written() {
        for (tag, text) in every_tag() {
            assert_eq!(tag.to_string(), text);
            assert_eq!(Tag::parse(text), Some(tag), "{text}");
        }
        for bad in [
            "",
            "page",
            "page:",
            "page:x",
            "record:7",
            "record:7:x",
            "file:42",
            "blob:ab",
            "blob::ab",
            "blob:-7",
            "ns:main",
            "takedown:3",
            "Page:17",
        ] {
            assert_eq!(Tag::parse(bad), None, "{bad:?}");
        }
    }

    // 0127 §2 (A9); 03 §10.5: a tag is written in ASCII whatever its ID holds, as one
    // token of a header's list, and is read back as the same tag. A keyed ID may hold
    // any letter, and a notation's a space or a comma.
    #[test]
    fn a_tag_is_written_in_ascii() {
        let cases = [
            (
                Tag::Entity("keyword:café".into()),
                "entity:keyword:caf%C3%A9",
            ),
            (
                Tag::Entity("notation:osm:name=A, B".into()),
                "entity:notation:osm:name=A%2C%20B",
            ),
            (
                Tag::Entity("notation:x:50%".into()),
                "entity:notation:x:50%25",
            ),
            (
                Tag::Statement("keyword:café$1-2".into()),
                "statement:keyword:caf%C3%A9$1-2",
            ),
            (
                Tag::File {
                    tenant: "bücher".into(),
                    page: 42,
                },
                "file:b%C3%BCcher:42",
            ),
            (Tag::Graph("a\nb".into()), "graph:a%0Ab"),
        ];
        for (tag, written) in &cases {
            assert_eq!(tag.to_string(), *written);
            assert!(written.bytes().all(|b| b.is_ascii_graphic() && b != b','));
            assert_eq!(Tag::parse(written).as_ref(), Some(tag), "{written}");
        }
        // As a header's list, each is one token.
        let list = cases
            .iter()
            .map(|(tag, _)| tag.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let read: Vec<Tag> = list
            .split(',')
            .filter_map(|t| Tag::parse(t.trim()))
            .collect();
        assert_eq!(
            read,
            cases.iter().map(|(tag, _)| tag.clone()).collect::<Vec<_>>()
        );
        // A row queued before tags were written so reads as it was written.
        assert_eq!(
            Tag::parse("entity:keyword:café"),
            Some(Tag::Entity("keyword:café".into()))
        );
        // A percent sign that begins no escape, and bytes that are no text, name no tag.
        for bad in [
            "entity:50%",
            "entity:%4",
            "entity:%zz",
            "entity:%+f",
            "entity:caf%C3",
        ] {
            assert_eq!(Tag::parse(bad), None, "{bad:?}");
        }
    }

    // 0127 §2: a file version's subject gives the tags of its bytes, its file, its record
    // and its page (0039 A24), and the others their own.
    #[test]
    fn a_subject_gives_its_tags() {
        let text = |s: &Subject| -> Vec<String> { s.tags().iter().map(Tag::to_string).collect() };
        assert_eq!(text(&Subject::Page(3)), ["page:3"]);
        assert_eq!(text(&Subject::Entity("Q1".into())), ["entity:Q1"]);
        assert_eq!(
            text(&Subject::Record {
                partition: 1,
                offset: 2
            }),
            ["record:1:2"]
        );
        let version = Subject::FileVersion {
            tenant: "lb".into(),
            page: 42,
            scope: "lb".into(),
            sha256: "ab".into(),
            partition: 7,
            offset: 9,
        };
        assert_eq!(
            text(&version),
            ["blob:lb:ab", "file:lb:42", "record:7:9", "page:42"]
        );
    }
}
