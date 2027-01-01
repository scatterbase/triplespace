//! U+0000 in what a source, a file or a batch sends. No record may hold one (01 §3.5), and
//! the log refuses a block of records over one of them, so a job looks before it writes: the
//! line, entity or page that holds one is rejected as any other it cannot take, and the rest
//! are written.

use serde::Serialize;
use serde_json::ser::{CharEscape, Formatter};

/// Why a line, an entity or a page was rejected.
pub(crate) const REASON: &str = "its text holds the null character (U+0000), which no record may";

/// Writes nothing, and notes an escaped U+0000: serde escapes the controls of every string
/// it writes, so nothing else has to be looked at.
#[derive(Default)]
struct Found(bool);

impl Formatter for &mut Found {
    fn write_char_escape<W: ?Sized + std::io::Write>(
        &mut self,
        _: &mut W,
        escape: CharEscape,
    ) -> std::io::Result<()> {
        self.0 |= matches!(escape, CharEscape::AsciiControl(0));
        Ok(())
    }
}

/// Whether any string in `v`, a map's keys included, holds U+0000. What does not serialize
/// is for its writer to refuse.
pub(crate) fn holds<T: Serialize + ?Sized>(v: &T) -> bool {
    let mut found = Found::default();
    let mut out = serde_json::Serializer::with_formatter(std::io::sink(), &mut found);
    let _ = v.serialize(&mut out);
    found.0
}

#[cfg(test)]
mod tests {
    use super::holds;

    #[test]
    fn a_null_character_is_found_wherever_it_is() {
        let holding = [
            serde_json::json!("\0"),
            serde_json::json!({"a": [1, {"b": "x\0y"}]}),
            serde_json::json!({"a\0": 0}),
        ];
        assert!(holding.iter().all(holds));
        let none = serde_json::json!({"a": ["\u{1}\u{fffd}\\u0000", 0, 0.0, null, ""], "": {}});
        assert!(!holds(&none));
        assert!(!holds(&Option::<&str>::None) && holds(&("a", Some("\0"))));
    }
}
