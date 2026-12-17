//! The file-type registry, embedding `docs/registry/file-types.toml` (0039 §5; 12 §3.1).

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::detect::Magic;

/// The registry file, as embedded.
pub const FILE_TYPES_TOML: &str = include_str!("../../../docs/registry/file-types.toml");

/// MediaWiki's media types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaType {
    /// Raster images.
    #[serde(rename = "BITMAP")]
    Bitmap,
    /// Vector images.
    #[serde(rename = "DRAWING")]
    Drawing,
    /// Audio.
    #[serde(rename = "AUDIO")]
    Audio,
    /// Video.
    #[serde(rename = "VIDEO")]
    Video,
    /// Other multimedia.
    #[serde(rename = "MULTIMEDIA")]
    Multimedia,
    /// Office documents, PDF among them.
    #[serde(rename = "OFFICE")]
    Office,
    /// Text.
    #[serde(rename = "TEXT")]
    Text,
    /// Archives.
    #[serde(rename = "ARCHIVE")]
    Archive,
    /// 3D models.
    #[serde(rename = "3D")]
    ThreeD,
    /// None of the others.
    #[serde(rename = "UNKNOWN")]
    Unknown,
}

/// How the media base serves a type (0039 §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Serve {
    /// Shown by the browser.
    Inline,
    /// Downloaded.
    Attachment,
}

/// One permitted type.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileType {
    /// File-name extensions, in lower case; the first is canonical and names the type in
    /// `files.types`.
    pub extensions: Vec<String>,
    /// The MIME type the bytes must be detected as.
    pub mime: String,
    /// MediaWiki's media type.
    pub media_type: MediaType,
    /// How the type is detected.
    pub magic: Magic,
    /// Inline or attachment.
    pub serve: Serve,
    /// The thumbnailer's name, or `none`.
    pub thumbnailer: String,
    /// Allowed unless the instance's `files.types` says otherwise.
    pub default: bool,
}

impl FileType {
    /// The type's name: its canonical extension.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.extensions[0]
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[allow(dead_code)]
    version: u32,
    #[serde(rename = "type")]
    types: Vec<FileType>,
}

/// The registry.
#[derive(Debug, Clone)]
pub struct FileTypes {
    types: Vec<FileType>,
}

impl FileTypes {
    /// The embedded registry.
    ///
    /// # Panics
    ///
    /// If the embedded file does not parse, which its test rules out.
    #[must_use]
    pub fn embedded() -> &'static FileTypes {
        static R: OnceLock<FileTypes> = OnceLock::new();
        R.get_or_init(|| Self::parse(FILE_TYPES_TOML).expect("the embedded registry parses"))
    }

    /// Parses a registry file, refusing an entry with no extension, an extension that is
    /// not lower case, one that two entries share, and one nothing may permit.
    pub fn parse(text: &str) -> Result<Self, String> {
        let f: File = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut seen = std::collections::BTreeSet::new();
        for t in &f.types {
            if t.extensions.is_empty() {
                return Err(format!("the `{}` entry has no extension", t.mime));
            }
            for e in &t.extensions {
                if e.is_empty() || *e != e.to_lowercase() {
                    return Err(format!("extension `{e}` is not lower case"));
                }
                if prohibited_extension(e) {
                    return Err(format!("extension `{e}` is never permitted"));
                }
                if !seen.insert(e.clone()) {
                    return Err(format!("extension `{e}` is listed twice"));
                }
            }
            if prohibited_mime(&t.mime) {
                return Err(format!("MIME type `{}` is never permitted", t.mime));
            }
        }
        Ok(Self { types: f.types })
    }

    /// Every type.
    #[must_use]
    pub fn all(&self) -> &[FileType] {
        &self.types
    }

    /// The type an extension names, matched without regard to case.
    #[must_use]
    pub fn by_extension(&self, extension: &str) -> Option<&FileType> {
        let e = extension.to_lowercase();
        self.types.iter().find(|t| t.extensions.contains(&e))
    }

    /// The names of the types allowed by default: what `files.types` holds while the
    /// instance has not set it.
    pub fn defaults(&self) -> impl Iterator<Item = &str> {
        self.types.iter().filter(|t| t.default).map(FileType::name)
    }
}

/// Extensions nothing may permit, whatever configuration says: MediaWiki's
/// `$wgProhibitedFileExtensions`, and the scripts and executables the registry's header
/// names.
const PROHIBITED_EXTENSIONS: [&str; 36] = [
    "html", "htm", "js", "jsb", "mhtml", "mht", "xhtml", "xht", "php", "phtml", "php3", "php4",
    "php5", "phps", "phar", "shtml", "jhtml", "pl", "py", "cgi", "exe", "scr", "dll", "msi", "vbs",
    "bat", "com", "pif", "cmd", "vxd", "cpl", "xml", "sh", "ps1", "mjs", "jar",
];

/// Whether an extension is one nothing may permit. Matched without regard to case.
#[must_use]
pub fn prohibited_extension(extension: &str) -> bool {
    PROHIBITED_EXTENSIONS.contains(&extension.to_lowercase().as_str())
}

/// Whether a MIME type is one nothing may permit (`$wgMimeTypeExclusions`).
fn prohibited_mime(mime: &str) -> bool {
    matches!(
        mime,
        "text/html"
            | "application/xhtml+xml"
            | "application/javascript"
            | "text/javascript"
            | "text/x-javascript"
            | "application/x-shellscript"
            | "application/x-php"
            | "text/x-php"
            | "text/x-python"
            | "text/x-perl"
            | "text/x-bash"
            | "text/x-sh"
            | "text/x-csh"
            | "text/scriptlet"
            | "application/x-msdownload"
            | "application/x-msmetafile"
            | "application/java"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0039 §5: the registry lists each permitted type.
    #[test]
    fn the_embedded_registry_parses() {
        let r = FileTypes::parse(FILE_TYPES_TOML).unwrap();
        let png = r.by_extension("PNG").unwrap();
        assert_eq!(png.mime, "image/png");
        assert_eq!(png.media_type, MediaType::Bitmap);
        assert_eq!(png.serve, Serve::Inline);
        assert_eq!(r.by_extension("jpeg").unwrap().name(), "jpg");
        assert!(r.by_extension("exe").is_none());
    }

    // 0039 A18: `json` is in the registry, off by default, and served as an attachment.
    #[test]
    fn json_is_not_a_default_type() {
        let r = FileTypes::embedded();
        let json = r.by_extension("json").unwrap();
        assert!(!json.default);
        assert_eq!(json.serve, Serve::Attachment);
        assert_eq!(json.magic, Magic::Json);
        assert!(r.defaults().any(|n| n == "png"));
        assert!(!r.defaults().any(|n| n == "json"));
    }

    // 0039 §5: types MediaWiki prohibits outright are never permitted.
    #[test]
    fn a_registry_cannot_permit_a_prohibited_type() {
        let entry = |ext: &str, mime: &str| {
            format!(
                "version = 1\n[[type]]\nextensions = [\"{ext}\"]\nmime = \"{mime}\"\n\
                 media_type = \"TEXT\"\nmagic = \"json\"\nserve = \"attachment\"\n\
                 thumbnailer = \"none\"\ndefault = false\n"
            )
        };
        assert!(FileTypes::parse(&entry("txt", "text/plain")).is_ok());
        for ext in ["html", "php", "exe", "js", "sh"] {
            assert!(
                FileTypes::parse(&entry(ext, "text/plain")).is_err(),
                "{ext}"
            );
            assert!(prohibited_extension(&ext.to_uppercase()));
        }
        assert!(FileTypes::parse(&entry("txt", "text/html")).is_err());
    }
}
