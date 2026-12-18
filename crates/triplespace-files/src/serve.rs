//! How bytes leave the media base (0039 §7; 12 §4.4): the headers every response
//! carries, whether a type is shown or downloaded, and the byte range a request asks for.
//! The routes themselves are the API crates'; this is the policy they apply.

use std::ops::Range;

use scatter_files::{FileTypes, Serve};

/// The policy every media response carries: no script, no frame, no fetch, and the
/// document in a sandbox, so that a file a check missed can do nothing (12 §4.4).
pub const CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; sandbox";

/// The policy of a site asset (12 §4.5): as [`CSP`], without the sandbox an `<img>` does
/// not need.
pub const ASSET_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";

/// What a response is served as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headers {
    /// `Content-Type`: the version's recorded type where the registry knows it, else
    /// `application/octet-stream`.
    pub content_type: String,
    /// `Content-Disposition`.
    pub disposition: String,
    /// `Content-Security-Policy`.
    pub csp: &'static str,
    /// Whether the type is a font, which a browser fetches with CORS (12 §4.5).
    pub font: bool,
}

/// A file name as a quoted `filename` parameter carries it: no quote, backslash or
/// control character.
fn quoted(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c == '"' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// The headers for a version of the recorded type `mime`, under the name the URL gave.
/// A type the registry marks `inline` is shown; every other, a type the registry does
/// not know, and an SVG original on a media base that shares the wiki's origin, is
/// downloaded. A site asset is shown whatever its type, being drawn by the site itself.
#[must_use]
pub fn headers(
    types: &FileTypes,
    mime: &str,
    name: &str,
    same_origin: bool,
    asset: bool,
) -> Headers {
    let known = types.all().iter().find(|t| t.mime == mime);
    let svg = mime == "image/svg+xml";
    let inline = asset || known.is_some_and(|t| t.serve == Serve::Inline) && !(svg && same_origin);
    let utf8: String = percent(name);
    let kind = if inline { "inline" } else { "attachment" };
    Headers {
        content_type: known
            .map_or_else(|| "application/octet-stream".to_owned(), |t| t.mime.clone()),
        disposition: format!(
            "{kind}; filename=\"{}\"; filename*=UTF-8''{utf8}",
            quoted(name)
        ),
        csp: if asset { ASSET_CSP } else { CSP },
        font: mime.starts_with("font/"),
    }
}

/// RFC 5987's percent-encoding of a file name.
fn percent(name: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// What a `Range` header asks of an object of `size` bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ranged {
    /// No range, more than one, or a unit other than bytes: the whole object.
    Whole,
    /// One satisfiable range.
    Part(Range<u64>),
    /// A range that starts at or past the end: 416.
    Unsatisfiable,
}

/// Reads a `Range` header: `bytes=a-b`, `bytes=a-` and `bytes=-n`. Several ranges are
/// answered with the whole object, which a server may always do.
#[must_use]
pub fn range(header: Option<&str>, size: u64) -> Ranged {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return Ranged::Whole;
    };
    if spec.contains(',') {
        return Ranged::Whole;
    }
    let Some((from, to)) = spec.trim().split_once('-') else {
        return Ranged::Whole;
    };
    match (from.trim().parse::<u64>(), to.trim().parse::<u64>()) {
        // The last n bytes.
        (Err(_), Ok(n)) if from.trim().is_empty() => {
            if n == 0 || size == 0 {
                Ranged::Unsatisfiable
            } else {
                Ranged::Part(size.saturating_sub(n)..size)
            }
        }
        (Ok(a), _) if a >= size => Ranged::Unsatisfiable,
        (Ok(a), Ok(b)) if b >= a => Ranged::Part(a..b.saturating_add(1).min(size)),
        (Ok(a), Err(_)) if to.trim().is_empty() => Ranged::Part(a..size),
        _ => Ranged::Whole,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0039 §7: inline types are shown, the rest downloaded, an SVG original on the
    // wiki's own origin always downloaded.
    #[test]
    fn a_type_is_shown_or_downloaded() {
        let types = FileTypes::embedded();
        let png = headers(types, "image/png", "Logo.png", true, false);
        assert_eq!(png.content_type, "image/png");
        assert!(png.disposition.starts_with("inline; filename=\"Logo.png\""));
        assert_eq!(png.csp, CSP);
        let svg = |same| headers(types, "image/svg+xml", "A.svg", same, false).disposition;
        assert!(svg(true).starts_with("attachment"));
        assert!(svg(false).starts_with("inline"));
        let font = headers(types, "font/woff2", "A.woff2", true, false);
        assert!(font.disposition.starts_with("attachment") && font.font);
        let unknown = headers(types, "text/html", "a\"b\n.html", true, false);
        assert_eq!(unknown.content_type, "application/octet-stream");
        assert!(
            unknown
                .disposition
                .starts_with("attachment; filename=\"a_b_.html\"")
        );
        assert!(
            unknown
                .disposition
                .ends_with("filename*=UTF-8''a%22b%0A.html")
        );
        // An asset is drawn by the site: shown, and without the sandbox.
        let logo = headers(types, "image/svg+xml", "Logo.svg", true, true);
        assert!(logo.disposition.starts_with("inline"));
        assert_eq!(logo.csp, ASSET_CSP);
    }

    // 0039 §7: `Range` requests are honoured.
    #[test]
    fn ranges_are_read() {
        assert_eq!(range(None, 100), Ranged::Whole);
        assert_eq!(range(Some("bytes=0-9"), 100), Ranged::Part(0..10));
        assert_eq!(range(Some("bytes=90-"), 100), Ranged::Part(90..100));
        assert_eq!(range(Some("bytes=90-500"), 100), Ranged::Part(90..100));
        assert_eq!(range(Some("bytes=-10"), 100), Ranged::Part(90..100));
        assert_eq!(range(Some("bytes=-500"), 100), Ranged::Part(0..100));
        assert_eq!(range(Some("bytes=100-"), 100), Ranged::Unsatisfiable);
        assert_eq!(range(Some("bytes=-0"), 100), Ranged::Unsatisfiable);
        assert_eq!(range(Some("bytes=0-1,5-6"), 100), Ranged::Whole);
        assert_eq!(range(Some("bytes=9-2"), 100), Ranged::Whole);
        assert_eq!(range(Some("items=0-1"), 100), Ranged::Whole);
    }
}
