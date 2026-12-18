//! The `scatter:v0/upload` payload type (0039 §2; 12 §1.3).

use serde::{Deserialize, Serialize};

use crate::types::MediaType;

/// The payload type.
pub const PAYLOAD_UPLOAD: &str = "scatter:v0/upload";

/// What an upload record does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// The first version of a file.
    Upload,
    /// A new version over an existing file.
    Overwrite,
    /// An earlier version's bytes made current again.
    Revert,
    /// A version brought from another wiki.
    Import,
}

impl Action {
    /// The action's name, as written in the content part.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Action::Upload => "upload",
            Action::Overwrite => "overwrite",
            Action::Revert => "revert",
            Action::Import => "import",
        }
    }
}

/// The coordinates of the version a `revert` points back at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertTo {
    /// The partition holding that version's record.
    pub partition: String,
    /// Its offset there.
    pub offset: u64,
}

/// The content part of an upload record: one file version.
///
/// The hashes are lowercase hexadecimal strings and `duration` is whole milliseconds
/// (0039 A18), so the part holds no byte string and no float.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upload {
    /// What the record does.
    pub action: Action,
    /// The SHA-256 of the bytes, their address in the blob store (03 §8): 64 hex digits.
    pub sha256: String,
    /// The SHA-1 of the bytes, for MediaWiki compatibility only: 40 hex digits.
    pub sha1: String,
    /// The size in bytes.
    pub size: u64,
    /// The MIME type, as detected from the bytes.
    pub mime: String,
    /// MediaWiki's media type.
    pub media_type: MediaType,
    /// The width in pixels, where the type has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// The height in pixels, where the type has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// The number of pages, where the type has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    /// The duration in milliseconds, where the type has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<u64>,
    /// For `revert`, the version reverted to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_to: Option<RevertTo>,
    /// For `import`, the upstream timestamp, as the source's own string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_time: Option<String>,
    /// For `import`, the upstream uploader (0007 §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_actor: Option<String>,
}

/// Why a content part is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invalid {
    /// A hash is not lowercase hexadecimal of its length; the field's name.
    Hash(&'static str),
    /// The MIME type is empty or not `type/subtype`.
    Mime,
    /// A field the action needs is missing, or one it may not carry is present; the
    /// field's name.
    Field(&'static str),
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Invalid::Hash(name) => write!(f, "`{name}` is not a lowercase hexadecimal hash"),
            Invalid::Mime => f.write_str("`mime` is not a MIME type"),
            Invalid::Field(name) => write!(f, "`{name}` does not go with the action"),
        }
    }
}

impl std::error::Error for Invalid {}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Upload {
    /// The content part as JSON: the type's one encoding (22 §1.2 rule 4).
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Reads a content part, refusing one that is not valid.
    pub fn from_json(value: serde_json::Value) -> Result<Self, String> {
        let upload: Self = serde_json::from_value(value).map_err(|e| e.to_string())?;
        upload.validate().map_err(|e| e.to_string())?;
        Ok(upload)
    }

    /// Checks the part: well-formed hashes and MIME type, the fields of `revert` and
    /// `import` exactly where the action carries them.
    pub fn validate(&self) -> Result<(), Invalid> {
        if !is_hex(&self.sha256, 64) {
            return Err(Invalid::Hash("sha256"));
        }
        if !is_hex(&self.sha1, 40) {
            return Err(Invalid::Hash("sha1"));
        }
        let mime_ok = self
            .mime
            .split_once('/')
            .is_some_and(|(t, s)| !t.is_empty() && !s.is_empty() && !s.contains('/'))
            && !self.mime.contains(char::is_whitespace);
        if !mime_ok {
            return Err(Invalid::Mime);
        }
        if self.revert_to.is_some() != (self.action == Action::Revert) {
            return Err(Invalid::Field("revert_to"));
        }
        if self.action != Action::Import {
            if self.source_time.is_some() {
                return Err(Invalid::Field("source_time"));
            }
            if self.source_actor.is_some() {
                return Err(Invalid::Field("source_actor"));
            }
        } else if self.source_time.is_none() {
            return Err(Invalid::Field("source_time"));
        }
        Ok(())
    }

    /// The fields in which a part a client supplied differs from the one the server
    /// computed from the bytes: empty when they agree. A signed upload carries its own
    /// content part, and the server refuses it when this is not empty, so that nothing
    /// the server fills in enters a signed part (0039 A18; 12 §1.3).
    #[must_use]
    pub fn differs_from(&self, computed: &Upload) -> Vec<&'static str> {
        let mut out = Vec::new();
        let mut check = |name, same: bool| {
            if !same {
                out.push(name);
            }
        };
        check("action", self.action == computed.action);
        check("sha256", self.sha256 == computed.sha256);
        check("sha1", self.sha1 == computed.sha1);
        check("size", self.size == computed.size);
        check("mime", self.mime == computed.mime);
        check("media_type", self.media_type == computed.media_type);
        check("width", self.width == computed.width);
        check("height", self.height == computed.height);
        check("pages", self.pages == computed.pages);
        check("duration", self.duration == computed.duration);
        check("revert_to", self.revert_to == computed.revert_to);
        check("source_time", self.source_time == computed.source_time);
        check("source_actor", self.source_actor == computed.source_actor);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Upload {
        Upload {
            action: Action::Upload,
            sha256: "ab".repeat(32),
            sha1: "cd".repeat(20),
            size: 1234,
            mime: "image/png".into(),
            media_type: MediaType::Bitmap,
            width: Some(640),
            height: Some(480),
            pages: None,
            duration: None,
            revert_to: None,
            source_time: None,
            source_actor: None,
        }
    }

    // 0039 §2: the content part's fields, as the chapter's table names them.
    #[test]
    fn the_content_part_has_one_json_form() {
        let json = sample().to_json();
        assert_eq!(
            json,
            serde_json::json!({
                "action": "upload",
                "sha256": "ab".repeat(32),
                "sha1": "cd".repeat(20),
                "size": 1234,
                "mime": "image/png",
                "media_type": "BITMAP",
                "width": 640,
                "height": 480,
            })
        );
        assert_eq!(Upload::from_json(json).unwrap(), sample());
    }

    // 0039 A18: hashes are lowercase hexadecimal strings.
    #[test]
    fn hashes_are_lowercase_hex_of_their_length() {
        let mut u = sample();
        u.sha256 = "AB".repeat(32);
        assert_eq!(u.validate(), Err(Invalid::Hash("sha256")));
        let mut u = sample();
        u.sha1 = "cd".repeat(19);
        assert_eq!(u.validate(), Err(Invalid::Hash("sha1")));
        assert!(Upload::from_json(u.to_json()).is_err());
    }

    // 0039 §2: `revert` names the version reverted to, `import` the upstream timestamp.
    #[test]
    fn revert_and_import_carry_their_fields_and_nothing_else_does() {
        let mut u = sample();
        u.action = Action::Revert;
        assert_eq!(u.validate(), Err(Invalid::Field("revert_to")));
        u.revert_to = Some(RevertTo {
            partition: "pages".into(),
            offset: 7,
        });
        assert_eq!(u.validate(), Ok(()));
        u.action = Action::Overwrite;
        assert_eq!(u.validate(), Err(Invalid::Field("revert_to")));

        let mut u = sample();
        u.source_time = Some("2020-01-01T00:00:00Z".into());
        assert_eq!(u.validate(), Err(Invalid::Field("source_time")));
        u.action = Action::Import;
        assert_eq!(u.validate(), Ok(()));
        u.source_time = None;
        assert_eq!(u.validate(), Err(Invalid::Field("source_time")));
    }

    #[test]
    fn a_mime_type_is_type_slash_subtype() {
        for bad in ["", "png", "image/", "/png", "image/png/x", "image/ png"] {
            let mut u = sample();
            u.mime = bad.into();
            assert_eq!(u.validate(), Err(Invalid::Mime), "{bad:?}");
        }
    }

    // 0039 A18: a signed upload's content part must equal what the server computes.
    #[test]
    fn a_supplied_part_is_compared_field_by_field() {
        let computed = sample();
        assert!(sample().differs_from(&computed).is_empty());
        let mut supplied = sample();
        supplied.mime = "image/jpeg".into();
        supplied.width = None;
        assert_eq!(supplied.differs_from(&computed), ["mime", "width"]);
    }
}
