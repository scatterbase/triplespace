//! The second half of `cargo xtask sql`: each table of `view` and `private` has one owning
//! module (22 §1.2 rule 13; 0129 §1).
//!
//! A table's entry in `docs/registry/view-tables.toml` or `private-tables.toml` names its
//! `owner` as `crate::module` (a crate's name alone for its root). The check reads every
//! string literal under each crate's `src/` for an `INSERT INTO`, `UPDATE`, `DELETE FROM`,
//! `TRUNCATE` or `MERGE INTO` and what follows it, and for a `COPY` of a table that is
//! `FROM` somewhere (a `COPY … TO`, and a `COPY` of a query, read):
//!
//! - a table of `view` or `private`: the file must be of the table's owner, the module's
//!   own file or a file under its directory. A table with no owner named is written nowhere.
//! - a `{`, a table name assembled at run time, which the check cannot hold to an owner:
//!   it fails outside the files of [`ANY_TABLE`], the few that act on every table, each
//!   listed with its reason. A file listed there that holds no such statement fails too,
//!   so the list only shrinks.
//!
//! Like the first half, it reads the text of literals: a statement whose verb and table are
//! in different literals is not seen. A migration's `.sql` file is not read either: it is
//! the schema's own change, not a module writing a table (0129 A5).
//!
//! implements 0129 §1 (A15)

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::sql::{literals, sources};

/// The registries that name the owners, by schema.
pub const REGISTRIES: [(&str, &str); 2] = [
    ("view", "docs/registry/view-tables.toml"),
    ("private", "docs/registry/private-tables.toml"),
];

/// The files that may write a table whose name is assembled at run time, and why: they act
/// on every table, or on tables that are made at run time.
pub const ANY_TABLE: [(&str, &str); 2] = [
    (
        "crates/scatter-log-postgres/src/log.rs",
        "the log's bulk append copies into a partition's own record table, a table of `log` \
         named by the partition's ID, and into no table of `view` or `private`",
    ),
    (
        "crates/triplespace-cli/src/restore.rs",
        "the restore empties and refills every table of a dump, whichever they are",
    ),
];

/// What a statement writes.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    /// A table of `view` or `private`, as `schema.table`.
    Table(String),
    /// A name assembled at run time.
    RunTime,
}

/// One write found in a string literal.
#[derive(Debug, PartialEq, Eq)]
pub struct Write {
    /// What it writes.
    pub target: Target,
    /// The line of the source it is on, from 1.
    pub line: usize,
}

/// `COPY` is a write only where the table is copied `FROM` somewhere.
const COPY: &str = "COPY";

const VERBS: [&str; 6] = [
    "INSERT INTO",
    "UPDATE",
    "DELETE FROM",
    "TRUNCATE",
    "MERGE INTO",
    COPY,
];

/// The writes in the string literals of a Rust source text.
#[must_use]
pub fn writes_in(source: &str) -> Vec<Write> {
    let mut out = Vec::new();
    literals(source, &mut |text, line| scan(text, line, &mut out));
    out
}

fn scan(text: &[u8], line: usize, out: &mut Vec<Write>) {
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut at = line;
    for i in 0..text.len() {
        if text[i] == b'\n' {
            at += 1;
        }
        if i > 0 && word(text[i - 1]) {
            continue;
        }
        let Some(verb) = VERBS.iter().find(|v| text[i..].starts_with(v.as_bytes())) else {
            continue;
        };
        let mut rest = &text[i + verb.len()..];
        if rest.first().is_some_and(|c| word(*c)) {
            continue;
        }
        // Whitespace, a string's line continuation, and the words that may stand between
        // the verb and the table.
        loop {
            let trimmed = skip_space(rest);
            let next = [&b"ONLY"[..], b"TABLE"]
                .iter()
                .find(|w| trimmed.starts_with(w) && !trimmed.get(w.len()).is_some_and(|c| word(*c)))
                .map_or(trimmed, |w| &trimmed[w.len()..]);
            if next.len() == rest.len() {
                break;
            }
            rest = next;
        }
        if *verb == COPY && !copies_from(rest) {
            continue;
        }
        if rest.first() == Some(&b'{') {
            out.push(Write {
                target: Target::RunTime,
                line: at,
            });
            continue;
        }
        for schema in ["view", "private"] {
            let s = schema.as_bytes();
            if rest.starts_with(s) && rest.get(s.len()) == Some(&b'.') {
                let name: String = rest[s.len() + 1..]
                    .iter()
                    .skip_while(|c| matches!(**c, b'\\' | b'"'))
                    .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || **c == b'_')
                    .map(|c| char::from(*c))
                    .collect();
                if !name.is_empty() {
                    out.push(Write {
                        target: Target::Table(format!("{schema}.{name}")),
                        line: at,
                    });
                }
            }
        }
    }
}

/// Whether what follows a `COPY` is a table, then a column list or none, then `FROM`: a
/// `COPY` into the table. A `COPY (query) TO` and a `COPY table TO` write nothing.
fn copies_from(rest: &[u8]) -> bool {
    if rest.first() == Some(&b'(') {
        return false;
    }
    let name = rest
        .iter()
        .take_while(|c| !c.is_ascii_whitespace() && **c != b'(')
        .count();
    let mut after = skip_space(&rest[name..]);
    if after.first() == Some(&b'(') {
        let Some(close) = after.iter().position(|c| *c == b')') else {
            return false;
        };
        after = skip_space(&after[close + 1..]);
    }
    after.starts_with(b"FROM")
        && !after
            .get(4)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn skip_space(text: &[u8]) -> &[u8] {
    let n = text
        .iter()
        .take_while(|c| c.is_ascii_whitespace() || **c == b'\\')
        .count();
    // A `\` is skipped only as a line continuation: one before a quote opens a quoted name.
    let n = if n > 0 && text[n - 1] == b'\\' {
        n - 1
    } else {
        n
    };
    &text[n..]
}

/// The module a source file is of: `crate::module` for `crates/<crate>/src/<module>.rs` and
/// for a file under `crates/<crate>/src/<module>/`, the crate's name for its root.
#[must_use]
pub fn module_of(file: &str) -> Option<String> {
    let mut parts = file.strip_prefix("crates/")?.split('/');
    let krate = parts.next()?;
    if parts.next()? != "src" {
        return None;
    }
    let first = parts.next()?;
    let module = first.strip_suffix(".rs").unwrap_or(first);
    Some(if matches!(module, "lib" | "main") {
        krate.to_string()
    } else {
        format!("{krate}::{module}")
    })
}

/// The owner of each declared table, by `schema.table`; `None` where the entry names none.
///
/// # Errors
///
/// A registry that cannot be read or parsed.
pub fn owners(root: &Path) -> Result<BTreeMap<String, Option<String>>> {
    let mut out = BTreeMap::new();
    for (schema, path) in REGISTRIES {
        let text =
            std::fs::read_to_string(root.join(path)).with_context(|| format!("reading {path}"))?;
        let file: toml::Value = toml::from_str(&text).with_context(|| format!("parsing {path}"))?;
        let tables = file.get("table").and_then(toml::Value::as_array);
        for table in tables.into_iter().flatten() {
            let name = table
                .get("name")
                .and_then(toml::Value::as_str)
                .with_context(|| format!("{path}: an entry with no name"))?;
            let owner = table.get("owner").and_then(toml::Value::as_str);
            out.insert(format!("{schema}.{name}"), owner.map(str::to_string));
        }
    }
    Ok(out)
}

/// What breaks the rule, one line each: `files` is every source file of the workspace's
/// crates, relative to the root, with its text.
#[must_use]
pub fn problems(
    owners: &BTreeMap<String, Option<String>>,
    files: &[(String, String)],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut modules = std::collections::BTreeSet::new();
    let mut run_time = std::collections::BTreeSet::new();
    for (file, text) in files {
        let module = module_of(file);
        modules.extend(module.clone());
        for write in writes_in(text) {
            let line = write.line;
            match write.target {
                Target::RunTime => {
                    run_time.insert(file.as_str());
                    if !ANY_TABLE.iter().any(|(f, _)| f == file) {
                        out.push(format!(
                            "{file}:{line}: writes a table whose name is assembled at run time; \
                             name the table in the statement, in its owner (22 §1.2 rule 13)"
                        ));
                    }
                }
                Target::Table(table) => match owners.get(&table) {
                    Some(Some(owner)) if Some(owner) == module.as_ref() => {}
                    Some(Some(owner)) => out.push(format!(
                        "{file}:{line}: writes {table}, whose owner is {owner}: call the \
                         owner's function (22 §1.2 rule 13)"
                    )),
                    _ => out.push(format!(
                        "{file}:{line}: writes {table}, whose entry names no owner"
                    )),
                },
            }
        }
    }
    for (table, owner) in owners {
        if let Some(owner) = owner
            && !modules.contains(owner)
        {
            out.push(format!(
                "{table}: its owner, {owner}, is no module of the workspace"
            ));
        }
    }
    for (file, _) in ANY_TABLE {
        if !run_time.contains(file) {
            out.push(format!(
                "{file} is listed as writing tables named at run time and holds no such \
                 statement: remove it from `ANY_TABLE`"
            ));
        }
    }
    out
}

/// Reads the workspace's sources and the registries, and returns what breaks the rule.
///
/// # Errors
///
/// A file that cannot be read.
pub fn check(root: &Path) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    let crates = root.join("crates");
    let mut dirs: Vec<_> = std::fs::read_dir(&crates)
        .with_context(|| format!("reading {}", crates.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    dirs.sort();
    for dir in dirs {
        sources(&dir.join("src"), &mut paths)?;
    }
    let mut files = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let file = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        files.push((file, text));
    }
    Ok(problems(&owners(root)?, &files))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(source: &str) -> Vec<(Target, usize)> {
        writes_in(source)
            .into_iter()
            .map(|w| (w.target, w.line))
            .collect()
    }

    fn table(name: &str) -> Target {
        Target::Table(name.to_string())
    }

    // 0129 §1: the check reads what a statement writes, not what it reads.
    #[test]
    fn a_write_is_found_with_its_table_and_a_read_is_not() {
        let source = "q(\"INSERT INTO view.page (a) SELECT a FROM view.entity\");\n\
                      q(\"UPDATE view.\\\"group\\\" g SET x = 1\");\n\
                      q(\"WITH d AS (DELETE FROM private.inbox RETURNING 1)\n   SELECT 1 FROM view.actor\");\n\
                      q(\"TRUNCATE TABLE ONLY view.term\");";
        assert_eq!(
            targets(source),
            vec![
                (table("view.page"), 1),
                (table("view.group"), 2),
                (table("private.inbox"), 3),
                (table("view.term"), 5),
            ]
        );
    }

    #[test]
    fn an_upsert_another_schema_and_prose_are_not_writes() {
        let source = "q(\"INSERT INTO ops.purge (a) VALUES ($1) ON CONFLICT (a) DO UPDATE SET a = 1\");\n\
                      q(\"SELECT 1 FROM view.page FOR UPDATE\"); let s = \"UPDATED view.page\";";
        assert_eq!(targets(source), Vec::new());
    }

    #[test]
    fn a_name_assembled_at_run_time_is_found() {
        let source =
            "format!(\"DELETE FROM {table} WHERE tenant = $1\");\nformat!(\"TRUNCATE {}\", n);";
        assert_eq!(
            targets(source),
            vec![(Target::RunTime, 1), (Target::RunTime, 2)]
        );
    }

    // 0129 §1 (A6): a `MERGE INTO` and a `COPY … FROM` write a table; a `COPY … TO` and a
    // `COPY` of a query read.
    #[test]
    fn a_merge_and_a_copy_into_a_table_are_writes() {
        let source = "q(\"MERGE INTO view.page p USING view.entity e ON true\");\n\
                      q(\"COPY view.term (a, \\\"b\\\")\n   FROM STDIN BINARY\");\n\
                      q(\"COPY private.inbox FROM STDIN\");\n\
                      q(\"COPY view.term (a) TO STDOUT\");\n\
                      q(\"COPY (SELECT 1 FROM view.term) TO STDOUT\");\n\
                      format!(\"COPY {}.{} ({list}) FROM STDIN (FORMAT binary)\", s, t);\n\
                      format!(\"COPY {}.{} ({list}) TO STDOUT (FORMAT binary)\", s, t);\n\
                      q(\"COPY view.term FROMAGE\"); q(\"MERGE INTOX view.term\");";
        assert_eq!(
            targets(source),
            vec![
                (table("view.page"), 1),
                (table("view.term"), 2),
                (table("private.inbox"), 4),
                (Target::RunTime, 7),
            ]
        );
    }

    #[test]
    fn a_file_is_of_its_first_module() {
        assert_eq!(
            module_of("crates/a/src/pages.rs").as_deref(),
            Some("a::pages")
        );
        assert_eq!(
            module_of("crates/a/src/queries/pages.rs").as_deref(),
            Some("a::queries")
        );
        assert_eq!(module_of("crates/a/src/lib.rs").as_deref(), Some("a"));
        assert_eq!(module_of("crates/a/tests/x.rs"), None);
    }

    // 0129 §1: a write outside the owner fails, and so does a run-time name outside the list.
    #[test]
    fn a_write_outside_the_owner_and_a_run_time_name_fail() {
        let owners: BTreeMap<String, Option<String>> = [
            ("view.page".to_string(), Some("a::pages".to_string())),
            ("view.idle".to_string(), None),
        ]
        .into();
        let files = |file: &str, text: &str| {
            let mut all: Vec<(String, String)> = ANY_TABLE
                .iter()
                .map(|(f, _)| ((*f).to_string(), "q(\"TRUNCATE {}\")".to_string()))
                .collect();
            all.push(("crates/a/src/pages.rs".to_string(), String::new()));
            all.push((file.to_string(), text.to_string()));
            all
        };
        let write = "q(\"UPDATE view.page SET a = 1\");";
        assert_eq!(
            problems(&owners, &files("crates/a/src/pages/write.rs", write)),
            Vec::<String>::new()
        );
        let other = problems(&owners, &files("crates/a/src/threads.rs", write));
        assert!(
            other.len() == 1 && other[0].contains("whose owner is a::pages"),
            "{other:?}"
        );
        let idle = problems(
            &owners,
            &files("crates/a/src/threads.rs", "q(\"DELETE FROM view.idle\");"),
        );
        assert!(
            idle.len() == 1 && idle[0].contains("names no owner"),
            "{idle:?}"
        );
        let run_time = problems(
            &owners,
            &files("crates/a/src/threads.rs", "q(\"DELETE FROM {t}\");"),
        );
        assert!(
            run_time.len() == 1 && run_time[0].contains("assembled at run time"),
            "{run_time:?}"
        );
    }

    // 0129 §1: an owner that is no module of the workspace fails, and so does a file
    // listed as writing tables named at run time that holds no such statement.
    #[test]
    fn an_owner_that_is_no_module_and_a_stale_listing_fail() {
        let owners: BTreeMap<String, Option<String>> = [
            ("view.page".to_string(), Some("a::pages".to_string())),
            ("view.gone".to_string(), Some("a::gone".to_string())),
        ]
        .into();
        let listed = |text: &str| -> Vec<(String, String)> {
            ANY_TABLE
                .iter()
                .map(|(f, _)| ((*f).to_string(), text.to_string()))
                .chain([("crates/a/src/pages.rs".to_string(), String::new())])
                .collect()
        };
        let gone = problems(&owners, &listed("q(\"TRUNCATE {}\")"));
        assert_eq!(
            gone,
            ["view.gone: its owner, a::gone, is no module of the workspace"]
        );
        // A listed file that names its tables is to leave the list; one that only reads a
        // table named at run time is too.
        let owners: BTreeMap<String, Option<String>> =
            [("view.page".to_string(), Some("a::pages".to_string()))].into();
        for text in ["", "q(\"COPY {}.{} (a) TO STDOUT\")"] {
            let stale = problems(&owners, &listed(text));
            assert_eq!(stale.len(), ANY_TABLE.len(), "{stale:?}");
            for ((file, _), problem) in ANY_TABLE.iter().zip(&stale) {
                assert!(
                    problem.starts_with(file) && problem.contains("remove it from `ANY_TABLE`"),
                    "{problem}"
                );
            }
        }
        assert_eq!(
            problems(&owners, &listed("q(\"COPY {t} (a) FROM STDIN\")")),
            Vec::<String>::new()
        );
    }
}
