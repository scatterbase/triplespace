//! The `{vis}` segment of an L1 key (03 §9.4; 0056 §7): what the value under a key was
//! computed for, so that it is served to no one who may read less.
//!
//! - **A target's visibility set** ([`segment`]). An entry about one target (`th:`, `tp:`)
//!   is computed for its **visibility set** *V*, the groups the `read` restrictions along
//!   its enclosure chain name, and served to every reader who satisfies *V*. The segment
//!   is `-{epoch}` for the empty set on a tenant key and `-` on a shared one, and for any
//!   other set `v` and a short hash of its sorted group names with the tenant's visibility
//!   epoch. A target restricted to nobody is not kept: only those who bypass the shared
//!   layers read it (03 §9.1).
//! - **Computed for the set's reader** ([`reader`]): a principal holding `read` and reading
//!   in *V*'s groups and no other, so that what is kept is what the least of *V*'s readers
//!   sees. Every reader who satisfies *V* sees at least that, since passing more groups never
//!   hides more. An entry is kept only where that reader was refused nothing within the
//!   target (no part, author, listing or thread left out or marked); otherwise some reader
//!   satisfying *V* could see more than it holds, and each reader is answered for itself.
//!   That case is kept as [`INEXACT`], so the set's reader is not asked again before the
//!   key moves (0119 A9).
//! - **A list across many targets** ([`of_index`]), `sug:`, has no one visibility set: what
//!   it leaves out is what the reader's index hides ([`Hidden`]), so the segment is `-{epoch}`
//!   for a reader from whom nothing is hidden and otherwise `h` and a short hash of the
//!   index with the epoch; readers with one index share one entry (0119 A9).

use scatter_actors::acl::Visibility;
use scatter_actors::evaluate::Effective;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use triplespace_projections::acl_read::Hidden;

/// What an entry holds where the set's reader was refused something within the target, so
/// that each reader is answered for itself: JSON `null`.
pub const INEXACT: Value = Value::Null;

/// A short, stable hash of `text`: 16 hex digits of its SHA-256, the same on every server
/// and every Rust release. Every hashed segment of an L1 key is this hash, so that a key
/// written by one server is the key another reads (03 §12.1).
#[must_use]
pub fn short(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest[..8].iter().fold(String::new(), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The `{vis}` segment for a target whose visibility set is `v`, on a tenant key under the
/// tenant's visibility epoch (`Some`) or on a shared key (`None`); `None` for a target
/// restricted to nobody, which is not kept.
#[must_use]
pub fn segment(v: &Visibility, visibility_epoch: Option<i64>) -> Option<String> {
    if v.nobody {
        return None;
    }
    Some(match (v.is_public(), visibility_epoch) {
        (true, Some(e)) => format!("-{e}"),
        (true, None) => "-".to_string(),
        (false, e) => format!(
            "v{}",
            short(&format!(
                "{}|{}",
                v.key(),
                e.map_or(String::new(), |e| e.to_string())
            ))
        ),
    })
}

/// The reader an entry for visibility set `v` is computed for: holding `read`, and reading
/// in `*` and `v`'s groups and no other; `None` for a target restricted to nobody.
#[must_use]
pub fn reader(v: &Visibility) -> Option<Effective> {
    if v.nobody {
        return None;
    }
    let mut groups = v.groups.clone();
    groups.insert("*".to_string());
    Some(Effective {
        groups,
        permissions: std::iter::once(scatter_actors::acl::READ.to_string()).collect(),
        ..Effective::default()
    })
}

/// The `{vis}` segment of a list across many targets for a reader whose index is `hidden`,
/// under the tenant's visibility epoch.
#[must_use]
pub fn of_index(hidden: &Hidden, visibility_epoch: i64) -> String {
    if *hidden == Hidden::default() {
        format!("-{visibility_epoch}")
    } else {
        format!("h{}", short(&format!("{hidden:?}|{visibility_epoch}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(groups: &[&str]) -> Visibility {
        Visibility {
            groups: groups.iter().map(|g| (*g).to_string()).collect(),
            nobody: false,
        }
    }

    /// The segment of 03 §9.4: `-{epoch}` and `-` for the empty set, a hash of the sorted
    /// group names with the epoch for any other, none for nobody.
    #[test]
    fn a_visibility_set_names_its_segment() {
        assert_eq!(segment(&set(&[]), Some(7)).as_deref(), Some("-7"));
        assert_eq!(segment(&set(&[]), None).as_deref(), Some("-"));
        let staff = segment(&set(&["staff", "board"]), Some(7)).unwrap();
        assert!(staff.starts_with('v') && staff.len() == 17, "{staff}");
        assert_eq!(segment(&set(&["board", "staff"]), Some(7)).unwrap(), staff);
        assert_ne!(segment(&set(&["staff"]), Some(7)).unwrap(), staff);
        assert_ne!(segment(&set(&["staff", "board"]), Some(8)).unwrap(), staff);
        let nobody = Visibility {
            nobody: true,
            ..set(&[])
        };
        assert_eq!(segment(&nobody, Some(7)), None);
        assert!(reader(&nobody).is_none());
    }

    /// The set's reader satisfies the set and reads in no other group.
    #[test]
    fn the_sets_reader_reads_in_its_groups_alone() {
        let v = set(&["staff"]);
        let r = reader(&v).unwrap();
        assert!(v.satisfied_by(&r));
        assert!(r.holds(scatter_actors::acl::READ));
        assert!(!r.reads_in("sysop"));
        assert!(r.reads_in("*"));
    }

    /// Readers with one index share one segment; an empty index is the public form's.
    #[test]
    fn an_index_names_its_segment() {
        assert_eq!(of_index(&Hidden::default(), 3), "-3");
        let mut h = Hidden::default();
        h.pages.insert(17);
        let a = of_index(&h, 3);
        assert!(a.starts_with('h'));
        assert_eq!(of_index(&h.clone(), 3), a);
        assert_ne!(of_index(&h, 4), a);
    }

    /// 03 §12.1: a hashed key segment is the same on every server and Rust release, so it
    /// is SHA-256's, pinned here, and never `DefaultHasher`'s, whose algorithm Rust does not
    /// promise to keep (the `prov:` key's last segment used it).
    #[test]
    fn a_hashed_segment_is_the_same_everywhere() {
        assert_eq!(short(""), "e3b0c44298fc1c14");
        assert_eq!(short("abc"), "ba7816bf8f01cfea");
    }
}
