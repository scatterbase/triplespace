//! The `file-name` normalizer (0039 §1; 12 §1.2).

/// The longest file name, in UTF-8 bytes.
pub const MAX_NAME_BYTES: usize = 240;

/// MediaWiki's forbidden title characters, and the three a file name adds.
const FORBIDDEN: [char; 11] = ['#', '<', '>', '[', ']', '|', '{', '}', '/', '\\', ':'];

/// Why a file name is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameError {
    /// Nothing is left once spaces are trimmed.
    Empty,
    /// A character a file name may not contain.
    Forbidden(char),
    /// Longer than [`MAX_NAME_BYTES`].
    TooLong,
    /// No extension, or nothing before it.
    NoExtension,
}

impl std::fmt::Display for NameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NameError::Empty => f.write_str("the file name is empty"),
            NameError::Forbidden(c) => write!(f, "a file name may not contain {c:?}"),
            NameError::TooLong => write!(f, "a file name is at most {MAX_NAME_BYTES} bytes"),
            NameError::NoExtension => f.write_str("the file name has no extension"),
        }
    }
}

impl std::error::Error for NameError {}

/// A title of the File namespace, without its prefix, in canonical form.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileName {
    title: String,
    dot: usize,
}

impl FileName {
    /// Normalizes a name as `first-letter` does (underscores read as spaces, runs of spaces
    /// made one, the ends trimmed, the first letter upper-cased) and applies the file-name
    /// rules: no `/`, `\`, `:` or control character, at most [`MAX_NAME_BYTES`] bytes, and
    /// an extension. Whether the type registry allows the extension is
    /// [`crate::inspect`]'s check.
    pub fn normalize(name: &str) -> Result<Self, NameError> {
        if let Some(c) = name
            .chars()
            .find(|c| FORBIDDEN.contains(c) || (c.is_control() && *c != '\t'))
        {
            return Err(NameError::Forbidden(c));
        }
        let joined = name
            .split(|c: char| c == '_' || c.is_whitespace())
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let mut chars = joined.chars();
        let Some(first) = chars.next() else {
            return Err(NameError::Empty);
        };
        let title: String = first.to_uppercase().chain(chars).collect();
        if title.len() > MAX_NAME_BYTES {
            return Err(NameError::TooLong);
        }
        match title.rfind('.') {
            Some(dot) if dot > 0 && dot + 1 < title.len() && !title[dot + 1..].contains(' ') => {
                Ok(Self { title, dot })
            }
            _ => Err(NameError::NoExtension),
        }
    }

    /// The canonical title, without the namespace prefix.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.title
    }

    /// The extension as written, which the title keeps: `File:A.JPG` and `File:A.jpg` are
    /// different titles.
    #[must_use]
    pub fn extension(&self) -> &str {
        &self.title[self.dot + 1..]
    }

    /// The extension in lower case, as the type registry matches it.
    #[must_use]
    pub fn extension_lower(&self) -> String {
        self.extension().to_lowercase()
    }

    /// Whether `written` was already canonical. An upload whose name normalization changed
    /// is warned about (`badfilename`, 12 §3.2).
    #[must_use]
    pub fn is_as_written(&self, written: &str) -> bool {
        self.title == written
    }
}

impl std::fmt::Display for FileName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0039 §1: `file-name` is `first-letter` with MediaWiki's file-name rules.
    #[test]
    fn a_name_is_normalized_as_first_letter() {
        let n = FileName::normalize("  example__photo .jpg ").unwrap();
        assert_eq!(n.as_str(), "Example photo .jpg");
        assert!(!n.is_as_written("example photo .jpg"));
        assert!(n.is_as_written("Example photo .jpg"));
    }

    // 0039 §1: extensions are matched without regard to case and kept as written.
    #[test]
    fn the_extension_is_kept_as_written() {
        let upper = FileName::normalize("Example.JPG").unwrap();
        let lower = FileName::normalize("Example.jpg").unwrap();
        assert_ne!(upper, lower);
        assert_eq!(upper.extension(), "JPG");
        assert_eq!(upper.extension_lower(), "jpg");
        assert_eq!(
            FileName::normalize("a.tar.gz").unwrap().extension(),
            "gz",
            "the last dot decides"
        );
    }

    // 0039 §1: no `/`, `\`, `:` or control characters; at most 240 bytes.
    #[test]
    fn forbidden_characters_and_long_names_are_refused() {
        for (name, c) in [
            ("a/b.png", '/'),
            ("a\\b.png", '\\'),
            ("a:b.png", ':'),
            ("a\u{7}.png", '\u{7}'),
            ("a#b.png", '#'),
        ] {
            assert_eq!(FileName::normalize(name), Err(NameError::Forbidden(c)));
        }
        let long = format!("{}.png", "a".repeat(MAX_NAME_BYTES - 3));
        assert_eq!(FileName::normalize(&long), Err(NameError::TooLong));
        let fits = format!("{}.png", "a".repeat(MAX_NAME_BYTES - 4));
        assert!(FileName::normalize(&fits).is_ok());
    }

    #[test]
    fn a_name_needs_an_extension() {
        for name in ["Example", ".png", "Example.", "Example.p ng"] {
            assert_eq!(
                FileName::normalize(name),
                Err(NameError::NoExtension),
                "{name:?}"
            );
        }
        assert_eq!(FileName::normalize(" _ "), Err(NameError::Empty));
    }
}
