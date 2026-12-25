//! `cargo xtask cache`: a response's caching headers are written by one crate (03 §10.4;
//! 0127 §1).
//!
//! `Cache-Control`, `Cache-Tag` and `Vary` are written from a `CachePolicy` by one function
//! of `triplespace-cache-control`. The check reads every string literal under each crate's
//! `src/`, outside that crate and outside a file's unit tests, and counts the ones that
//! write a caching header by hand: a literal that names `Cache-Control`, `Cache-Tag` or
//! `s-maxage`, in any case, or that begins `public,`, `private, no-cache` or
//! `private, no-store`. A file may hold only what [`REMAINING`] allows it: the list of the
//! sites still to move, which only shrinks, as `sql-remaining.toml` does for SQL. A file
//! that holds more than its entry fails, a file with no entry fails, and so does an entry
//! higher than what its file holds, until it is lowered (`--shrink`, which never raises an
//! entry or adds one).
//!
//! `--list` prints what every file holds, in the list's own format, and checks nothing.
//!
//! What it reads is the text of string literals, so a header named by a constant
//! (`header::CACHE_CONTROL`) is seen by the value written to it, not by its name.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::metadata;
use crate::sql::{literals, sources};

/// The sites that remain: per file, how many such literals it may still hold.
pub const REMAINING: &str = "xtask/cache-remaining.toml";

/// The crate that writes the headers.
const OWNER: &str = "triplespace-cache-control";

/// Whether a literal's text writes a caching header by hand.
#[must_use]
pub fn writes_caching(text: &[u8]) -> bool {
    let lower = text.to_ascii_lowercase();
    let holds = |needle: &[u8]| lower.windows(needle.len()).any(|w| w == needle);
    // A header named by a constant is seen only by its value: a directive that stands
    // alone, or one among others in any order (`max-age=60, public`).
    // `public` and `private` alone are words of many other things, and are left out.
    let alone: [&[u8]; 2] = [b"no-store", b"no-cache"];
    holds(b"cache-control")
        || holds(b"cache-tag")
        || holds(b"s-maxage")
        // A cookie's `Max-Age` is no caching header.
        || (holds(b"max-age=") && !holds(b"path=") && !holds(b"samesite"))
        || holds(b"stale-while-revalidate")
        || alone.contains(&lower.as_slice())
        || lower.starts_with(b"public,")
        || lower.starts_with(b"private,")
        || lower.starts_with(b"no-store,")
        || lower.starts_with(b"no-cache,")
}

/// The lines of the literals of a source text that write a caching header, up to the
/// file's unit tests (`#[cfg(test)]` before a `mod`), which assert headers and write none.
#[must_use]
pub fn lines_in(source: &str) -> Vec<usize> {
    let end = source.find("#[cfg(test)]\nmod ").unwrap_or(source.len());
    let mut out = Vec::new();
    literals(&source[..end], &mut |text, line| {
        if writes_caching(text) {
            out.push(line);
        }
    });
    out
}

/// What every file outside the owner holds: its path from the root, and the lines.
fn sites(root: &Path) -> Result<BTreeMap<String, Vec<usize>>> {
    let meta = metadata(root)?;
    let mut out = BTreeMap::new();
    for pkg in &meta.packages {
        if !meta.workspace_members.contains(&pkg.id) || pkg.is_vendored() || pkg.name == OWNER {
            continue;
        }
        let Some(dir) = pkg.manifest_path.parent() else {
            continue;
        };
        if !dir.starts_with(root.join("crates")) {
            continue;
        }
        let mut files = Vec::new();
        sources(&dir.join("src"), &mut files)?;
        for path in files {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            let lines = lines_in(&text);
            if !lines.is_empty() {
                let file = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(file, lines);
            }
        }
    }
    Ok(out)
}

fn read_remaining(root: &Path) -> Result<BTreeMap<String, usize>> {
    let path = root.join(REMAINING);
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {REMAINING}"))?;
    toml::from_str(&text).with_context(|| format!("parsing {REMAINING}"))
}

const HEADER: &str = "\
# The caching headers still written by hand (03 §10.4; 0127 §1): per file, how many string
# literals outside its unit tests may still name `Cache-Control`, `Cache-Tag` or `s-maxage`,
# or begin `public,`, `private, no-cache` or `private, no-store`. `cargo xtask cache` fails
# on a file that holds more than its entry, on a file that is not here, and on an entry
# higher than what its file holds. So the list only shrinks: move a response onto
# `CachePolicy`, then run `cargo xtask cache --shrink`, which lowers the entries and never
# raises or adds one.

";

fn render(list: &BTreeMap<String, usize>) -> String {
    let mut out = String::from(HEADER);
    for (file, n) in list {
        let _ = writeln!(out, "\"{file}\" = {n}");
    }
    out
}

/// Runs the task.
///
/// # Errors
///
/// A site the list does not allow, or an entry of the list that is higher than its file.
pub fn run(root: &Path, mut args: impl Iterator<Item = String>) -> Result<()> {
    let found = sites(root)?;
    let held: BTreeMap<String, usize> = found.iter().map(|(f, l)| (f.clone(), l.len())).collect();
    match args.next().as_deref() {
        Some("--list") => {
            print!("{}", render(&held));
            return Ok(());
        }
        Some("--shrink") => {
            let mut list = read_remaining(root)?;
            for (file, n) in &mut list {
                *n = (*n).min(held.get(file).copied().unwrap_or(0));
            }
            list.retain(|_, n| *n > 0);
            std::fs::write(root.join(REMAINING), render(&list))
                .with_context(|| format!("writing {REMAINING}"))?;
        }
        Some(other) => bail!("unknown option `{other}`; options: --list, --shrink"),
        None => {}
    }

    let list = read_remaining(root)?;
    let mut problems = Vec::new();
    for (file, lines) in &found {
        let allowed = list.get(file).copied().unwrap_or(0);
        let have = lines.len();
        let at = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        if have > allowed {
            problems.push(format!(
                "{file}: writes {have} caching header(s) by hand (lines {at}) and may hold \
                 {allowed}: a response's caching is a `CachePolicy` (03 §10.4)"
            ));
        } else if have < allowed {
            problems.push(format!(
                "{REMAINING}: `{file}` holds {have}, the list says {allowed}: lower it \
                 (`cargo xtask cache --shrink`)"
            ));
        }
    }
    for (file, allowed) in &list {
        if !held.contains_key(file) {
            problems.push(format!(
                "{REMAINING}: `{file}` holds none now, the list says {allowed}: remove it \
                 (`cargo xtask cache --shrink`)"
            ));
        }
    }
    if !problems.is_empty() {
        bail!("{}", problems.join("\n"));
    }
    let total: usize = held.values().sum();
    println!(
        "cache: every caching header is written by {OWNER}, but for {total} literal(s) in {} \
         file(s) still to move ({REMAINING})",
        held.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0127 §1; 03 §10.4: a literal that names a caching header or begins like its value
    // is found with its line, whatever its case; comments, other strings and a file's
    // unit tests are not.
    #[test]
    fn a_caching_header_written_by_hand_is_found() {
        let source = "fn f() {\n    h.insert(\"cache-tag\", v);\n    let c = \"public, max-age=0\";\n    // \"Cache-Control\" in a comment\n    let d = format!(\"x, s-maxage={n}\");\n    let e = \"private, no-store\";\n    let ok = (\"republic, of\", \"private\", \"a public, thing\");\n}\n#[cfg(test)]\nmod tests {\n    const C: &str = \"Cache-Control\";\n}\n";
        assert_eq!(lines_in(source), [2, 3, 5, 6]);
        assert!(writes_caching(b"Cache-Control"));
        // A header named by a constant is seen by its value alone, in any order.
        assert!(writes_caching(b"no-store"));
        assert!(writes_caching(b"max-age=60, public"));
        assert!(writes_caching(b"private, max-age=86400"));
        assert!(!writes_caching(b"sid=1; Path=/; Max-Age=0; SameSite=Lax"));
        assert!(!writes_caching(b"public"));
        assert!(!writes_caching(b"Accept, Accept-Language"));
    }
}
