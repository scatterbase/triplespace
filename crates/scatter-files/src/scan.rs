//! The script check on every type (0039 §5 check 3): nothing a browser would run.

/// How much of a file's start is searched: what a browser sniffs a type from.
const SNIFFED: usize = 1024;

/// The markers MediaWiki's `UploadBase::detectScript` looks for.
const MARKERS: [&[u8]; 12] = [
    b"<a href", b"<body", b"<head", b"<html", b"<img", b"<pre", b"<script", b"<table", b"<title",
    b"<?php", b"<iframe", b"<object",
];

/// Whether the start of a file holds HTML or script markers, which a browser that sniffs
/// content could run whatever the file's type says. `head` is the file's first bytes; only
/// the first kilobyte is read. The text is searched as it stands and as UTF-16, in either
/// byte order. SVG is not checked here: it is XML, and [`crate::check_svg`] parses it.
#[must_use]
pub fn scripted(head: &[u8]) -> bool {
    let head = &head[..head.len().min(SNIFFED)];
    let plain = head.to_ascii_lowercase();
    // UTF-16 text in the ASCII range is the same bytes with a zero beside each.
    let narrowed: Vec<u8> = plain.iter().copied().filter(|b| *b != 0).collect();
    [&plain, &narrowed].iter().any(|text| {
        MARKERS
            .iter()
            .any(|m| text.windows(m.len()).any(|w| w == *m))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0039 §5 check 3: no HTML or script markers in the first kilobytes of any type.
    #[test]
    fn html_and_script_markers_are_found() {
        assert!(scripted(b"GIF89a<script>alert(1)</script>"));
        assert!(scripted(b"\x89PNG\r\n\x1a\n<HTML>"));
        assert!(scripted(b"%PDF-1.4 <?php echo 1;"));
        let utf16: Vec<u8> = "<script>".bytes().flat_map(|b| [b, 0]).collect();
        assert!(scripted(&utf16));
        assert!(!scripted(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        assert!(!scripted(br#"{"name": "a < b", "tags": ["pre", "table"]}"#));
    }

    #[test]
    fn only_the_first_kilobyte_is_searched() {
        let mut late = vec![b' '; SNIFFED];
        late.extend_from_slice(b"<script>");
        assert!(!scripted(&late));
    }
}
