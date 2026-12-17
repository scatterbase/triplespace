//! Upload records and the checks on uploaded bytes (0039 §2, §5; 12 §1.2–1.3, §3.1–3.2).
//!
//! - [`Upload`] is the content part of a `scatter:v0/upload` record: which bytes a file
//!   version is, by hash, and what describes them on their own. [`Upload::to_json`] is its
//!   one encoding; the write path turns that JSON into the record's canonical CBOR.
//! - [`FileName`] is a title of the File namespace under the `file-name` normalizer.
//! - [`FileTypes`] is the type registry, embedding `docs/registry/file-types.toml`, with the
//!   extensions and MIME types nothing may permit.
//! - [`inspect`] runs checks 1 to 3 of 12 §3.2 on a file's bytes: the extension is allowed,
//!   the bytes are the type the extension says, and they hold nothing a browser would run.
//!   It answers with the [`Inspection`] a record is built from, or the [`Refusal`] and its
//!   MediaWiki error code.
//!
//! Not built yet: the `scatter:v0/expunge` payload type (0039 §10), metadata extraction and
//! the thumbnailers (0039 §6). [`inspect`] reads the pixel size of PNG, GIF, JPEG, WebP and
//! SVG files only; a TIFF or an icon has no `width` or `height` in its record until a
//! decoder reads them.
//!
//! The crate is pure (22 §1.2 rule 2): it takes bytes and returns values, and reads nothing.

#![forbid(unsafe_code)]

mod detect;
mod inspect;
mod name;
mod scan;
mod svg;
mod types;
mod upload;

pub use detect::{HEAD_LEN, Magic, dimensions};
pub use inspect::{Inspection, Refusal, inspect};
pub use name::{FileName, MAX_NAME_BYTES, NameError};
pub use scan::scripted;
pub use svg::{SvgRefusal, check_svg};
pub use types::{FILE_TYPES_TOML, FileType, FileTypes, MediaType, Serve, prohibited_extension};
pub use upload::{Action, Invalid, PAYLOAD_UPLOAD, RevertTo, Upload};
