//! Checks 1 to 3 on a file's bytes (0039 §5; 12 §3.2).

use crate::detect::{HEAD_LEN, Magic, dimensions};
use crate::name::FileName;
use crate::svg::{SvgRefusal, check_svg};
use crate::types::{FileType, FileTypes, prohibited_extension};

/// What the checks learned about a file that passed them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection<'a> {
    /// The file's type.
    pub file_type: &'a FileType,
    /// The width in pixels, where the type has one and its header says.
    pub width: Option<u32>,
    /// The height in pixels, likewise.
    pub height: Option<u32>,
}

/// Why a file is refused, with MediaWiki's error code for each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The extension names no type the tenant allows; the extension.
    Banned(String),
    /// The file is larger than the limit; the limit.
    TooLarge(u64),
    /// The bytes are not the type the extension names; that type's MIME type.
    Mismatch(String),
    /// The start of the file holds HTML or script markers.
    Scripted,
    /// The SVG check refused it.
    Svg(SvgRefusal),
}

impl Refusal {
    /// MediaWiki's error code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::Banned(_) => "filetype-banned",
            Refusal::TooLarge(_) => "file-too-large",
            Refusal::Mismatch(_) => "filetype-mime-mismatch",
            Refusal::Scripted => "verification-error",
            Refusal::Svg(r) => r.code(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Banned(e) => write!(f, "files of type `.{e}` may not be uploaded"),
            Refusal::TooLarge(max) => write!(f, "the file is larger than {max} bytes"),
            Refusal::Mismatch(mime) => write!(f, "the file's bytes are not `{mime}`"),
            Refusal::Scripted => f.write_str("the file holds HTML or script (uploadscripted)"),
            Refusal::Svg(r) => write!(f, "the SVG holds {}", r.found()),
        }
    }
}

impl std::error::Error for Refusal {}

/// Runs checks 1 to 3 on one file.
///
/// - `allowed` is the names of the types the tenant allows: `files.types`, as the tenant
///   narrowed it, with `json` added where the tenant is a credential registry (0039 A18).
///   The caller resolves that; a prohibited extension is refused whatever it holds.
/// - `size` is the whole file's length and `max_size` is `files.max_size`.
/// - `bytes` is the whole file for a type detected by a parse
///   ([`Magic::needs_whole_file`]: SVG and JSON), and otherwise at least its first
///   [`HEAD_LEN`] bytes, or all of a shorter file. A caller that streams reads the head,
///   and the rest only for those two types.
///
/// Checks 4 and 5, the block list and the edit filters, need the instance and are the
/// upload pipeline's.
pub fn inspect<'a>(
    types: &'a FileTypes,
    allowed: &[&str],
    name: &FileName,
    bytes: &[u8],
    size: u64,
    max_size: u64,
) -> Result<Inspection<'a>, Refusal> {
    // Check 1: the extension is permitted, and the size is within the limit.
    let extension = name.extension_lower();
    let file_type = types
        .by_extension(&extension)
        .filter(|t| !prohibited_extension(&extension) && allowed.contains(&t.name()))
        .ok_or_else(|| Refusal::Banned(extension.clone()))?;
    if size > max_size {
        return Err(Refusal::TooLarge(max_size));
    }
    // Check 2: the bytes are the type the extension names.
    let magic = file_type.magic;
    let whole = bytes.len() as u64 == size;
    let enough = whole || (!magic.needs_whole_file() && bytes.len() >= HEAD_LEN);
    if !enough || !magic.matches(bytes, size) {
        return Err(Refusal::Mismatch(file_type.mime.clone()));
    }
    // Check 3: nothing a browser would run.
    if magic == Magic::Svg {
        check_svg(bytes).map_err(Refusal::Svg)?;
    } else if crate::scan::scripted(bytes) {
        return Err(Refusal::Scripted);
    }
    let size = dimensions(magic, bytes);
    Ok(Inspection {
        file_type,
        width: size.map(|s| s.0),
        height: size.map(|s| s.1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: u64 = 1 << 20;

    fn png() -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend_from_slice(&[0, 0, 0, 32, 0, 0, 0, 16, 8, 6, 0, 0, 0]);
        b
    }

    fn run(name: &str, bytes: &[u8], allowed: &[&str]) -> Result<(String, Option<u32>), String> {
        let name = FileName::normalize(name).unwrap();
        inspect(
            FileTypes::embedded(),
            allowed,
            &name,
            bytes,
            bytes.len() as u64,
            MAX,
        )
        .map(|i| (i.file_type.mime.clone(), i.width))
        .map_err(|r| r.code().to_owned())
    }

    fn defaults() -> Vec<&'static str> {
        FileTypes::embedded().defaults().collect()
    }

    #[test]
    fn a_good_file_passes_with_its_type_and_size() {
        assert_eq!(
            run("Logo.PNG", &png(), &defaults()),
            Ok(("image/png".into(), Some(32)))
        );
    }

    // 0039 §5 check 1: `filetype-banned`, `file-too-large`.
    #[test]
    fn the_extension_must_be_allowed_and_the_size_within_the_limit() {
        let banned = Err("filetype-banned".to_owned());
        assert_eq!(run("Logo.png", &png(), &["jpg"]), banned);
        assert_eq!(run("Page.html", b"<html>", &defaults()), banned);
        assert_eq!(run("Run.exe", b"MZ", &["exe"]), banned);
        assert_eq!(run("Notes.txt", b"hello", &defaults()), banned);
        let name = FileName::normalize("Logo.png").unwrap();
        let r = inspect(
            FileTypes::embedded(),
            &defaults(),
            &name,
            &png(),
            MAX + 1,
            MAX,
        );
        assert_eq!(r.unwrap_err().code(), "file-too-large");
    }

    // 0039 §5 check 2: `filetype-mime-mismatch`.
    #[test]
    fn the_bytes_must_be_the_type_the_extension_names() {
        let mismatch = Err("filetype-mime-mismatch".to_owned());
        assert_eq!(run("Logo.jpg", &png(), &defaults()), mismatch);
        assert_eq!(run("Logo.svg", &png(), &defaults()), mismatch);
        // A parsed type is never judged on part of a file.
        let name = FileName::normalize("Doc.json").unwrap();
        let r = inspect(FileTypes::embedded(), &["json"], &name, b"{}", 4096, MAX);
        assert_eq!(r.unwrap_err().code(), "filetype-mime-mismatch");
    }

    // 0039 §5 check 3: `verification-error`, and the SVG codes.
    #[test]
    fn nothing_a_browser_would_run_passes() {
        let mut gif = b"GIF89a\x01\0\x01\0".to_vec();
        gif.extend_from_slice(b"<script>alert(1)</script>");
        assert_eq!(
            run("A.gif", &gif, &defaults()),
            Err("verification-error".into())
        );
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"/>"#;
        assert_eq!(
            run("A.svg", svg, &defaults()),
            Err("uploaded-script-svg".into())
        );
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><foreignObject/></svg>"#;
        assert_eq!(
            run("A.svg", svg, &defaults()),
            Err("uploaded-hostile-svg".into())
        );
    }

    // 0039 A18: `json` passes only where the tenant allows it.
    #[test]
    fn json_is_allowed_only_where_the_caller_allows_it() {
        let doc = br#"{"type": ["VerifiableCredential", "OpenBadgeCredential"]}"#;
        assert_eq!(
            run("Credential Q1234.json", doc, &defaults()),
            Err("filetype-banned".into())
        );
        let mut allowed = defaults();
        allowed.push("json");
        assert_eq!(
            run("Credential Q1234.json", doc, &allowed),
            Ok(("application/json".into(), None))
        );
        assert_eq!(
            run("Credential Q1234.json", b"{not json}", &allowed),
            Err("filetype-mime-mismatch".into())
        );
    }
}
