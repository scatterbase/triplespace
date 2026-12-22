//! `cargo xtask sql`: SQL on a schema lives with the crate that owns it (22 §1.2 rule 13;
//! 0118 §4).
//!
//! A statement that names a table of `view`, `log` or `private` is written in a crate whose
//! row of the crate map carries that schema in its `sql` mark. The check reads every string
//! literal under each crate's `src/` and counts the tables it names, by schema. A file of a
//! crate that does not own the schema may hold only what [`REMAINING`] allows it: the list
//! of the sites still to move. The list only shrinks: a file that holds more than its entry
//! fails, a file with no entry fails, and so does an entry higher than what its file holds,
//! until it is lowered (`--shrink` lowers every such entry and drops the ones that reached
//! zero; it never raises one or adds one).
//!
//! `--list` prints what the crates that do not own a schema hold of it, in the list's own
//! format, and checks nothing.
//!
//! What it reads is the text of string literals, so a statement assembled from parts that
//! each avoid the schema's name is not seen. The predicates the owning crates export
//! (`home_stands!`, `held_in`) are meant to be used that way: the table they read is named
//! where they are defined.
//!
//! This is the check of 0118 §4, whole; the section is not claimed as built here because
//! the layer it closes is not finished (0118 A20).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::{crate_table, metadata};

/// The sites that remain: per file, how many table names of each schema it may still hold.
pub const REMAINING: &str = "xtask/sql-remaining.toml";

/// The schemas rule 13 covers.
pub const SCHEMAS: [&str; 3] = ["view", "log", "private"];

/// Counts by schema, in [`SCHEMAS`]' order.
type Counts = BTreeMap<String, usize>;

/// One table name found in a string literal.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    /// The schema it is qualified with.
    pub schema: &'static str,
    /// The line of the source it is on, from 1.
    pub line: usize,
}

/// The schema-qualified table names in the string literals of a Rust source text.
///
/// Comments, character literals and lifetimes are skipped; ordinary, byte and raw strings
/// are read, those that hold an SQL keyword ([`KEYWORDS`]). A name is `view.`, `log.` or `private.` not preceded by a letter, a digit, `_`
/// or `.`, and followed by a lower-case letter, `_` or a quoted identifier.
#[must_use]
pub fn names_in(source: &str) -> Vec<Found> {
    let mut out = Vec::new();
    literals(source, &mut |text, line| scan(text, line, &mut out));
    out
}

/// Calls `each` with the text of every string literal of a Rust source text and the line
/// it begins on. Comments, character literals and lifetimes are skipped; ordinary, byte
/// and raw strings are read.
pub fn literals(source: &str, each: &mut dyn FnMut(&[u8], usize)) {
    let b = source.as_bytes();
    let mut line = 1;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let mut depth = 1;
                i += 2;
                while i < b.len() && depth > 0 {
                    if b[i] == b'\n' {
                        line += 1;
                    }
                    if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'\'' => {
                // A character literal (`'x'`, `'\n'`, `'"'`) or a lifetime (`'a`).
                if b.get(i + 1) == Some(&b'\\') {
                    i += 2;
                    while i < b.len() && b[i] != b'\'' {
                        i += 1;
                    }
                    i += 1;
                } else if let Some(len) = char_literal(&b[i + 1..]) {
                    i += len + 2;
                } else {
                    i += 1;
                }
            }
            b'r' if !ident_before(b, i) && raw_start(&b[i + 1..]).is_some() => {
                let hashes = raw_start(&b[i + 1..]).unwrap_or(0);
                let start = i + 2 + hashes;
                let mut end = start;
                while end < b.len() && !(b[end] == b'"' && closes_raw(&b[end + 1..], hashes)) {
                    end += 1;
                }
                each(&b[start..end.min(b.len())], line);
                line += newlines(&b[start..end.min(b.len())]);
                i = end + 1 + hashes;
            }
            b'"' => {
                let start = i + 1;
                let mut end = start;
                while end < b.len() && b[end] != b'"' {
                    end += if b[end] == b'\\' { 2 } else { 1 };
                }
                each(&b[start..end.min(b.len())], line);
                line += newlines(&b[start..end.min(b.len())]);
                i = end + 1;
            }
            _ => i += 1,
        }
    }
}

/// The byte length of the character a literal holds, when `rest` begins one: one character
/// and then the closing quote.
fn char_literal(rest: &[u8]) -> Option<usize> {
    let first = *rest.first()?;
    let len = match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    (rest.get(len) == Some(&b'\'')).then_some(len)
}

/// Whether the byte before `i` continues an identifier, so that an `r` there is the end of
/// a name and not the start of a raw string.
fn ident_before(b: &[u8], i: usize) -> bool {
    // `br"…"` is a raw byte string: its `b` is no identifier.
    let before = match i.checked_sub(1).map(|j| b[j]) {
        Some(b'b') => i.checked_sub(2).map(|j| b[j]),
        other => other,
    };
    before.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// The number of `#` of a raw string that `rest` (what follows the `r`) opens.
fn raw_start(rest: &[u8]) -> Option<usize> {
    let hashes = rest.iter().take_while(|c| **c == b'#').count();
    (rest.get(hashes) == Some(&b'"')).then_some(hashes)
}

fn closes_raw(rest: &[u8], hashes: usize) -> bool {
    rest.len() >= hashes && rest[..hashes].iter().all(|c| *c == b'#')
}

fn newlines(text: &[u8]) -> usize {
    text.split(|c| *c == b'\n').count() - 1
}

/// Words one of which a literal holds when it is SQL: a table's name in a literal with none
/// of them is a label or a path (`b"private.inbox"` as an encryption context,
/// `special/private.html`), not a statement.
const KEYWORDS: [&str; 12] = [
    "SELECT", "FROM", "JOIN", "INSERT", "INTO", "UPDATE", "DELETE", "WHERE", "EXISTS", "TABLE",
    "TRUNCATE", "LOCK",
];

/// Whether the text holds one of [`KEYWORDS`] as a whole word.
fn is_sql(text: &[u8]) -> bool {
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    KEYWORDS.iter().any(|k| {
        let k = k.as_bytes();
        text.windows(k.len()).enumerate().any(|(i, w)| {
            w == k
                && (i == 0 || !word(text[i - 1]))
                && text.get(i + k.len()).is_none_or(|c| !word(*c))
        })
    })
}

/// The names in one literal's text, which begins on `line`.
fn scan(text: &[u8], line: usize, out: &mut Vec<Found>) {
    if !is_sql(text) {
        return;
    }
    let mut at = line;
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'\n' {
            at += 1;
        }
        let boundary = i == 0 || {
            let c = text[i - 1];
            !(c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
        };
        if boundary {
            for schema in SCHEMAS {
                let s = schema.as_bytes();
                if text[i..].starts_with(s) && text.get(i + s.len()) == Some(&b'.') {
                    let after = &text[i + s.len() + 1..];
                    let named = match after.first() {
                        Some(c) if c.is_ascii_lowercase() || *c == b'_' => true,
                        // A quoted identifier, as a string literal writes it (`\"group\"`)
                        // or as a raw string does (`"group"`).
                        Some(b'\\') => after.get(1) == Some(&b'"'),
                        Some(b'"') => true,
                        _ => false,
                    };
                    if named {
                        out.push(Found { schema, line: at });
                    }
                }
            }
        }
        i += 1;
    }
}

/// Every `.rs` file under `dir`, sorted.
pub fn sources(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            sources(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// What a file of a crate that does not own a schema holds of it.
struct Site {
    /// The file, relative to the workspace root.
    file: String,
    schema: &'static str,
    lines: Vec<usize>,
}

/// The sites of the workspace: for each crate of the crate map, the names its `src/` holds
/// of a schema its row does not mark.
fn sites(root: &Path) -> Result<Vec<Site>> {
    let table = crate_table(root)?;
    let meta = metadata(root)?;
    let mut out = Vec::new();
    for pkg in &meta.packages {
        if !meta.workspace_members.contains(&pkg.id) || pkg.is_vendored() {
            continue;
        }
        let Some(row) = table.get(pkg.name.as_str()) else {
            continue;
        };
        let Some(dir) = pkg.manifest_path.parent() else {
            continue;
        };
        let mut files = Vec::new();
        sources(&dir.join("src"), &mut files)?;
        for path in files {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            let found = names_in(&text);
            let file = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            for schema in SCHEMAS {
                if row.sql.contains(schema) {
                    continue;
                }
                let lines: Vec<usize> = found
                    .iter()
                    .filter(|f| f.schema == schema)
                    .map(|f| f.line)
                    .collect();
                if !lines.is_empty() {
                    out.push(Site {
                        file: file.clone(),
                        schema,
                        lines,
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| (&a.file, a.schema).cmp(&(&b.file, b.schema)));
    Ok(out)
}

fn read_remaining(root: &Path) -> Result<BTreeMap<String, Counts>> {
    let path = root.join(REMAINING);
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {REMAINING}"))?;
    let list: BTreeMap<String, Counts> =
        toml::from_str(&text).with_context(|| format!("parsing {REMAINING}"))?;
    for (file, counts) in &list {
        for schema in counts.keys() {
            if !SCHEMAS.contains(&schema.as_str()) {
                bail!("{REMAINING}: `{file}` names `{schema}`, which is not a schema of rule 13");
            }
        }
    }
    Ok(list)
}

const HEADER: &str = "\
# The statements that remain outside the crate that owns their schema (22 §1.2 rule 13;
# 0118 §4): per file, how many table names of `view`, `log` or `private` its string literals
# may still hold. `cargo xtask sql` fails on a file that holds more than its entry, on a file
# that is not here, and on an entry higher than what its file holds. So the list only
# shrinks: move a statement to the crate that owns the schema, then run
# `cargo xtask sql --shrink`, which lowers the entries and never raises or adds one.
";

fn render(list: &BTreeMap<String, Counts>) -> String {
    let mut out = String::from(HEADER);
    for (file, counts) in list {
        let _ = writeln!(out, "\n[\"{file}\"]");
        for schema in SCHEMAS {
            if let Some(n) = counts.get(schema) {
                let _ = writeln!(out, "{schema} = {n}");
            }
        }
    }
    out
}

/// Runs the task.
///
/// # Errors
///
/// A site the list does not allow, or an entry of the list that is higher than its file.
pub fn run(root: &Path, mut args: impl Iterator<Item = String>) -> Result<()> {
    let mode = args.next();
    let found = sites(root)?;
    let mut held: BTreeMap<String, Counts> = BTreeMap::new();
    for s in &found {
        held.entry(s.file.clone())
            .or_default()
            .insert(s.schema.to_string(), s.lines.len());
    }
    match mode.as_deref() {
        Some("--list") => {
            print!("{}", render(&held));
            return Ok(());
        }
        Some("--shrink") => {
            let mut list = read_remaining(root)?;
            for (file, counts) in &mut list {
                let now = held.get(file);
                counts.retain(|schema, n| {
                    let have = now.and_then(|c| c.get(schema)).copied().unwrap_or(0);
                    *n = (*n).min(have);
                    *n > 0
                });
            }
            list.retain(|_, counts| !counts.is_empty());
            std::fs::write(root.join(REMAINING), render(&list))
                .with_context(|| format!("writing {REMAINING}"))?;
        }
        Some(other) => bail!("unknown option `{other}`; options: --list, --shrink"),
        None => {}
    }

    let list = read_remaining(root)?;
    let mut problems = Vec::new();
    for s in &found {
        let allowed = list
            .get(&s.file)
            .and_then(|c| c.get(s.schema))
            .copied()
            .unwrap_or(0);
        let have = s.lines.len();
        let lines = s
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        if have > allowed {
            problems.push(format!(
                "{}: names {have} table(s) of `{}` (lines {lines}) and may hold {allowed}: \
                 its crate does not own the schema (22 §1.2 rule 13)",
                s.file, s.schema
            ));
        } else if have < allowed {
            problems.push(format!(
                "{REMAINING}: `{}` holds {have} of `{}`, the list says {allowed}: \
                 lower it (`cargo xtask sql --shrink`)",
                s.file, s.schema
            ));
        }
    }
    for (file, counts) in &list {
        for (schema, allowed) in counts {
            let have = held.get(file).and_then(|c| c.get(schema)).copied();
            if have.is_none() {
                problems.push(format!(
                    "{REMAINING}: `{file}` holds none of `{schema}` now, the list says \
                     {allowed}: remove it (`cargo xtask sql --shrink`)"
                ));
            }
        }
    }
    if !problems.is_empty() {
        bail!("{}", problems.join("\n"));
    }
    let total: usize = found.iter().map(|s| s.lines.len()).sum();
    println!(
        "sql: every statement on view, log and private is in a crate that owns the schema, \
         but for {total} table name(s) in {} file(s) still to move ({REMAINING})",
        held.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(source: &str) -> Vec<(&'static str, usize)> {
        names_in(source)
            .into_iter()
            .map(|f| (f.schema, f.line))
            .collect()
    }

    // 0118 §4: the check reads statements, and only statements.
    #[test]
    fn a_table_named_in_a_string_is_found_with_its_line() {
        let source =
            "fn f() {\n    q(\"SELECT 1 FROM view.page p\n        JOIN log.partition x\");\n}\n";
        assert_eq!(found(source), vec![("view", 2), ("log", 3)]);
    }

    #[test]
    fn a_quoted_table_and_a_raw_string_are_found() {
        assert_eq!(
            found(r#"let a = "FROM view.\"group\""; "#),
            vec![("view", 1)]
        );
        let raw = "let a = r#\"FROM private.\"watch\" w\"#;";
        assert_eq!(found(raw), vec![("private", 1)]);
    }

    #[test]
    fn code_comments_and_other_names_are_not() {
        // A field access, a comment, a longer name, a path in prose and a lifetime.
        let source = "// FROM view.page\n/* log.partition */\nlet n = view.page; let m = log.len();\n\
                      let s = \"FROM preview.page overview.x log.Capital the view. of\";\n\
                      let k = key.seal(b\"private.inbox\"); let p = \"special/private.html\";\n\
                      fn g<'a>(x: &'a str) -> char { '\"' }\nlet t = \"FROM ops.purge\";\n";
        assert_eq!(found(source), Vec::new());
    }

    #[test]
    fn a_name_after_a_character_literal_or_an_escaped_quote_is_found() {
        let source = "let c = '\"'; let d = '\\''; let s = \"a \\\" b FROM view.acl\";";
        assert_eq!(found(source), vec![("view", 1)]);
    }
}
