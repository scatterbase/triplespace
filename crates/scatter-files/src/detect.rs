//! Detecting a file's type from its bytes (0039 §5 check 2), and reading an image's size.

use serde::Deserialize;

/// How many leading bytes [`Magic::matches`] needs for a type that is recognized by its
/// signature. The two types recognized by a parse, [`Magic::Svg`] and [`Magic::Json`], need
/// the whole file.
pub const HEAD_LEN: usize = 4096;

/// The named signatures of `file-types.toml`'s `magic` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Magic {
    /// PNG.
    Png,
    /// JPEG.
    Jpeg,
    /// GIF, 87a or 89a.
    Gif,
    /// WebP in a RIFF container.
    Webp,
    /// TIFF, either byte order.
    Tiff,
    /// SVG: XML whose root element is `svg`.
    Svg,
    /// PDF.
    Pdf,
    /// DjVu.
    Djvu,
    /// An Ogg container.
    Ogg,
    /// FLAC.
    Flac,
    /// WAVE in a RIFF container.
    RiffWave,
    /// MPEG audio, with or without an ID3 tag.
    Mp3,
    /// WebM or Matroska (EBML).
    Webm,
    /// An ISO base media file.
    Mp4,
    /// STL, binary or ASCII.
    Stl,
    /// A Windows icon.
    Ico,
    /// WOFF2.
    Woff2,
    /// WOFF.
    Woff,
    /// JSON: the whole file is one JSON value in UTF-8 (0039 A18).
    Json,
}

impl Magic {
    /// Whether the type is recognized by parsing the whole file, not by a signature.
    #[must_use]
    pub fn needs_whole_file(self) -> bool {
        matches!(self, Magic::Svg | Magic::Json)
    }

    /// Whether `bytes` are of this type. `bytes` is the whole file where
    /// [`Magic::needs_whole_file`], and at least its first [`HEAD_LEN`] bytes, or all of a
    /// shorter file, otherwise. `size` is the whole file's length.
    #[must_use]
    pub fn matches(self, bytes: &[u8], size: u64) -> bool {
        let at = |offset: usize, sig: &[u8]| bytes.get(offset..offset + sig.len()) == Some(sig);
        match self {
            Magic::Png => at(0, b"\x89PNG\r\n\x1a\n"),
            Magic::Jpeg => at(0, b"\xff\xd8\xff"),
            Magic::Gif => at(0, b"GIF87a") || at(0, b"GIF89a"),
            Magic::Webp => at(0, b"RIFF") && at(8, b"WEBP"),
            Magic::Tiff => at(0, b"II*\0") || at(0, b"MM\0*"),
            Magic::Svg => crate::svg::root_is_svg(bytes),
            Magic::Pdf => at(0, b"%PDF-"),
            Magic::Djvu => at(0, b"AT&TFORM") && (at(12, b"DJVU") || at(12, b"DJVM")),
            Magic::Ogg => at(0, b"OggS"),
            Magic::Flac => at(0, b"fLaC"),
            Magic::RiffWave => at(0, b"RIFF") && at(8, b"WAVE"),
            Magic::Mp3 => {
                at(0, b"ID3") || matches!(bytes, [0xff, b, ..] if b & 0xe0 == 0xe0 && b & 0x06 != 0)
            }
            Magic::Webm => at(0, b"\x1a\x45\xdf\xa3"),
            Magic::Mp4 => at(4, b"ftyp"),
            Magic::Stl => stl(bytes, size),
            Magic::Ico => at(0, b"\0\0\x01\0") && bytes.len() >= 6 && bytes[4..6] != [0, 0],
            Magic::Woff2 => at(0, b"wOF2"),
            Magic::Woff => at(0, b"wOFF"),
            Magic::Json => {
                !bytes.starts_with(b"\xef\xbb\xbf")
                    && std::str::from_utf8(bytes).is_ok()
                    && serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_ok()
            }
        }
    }
}

/// STL has no signature. An ASCII file opens with `solid` and names a facet; a binary file
/// is an 80-byte header, a triangle count, and exactly fifty bytes for each triangle.
fn stl(bytes: &[u8], size: u64) -> bool {
    if bytes.len() >= 84 {
        let count = u64::from(u32::from_le_bytes([
            bytes[80], bytes[81], bytes[82], bytes[83],
        ]));
        if count > 0 && size == 84 + count * 50 {
            return true;
        }
    }
    let text = String::from_utf8_lossy(bytes);
    text.trim_start().starts_with("solid") && text.contains("facet")
}

/// The pixel size of a PNG, GIF, JPEG or WebP image, read from its header, or of an SVG
/// from its root element; `None` for any other type, and for a file whose header does not
/// say. `bytes` is as for [`Magic::matches`].
#[must_use]
pub fn dimensions(magic: Magic, bytes: &[u8]) -> Option<(u32, u32)> {
    let le16 = |o: usize| {
        Some(u32::from(u16::from_le_bytes([
            *bytes.get(o)?,
            *bytes.get(o + 1)?,
        ])))
    };
    let le24 = |o: usize| {
        Some(u32::from_le_bytes([
            *bytes.get(o)?,
            *bytes.get(o + 1)?,
            *bytes.get(o + 2)?,
            0,
        ]))
    };
    let be32 = |o: usize| {
        Some(u32::from_be_bytes([
            *bytes.get(o)?,
            *bytes.get(o + 1)?,
            *bytes.get(o + 2)?,
            *bytes.get(o + 3)?,
        ]))
    };
    let size = match magic {
        Magic::Png => {
            if bytes.get(12..16)? != b"IHDR" {
                return None;
            }
            (be32(16)?, be32(20)?)
        }
        Magic::Gif => (le16(6)?, le16(8)?),
        Magic::Jpeg => jpeg(bytes)?,
        Magic::Webp => match bytes.get(12..16)? {
            b"VP8X" => (le24(24)? + 1, le24(27)? + 1),
            b"VP8L" => {
                if *bytes.get(20)? != 0x2f {
                    return None;
                }
                let b = [
                    u32::from(*bytes.get(21)?),
                    u32::from(*bytes.get(22)?),
                    u32::from(*bytes.get(23)?),
                    u32::from(*bytes.get(24)?),
                ];
                (
                    ((b[1] & 0x3f) << 8 | b[0]) + 1,
                    ((b[3] & 0x0f) << 10 | b[2] << 2 | b[1] >> 6) + 1,
                )
            }
            b"VP8 " => {
                if bytes.get(23..26)? != b"\x9d\x01\x2a" {
                    return None;
                }
                (le16(26)? & 0x3fff, le16(28)? & 0x3fff)
            }
            _ => return None,
        },
        Magic::Svg => crate::svg::size(bytes)?,
        _ => return None,
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

/// Walks a JPEG's segments to its start-of-frame, which holds the height and width.
fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    loop {
        while *bytes.get(i)? == 0xff && *bytes.get(i + 1)? == 0xff {
            i += 1;
        }
        if *bytes.get(i)? != 0xff {
            return None;
        }
        let marker = *bytes.get(i + 1)?;
        match marker {
            0xd8 | 0x01 | 0xd0..=0xd7 => i += 2,
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                let h = u32::from(u16::from_be_bytes([*bytes.get(i + 5)?, *bytes.get(i + 6)?]));
                let w = u32::from(u16::from_be_bytes([*bytes.get(i + 7)?, *bytes.get(i + 8)?]));
                return Some((w, h));
            }
            0xd9 | 0xda => return None,
            _ => {
                let len = usize::from(u16::from_be_bytes([*bytes.get(i + 2)?, *bytes.get(i + 3)?]));
                if len < 2 {
                    return None;
                }
                i += 2 + len;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0]);
        b
    }

    fn jpeg_file(w: u16, h: u16) -> Vec<u8> {
        let mut b = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, b'J', b'F'];
        b.extend_from_slice(&[0xff, 0xc0, 0, 11, 8]);
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&[1, 1, 0x11, 0]);
        b
    }

    // 0039 §5 check 2: the type is detected from the bytes.
    #[test]
    fn signatures_are_recognized() {
        let cases: [(Magic, &[u8]); 12] = [
            (Magic::Gif, b"GIF89a\x10\0\x20\0"),
            (Magic::Webp, b"RIFF\0\0\0\0WEBPVP8 "),
            (Magic::RiffWave, b"RIFF\0\0\0\0WAVEfmt "),
            (Magic::Tiff, b"II*\0"),
            (Magic::Pdf, b"%PDF-1.7"),
            (Magic::Ogg, b"OggS\0"),
            (Magic::Flac, b"fLaC"),
            (Magic::Mp3, b"ID3\x04"),
            (Magic::Webm, b"\x1a\x45\xdf\xa3"),
            (Magic::Mp4, b"\0\0\0\x20ftypisom"),
            (Magic::Woff2, b"wOF2"),
            (Magic::Ico, b"\0\0\x01\0\x01\0"),
        ];
        for (magic, bytes) in cases {
            assert!(magic.matches(bytes, bytes.len() as u64), "{magic:?}");
            assert!(!Magic::Png.matches(bytes, bytes.len() as u64), "{magic:?}");
        }
        assert!(Magic::Png.matches(&png(1, 1), 29));
        assert!(!Magic::Webp.matches(b"RIFF\0\0\0\0WAVE", 12));
        assert!(Magic::Mp3.matches(&[0xff, 0xfb, 0x90, 0], 4));
        assert!(
            !Magic::Mp3.matches(&[0xff, 0xd8, 0xff], 3),
            "a JPEG is not MPEG audio"
        );
    }

    // 0039 A18: JSON is detected by a strict parse of the whole file.
    #[test]
    fn json_is_one_value_and_nothing_else() {
        let ok = |b: &[u8]| Magic::Json.matches(b, b.len() as u64);
        assert!(ok(
            br#"{"@context": ["https://www.w3.org/ns/credentials/v2"]}"#
        ));
        assert!(ok(b" [1, 2]\n"));
        assert!(!ok(b""));
        assert!(!ok(b"{} {}"));
        assert!(!ok(b"{'a': 1}"));
        assert!(!ok(b"{\"a\": 1,}"));
        assert!(!ok(b"<html>"));
        assert!(!ok(b"\xef\xbb\xbf{}"), "no byte-order mark");
        assert!(!ok(b"\"\xff\""), "UTF-8 only");
    }

    #[test]
    fn stl_is_recognized_in_both_forms() {
        let mut binary = vec![0u8; 84 + 50];
        binary[80] = 1;
        assert!(Magic::Stl.matches(&binary, 134));
        assert!(!Magic::Stl.matches(&binary, 135));
        let ascii = b"solid cube\n facet normal 0 0 0\n";
        assert!(Magic::Stl.matches(ascii, ascii.len() as u64));
        assert!(!Magic::Stl.matches(b"solid", 5));
    }

    // 0039 §2: `width` and `height` where the type has them.
    #[test]
    fn image_sizes_are_read_from_headers() {
        assert_eq!(dimensions(Magic::Png, &png(640, 480)), Some((640, 480)));
        assert_eq!(
            dimensions(Magic::Gif, b"GIF89a\x10\0\x20\0"),
            Some((16, 32))
        );
        assert_eq!(
            dimensions(Magic::Jpeg, &jpeg_file(800, 600)),
            Some((800, 600))
        );
        let mut vp8x = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        vp8x.extend_from_slice(&[0x3f, 0x01, 0, 0xef, 0, 0]);
        assert_eq!(dimensions(Magic::Webp, &vp8x), Some((320, 240)));
        let mut vp8 = b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0\0\0\0\x9d\x01\x2a".to_vec();
        vp8.extend_from_slice(&[0x40, 0x01, 0xf0, 0x00]);
        assert_eq!(dimensions(Magic::Webp, &vp8), Some((320, 240)));
        assert_eq!(dimensions(Magic::Png, b"\x89PNG"), None, "a short header");
        assert_eq!(dimensions(Magic::Pdf, b"%PDF-1.7"), None);
    }
}
