//! Text as a wiki can keep it (18 §1.9): the characters no record, database column or XML
//! document holds, and what is written in their place.
//!
//! MediaWiki's reading of a request's parameters replaces the same ones, and Wikibase's of
//! the strings in its JSON. Neither NFC nor anything else is done here: a string keeps the
//! form it is written in, and a value's key is what folds it ([`crate::value`]).

use std::borrow::Cow;

/// What stands for a character that cannot be kept.
pub const REPLACEMENT: char = '\u{fffd}';

/// Whether a character is one that text cannot keep: a control character below U+0020 other
/// than tab, line feed and carriage return, U+FFFE or U+FFFF. XML 1.0 has no way to write
/// one, so no export of a wiki could carry it, and Postgres has none to store U+0000.
#[must_use]
pub fn is_unkept(c: char) -> bool {
    matches!(c, '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\u{fffe}' | '\u{ffff}')
}

/// A string with U+FFFD for each character it cannot keep.
#[must_use]
pub fn kept(s: &str) -> Cow<'_, str> {
    if s.contains(is_unkept) {
        Cow::Owned(s.replace(is_unkept, "\u{fffd}"))
    } else {
        Cow::Borrowed(s)
    }
}

/// A JSON document with U+FFFD for each such character in its strings, its keys included,
/// whether written as itself or as an escape (`\u0000`, `\b`, `\f`). An escape within a string that is
/// itself JSON (`\\u0000`) is that string's own text and stays. What is not JSON is left
/// for its parser to refuse.
#[must_use]
pub fn kept_json(json: &str) -> Cow<'_, str> {
    // Written as themselves, the controls are no JSON, and no parser takes them.
    let json = if json.contains(['\u{fffe}', '\u{ffff}']) {
        Cow::Owned(json.replace(['\u{fffe}', '\u{ffff}'], "\u{fffd}"))
    } else {
        Cow::Borrowed(json)
    };
    let mut out: Option<String> = None;
    let (mut from, mut at) = (0, 0);
    while let Some(next) = json[at..].find('\\') {
        let escape = at + next;
        let rest = &json[escape + 1..];
        // Backspace and form feed, the two of these characters with an escape of their own.
        let short = rest.starts_with(['b', 'f']);
        let digits = rest
            .strip_prefix('u')
            .and_then(|rest| rest.get(..4))
            // `from_str_radix` takes a sign too, which no escape has.
            .filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()));
        let unkept = digits
            .and_then(|d| u32::from_str_radix(d, 16).ok())
            .and_then(char::from_u32)
            .is_some_and(is_unkept);
        if short || unkept {
            let out = out.get_or_insert_default();
            out.push_str(&json[from..escape]);
            out.push_str("\\ufffd");
            from = escape + if short { 2 } else { 6 };
        }
        // Past the character escaped, so that the second of two backslashes begins nothing.
        let escaped = json[escape + 1..].chars().next().map_or(0, char::len_utf8);
        at = escape + 1 + escaped;
    }
    match out {
        Some(mut out) => {
            out.push_str(&json[from..]);
            Cow::Owned(out)
        }
        None => json,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cannot_be_kept_is_replaced() {
        for plain in [
            "",
            "a\tb\r\nc",
            "e\u{301} \u{e9} \u{7f} \u{85} \u{fffd} \u{1f600}",
        ] {
            assert!(matches!(kept(plain), Cow::Borrowed(s) if s == plain));
        }
        assert_eq!(
            kept("\0a\u{1}\u{8}\t\u{b}\u{c}\u{e}\u{1f}b\u{fffe}\u{ffff}"),
            "\u{fffd}a\u{fffd}\u{fffd}\t\u{fffd}\u{fffd}\u{fffd}\u{fffd}b\u{fffd}\u{fffd}"
        );
    }

    #[test]
    fn a_json_document_is_cleaned_where_its_strings_are() {
        for plain in [
            r#"{"a":"b\n\t\"\\","c":["\u00e9\ud83d\ude00"]}"#,
            // A string that holds JSON, or a backslash before a `u`.
            r#"{"text":"{\"a\":\"\\u0000\"}","p":"c:\\u0000"}"#,
            // Not JSON: a parser's to refuse.
            r#"{"a":"\u00"#,
            r#"{"a":"\u+000\u+01f"}"#,
            "\\",
            "\\\u{e9}",
            r#"{"a":"\u00é0"}"#,
        ] {
            assert!(
                matches!(kept_json(plain), Cow::Borrowed(s) if s == plain),
                "{plain}"
            );
        }
        assert_eq!(
            kept_json("{\"\\u0000k\":\"x\\\\\\u0000\\u001Fy\\u000a\\uFFFE\u{ffff}\"}"),
            "{\"\\ufffdk\":\"x\\\\\\ufffd\\ufffdy\\u000a\\ufffd\u{fffd}\"}"
        );
        // The two that have a short escape, beside a backslash before the letter.
        assert_eq!(
            kept_json(r#"{"a":"1\f2\b3\\f4\\\b"}"#),
            r#"{"a":"1\ufffd2\ufffd3\\f4\\\ufffd"}"#
        );
    }
}
