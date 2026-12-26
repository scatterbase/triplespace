//! What erasure and hiding do to every table of `view` and `private` (03 §9.9; 0126 §1).
//!
//! The declarations are data: `docs/registry/view-tables.toml` and `private-tables.toml`,
//! embedded here. [`declared`] reads them and refuses an entry that holds a part of a
//! record and does not say how an erasure and a hiding reach it; [`check`] holds them
//! against a migrated database, so that a table added with no decision about erasure
//! fails, as one added with no portability class does ([`crate::private`]).
//!
//! The tables that have no entry yet are each file's `undeclared` list (0126 A1), which
//! only shrinks.
//!
//! The outputs, what holds or sends content other than an answer built for the viewer
//! who asked, are declared the same way in `outputs.toml`, which [`outputs`] reads (0126
//! A27): each says its audience and where it is kept, and one that holds a part of a
//! record says how an erasure and a hiding reach it, with three ways a table does not
//! have. An output is not a table, so nothing holds the list against a database.
//!
//! The handlers the entries name are held against the handlers that exist by
//! `triplespace_projections::erasure::check_handlers`, which is above this crate (0126 A28).

use serde::Deserialize;
use tokio_postgres::GenericClient;

/// The registry of `view`'s tables.
pub const VIEW_TABLES_TOML: &str = include_str!("../../../docs/registry/view-tables.toml");
/// The registry of `private`'s tables.
pub const PRIVATE_TABLES_TOML: &str = include_str!("../../../docs/registry/private-tables.toml");

/// The registry of the outputs.
pub const OUTPUTS_TOML: &str = include_str!("../../../docs/registry/outputs.toml");

/// A part of a record a table can keep a copy of, or something derived from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Part {
    /// A record's content, which an erasure takes (01 §5.3).
    Content,
    /// Its comment.
    Comment,
    /// Its attestation.
    Attestation,
    /// An actor's name, which hiding takes (09 §6.3).
    Name,
}

/// How an erasure reaches a table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Erase {
    /// The handler that rewrites its rows from the log in the erasure's unit of work.
    Rederive(String),
}

/// How a deletion, a hiding or a `read` restriction reaches a table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Hide {
    /// Filtered by the viewer at every read (09 §9.3).
    ReadTime,
    /// The handler that sets a stored flag.
    Flag(String),
}

/// Who an output is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Audience {
    /// It holds only the public form: what a reader with no account is shown.
    Public,
    /// It is built through one viewer and kept under what that viewer may read.
    Viewer,
}

/// How an erasure, or a hiding, reaches an output: the two ways a table has, and three
/// more for what is no table of the instance's.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reach {
    /// The handler that rewrites it from the log in the erasure's unit of work (03 §9.10).
    Rederive(String),
    /// Filtered by the viewer at every read (09 §9.3).
    ReadTime,
    /// The handler that sets a stored flag.
    Flag(String),
    /// Dropped by tag or key through the purge queue (03 §9.6).
    Purge,
    /// Kept until a ceiling: a setting's key, or a duration.
    Expires(String),
    /// Refused from the moment the record that reaches it is applied, and deleted later
    /// (a dump, 09 §9.7; an export job's file, 03 §9.9).
    Withdrawn,
}

/// One output's entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    /// The output.
    pub name: String,
    /// Who it is for.
    pub audience: Audience,
    /// Where it is kept or sent.
    pub stored: String,
    /// The parts it can hold.
    pub holds: Vec<Part>,
    /// How an erasure reaches it; present exactly where `holds` is not empty.
    pub erase: Option<Reach>,
    /// How hiding reaches it; present exactly where `holds` is not empty.
    pub hide: Option<Reach>,
    /// What it holds and how it is reached, or why it holds nothing.
    pub why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputFile {
    #[serde(default)]
    output: Vec<Output>,
}

/// Reads an outputs file.
///
/// # Errors
///
/// [`StoreError`], for a file that does not parse or an entry that breaks 03 §9.9: one
/// that holds a part of a record and lacks `erase` or `hide`, one that holds nothing and
/// says either, one that is erased by a flag or at read time or hidden by a
/// re-derivation, a ceiling or a place that is empty, or a name used twice.
// 0126 §1 (A27)
pub fn parse_outputs(toml: &str) -> Result<Vec<Output>, StoreError> {
    let file: OutputFile = toml::from_str(toml).map_err(|e| StoreError::Parse {
        schema: "outputs",
        why: e.to_string(),
    })?;
    let mut seen = std::collections::HashSet::new();
    for output in &file.output {
        let name = || format!("output {}", output.name);
        if !seen.insert(output.name.as_str()) {
            return Err(StoreError::Twice(name()));
        }
        if output.holds.is_empty() {
            if output.erase.is_some() || output.hide.is_some() {
                return Err(StoreError::Nothing(name()));
            }
        } else if output.erase.is_none() || output.hide.is_none() {
            return Err(StoreError::Unreached(name()));
        }
        let empty = |r: &Option<Reach>| matches!(r, Some(Reach::Rederive(s) | Reach::Flag(s) | Reach::Expires(s)) if s.is_empty());
        // An erasure is no read-time filter and no flag: the content goes. A hiding
        // rewrites nothing from the log.
        if matches!(output.erase, Some(Reach::ReadTime | Reach::Flag(_)))
            || matches!(output.hide, Some(Reach::Rederive(_)))
            || empty(&output.erase)
            || empty(&output.hide)
            || output.stored.is_empty()
            || output.why.is_empty()
        {
            return Err(StoreError::Reach(name()));
        }
    }
    Ok(file.output)
}

/// The declared outputs.
///
/// # Errors
///
/// As [`parse_outputs`].
pub fn outputs() -> Result<Vec<Output>, StoreError> {
    parse_outputs(OUTPUTS_TOML)
}

/// One table's entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    /// The table, without its schema.
    pub name: String,
    /// The parts it can hold.
    pub holds: Vec<Part>,
    /// How an erasure reaches it; present exactly where `holds` is not empty.
    pub erase: Option<Erase>,
    /// How hiding reaches it; present exactly where `holds` is not empty.
    pub hide: Option<Hide>,
    /// Why it holds nothing, or a note on what it holds.
    pub why: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    undeclared: Vec<String>,
    #[serde(default)]
    table: Vec<Table>,
}

/// One schema's declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The schema.
    pub schema: &'static str,
    /// Its declared tables.
    pub tables: Vec<Table>,
    /// Its tables with no entry yet.
    pub undeclared: Vec<String>,
}

/// Why the declarations are wrong, or disagree with the live schema.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The file does not parse, or has a field this crate does not know.
    #[error("registry file of {schema}: {why}")]
    Parse {
        /// The schema.
        schema: &'static str,
        /// The parser's reason.
        why: String,
    },
    /// An entry holds a part of a record and lacks `erase` or `hide`.
    #[error("{0} holds a part of a record and does not say both `erase` and `hide`")]
    Unreached(String),
    /// An entry holds nothing and does not say why, or says how it is erased or hidden.
    #[error("{0} holds nothing: it says `why`, and neither `erase` nor `hide`")]
    Nothing(String),
    /// An output reached in a way that does not apply, or with an empty value.
    #[error(
        "{0}: `erase` is no flag and no read-time filter, `hide` no re-derivation, and no value is empty"
    )]
    Reach(String),
    /// A table named twice: by two entries, or by an entry and `undeclared`.
    #[error("{0} is named twice")]
    Twice(String),
    /// A table in the database with no entry.
    #[error("{0} does not say what erasure and hiding do to it")]
    Undeclared(String),
    /// A name in a registry file with no table.
    #[error("{0} is in the registry but does not exist")]
    Missing(String),
    /// The query failed.
    #[error("stores: {0}")]
    Sql(String),
}

/// Reads one schema's file.
///
/// # Errors
///
/// [`StoreError`], for a file that does not parse or an entry that breaks 03 §9.9.
pub fn parse(schema: &'static str, toml: &str) -> Result<Declared, StoreError> {
    let file: File = toml::from_str(toml).map_err(|e| StoreError::Parse {
        schema,
        why: e.to_string(),
    })?;
    let mut seen = std::collections::HashSet::new();
    for name in file.table.iter().map(|t| &t.name).chain(&file.undeclared) {
        if !seen.insert(name.as_str()) {
            return Err(StoreError::Twice(format!("{schema}.{name}")));
        }
    }
    for table in &file.table {
        let name = || format!("{schema}.{}", table.name);
        if table.holds.is_empty() {
            if table.why.is_none() || table.erase.is_some() || table.hide.is_some() {
                return Err(StoreError::Nothing(name()));
            }
        } else if table.erase.is_none() || table.hide.is_none() {
            return Err(StoreError::Unreached(name()));
        }
    }
    Ok(Declared {
        schema,
        tables: file.table,
        undeclared: file.undeclared,
    })
}

/// The declarations of `view` and of `private`.
///
/// # Errors
///
/// As [`parse`].
pub fn declared() -> Result<[Declared; 2], StoreError> {
    Ok([
        parse("view", VIEW_TABLES_TOML)?,
        parse("private", PRIVATE_TABLES_TOML)?,
    ])
}

/// Checks that every table of `view` and `private` in a migrated database is declared or
/// listed as not yet declared, and that every name in the registry is a table.
///
/// # Errors
///
/// [`StoreError`].
pub async fn check<C: GenericClient>(client: &C) -> Result<(), StoreError> {
    for schema in declared()? {
        check_schema(client, &schema).await?;
    }
    Ok(())
}

/// [`check`] for one schema's declarations.
///
/// # Errors
///
/// [`StoreError`].
pub async fn check_schema<C: GenericClient>(
    client: &C,
    declared: &Declared,
) -> Result<(), StoreError> {
    let rows = client
        .query(
            "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') AND NOT c.relispartition
             ORDER BY c.relname",
            &[&declared.schema],
        )
        .await
        .map_err(|e| StoreError::Sql(e.to_string()))?;
    let live: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    let known: Vec<&str> = declared
        .tables
        .iter()
        .map(|t| t.name.as_str())
        .chain(declared.undeclared.iter().map(String::as_str))
        .collect();
    for table in &live {
        if !known.contains(&table.as_str()) {
            return Err(StoreError::Undeclared(format!(
                "{}.{table}",
                declared.schema
            )));
        }
    }
    for name in known {
        if !live.iter().any(|t| t == name) {
            return Err(StoreError::Missing(format!("{}.{name}", declared.schema)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0126 §1; 03 §9.9: the registry files parse, and each entry that holds a part of a
    // record says how an erasure and a hiding reach it.
    #[test]
    fn the_registry_files_are_sound() {
        let [view, private] = declared().unwrap();
        let activity = view.tables.iter().find(|t| t.name == "activity").unwrap();
        assert!(activity.holds.contains(&Part::Comment));
        assert_eq!(activity.erase, Some(Erase::Rederive("activity".into())));
        assert_eq!(activity.hide, Some(Hide::Flag("moderation".into())));
        // 0126 §2 (A9, A10): of `private`, the indexes of bindings and of logins alone
        // hold a part of a record, their handlers are the accounts service's, and no
        // table of `private` is left undeclared.
        let holding: Vec<_> = private
            .tables
            .iter()
            .filter(|t| !t.holds.is_empty())
            .map(|t| (t.name.as_str(), t.erase.clone()))
            .collect();
        assert_eq!(
            holding,
            vec![
                ("login", Some(Erase::Rederive("logins".into()))),
                ("binding", Some(Erase::Rederive("bindings".into()))),
            ]
        );
        assert!(private.undeclared.is_empty());
    }

    // 0126 §1 (A27); 03 §9.9: the outputs' file parses, every output that holds a part of
    // a record says how an erasure and a hiding reach it, and none is left with a gap.
    #[test]
    fn the_outputs_are_declared() {
        let outputs = outputs().unwrap();
        assert_eq!(outputs.len(), 15);
        let of = |name: &str| outputs.iter().find(|o| o.name == name).unwrap();
        assert_eq!(of("dumps").erase, Some(Reach::Withdrawn));
        assert_eq!(of("dumps").hide, Some(Reach::Withdrawn));
        assert_eq!(of("export-files").audience, Audience::Viewer);
        assert_eq!(of("export-files").erase, Some(Reach::Withdrawn));
        assert_eq!(
            of("export-files").hide,
            Some(Reach::Expires("export.keep_days".into()))
        );
        assert_eq!(of("cache-l2").erase, Some(Reach::Purge));
        assert_eq!(
            of("update-stream").erase,
            Some(Reach::Rederive("updates".into()))
        );
        assert!(of("statistics").holds.is_empty());
        assert!(!OUTPUTS_TOML.contains("\ngap = "));
    }

    // 0126 §1 (A27): an output that holds a part says both `erase` and `hide`; one that
    // holds nothing says neither; an erasure is no flag and a hiding no re-derivation;
    // `gap` and any other unknown field is refused; and no name is used twice.
    #[test]
    fn an_output_says_how_it_is_reached() {
        let entry = |rest: &str| {
            format!(
                "[[output]]\nname = \"o\"\naudience = \"public\"\nstored = \"s\"\nwhy = \"w\"\n{rest}\n"
            )
        };
        let ok = "holds = [\"content\"]\nerase = \"purge\"\nhide = { expires = \"PT1H\" }";
        assert!(parse_outputs(&entry(ok)).is_ok());
        assert!(parse_outputs(&entry("holds = []")).is_ok());
        assert_eq!(
            parse_outputs(&entry("holds = [\"name\"]\nerase = \"purge\"")),
            Err(StoreError::Unreached("output o".into()))
        );
        assert_eq!(
            parse_outputs(&entry("holds = []\nhide = \"purge\"")),
            Err(StoreError::Nothing("output o".into()))
        );
        for wrong in [
            "holds = [\"content\"]\nerase = \"read-time\"\nhide = \"purge\"",
            "holds = [\"content\"]\nerase = { flag = \"h\" }\nhide = \"purge\"",
            "holds = [\"content\"]\nerase = \"purge\"\nhide = { rederive = \"h\" }",
            "holds = [\"content\"]\nerase = { expires = \"\" }\nhide = \"purge\"",
        ] {
            assert_eq!(
                parse_outputs(&entry(wrong)),
                Err(StoreError::Reach("output o".into())),
                "{wrong}"
            );
        }
        for unknown in [
            format!("{ok}\ngap = \"not yet\""),
            "holds = [\"content\"]\nerase = \"forgotten\"\nhide = \"purge\"".to_string(),
        ] {
            assert!(
                matches!(
                    parse_outputs(&entry(&unknown)),
                    Err(StoreError::Parse { .. })
                ),
                "{unknown}"
            );
        }
        let twice = format!("{}{}", entry("holds = []"), entry("holds = []"));
        assert_eq!(
            parse_outputs(&twice),
            Err(StoreError::Twice("output o".into()))
        );
    }

    // 0126 §1: an entry whose `holds` is not empty and that lacks `erase` or `hide` is a
    // check failure; one that holds nothing says why; no table is named twice; and an
    // unknown field is refused.
    #[test]
    fn an_entry_that_holds_a_part_says_how_it_is_reached() {
        let parse = |toml: &str| parse("view", toml);
        let entry = |rest: &str| format!("[[table]]\nname = \"t\"\n{rest}\n");
        assert!(
            parse(&entry(
                "holds = [\"content\"]\nerase = { rederive = \"h\" }\nhide = \"read-time\""
            ))
            .is_ok()
        );
        for lacking in [
            "holds = [\"name\"]",
            "holds = [\"name\"]\nhide = \"read-time\"",
            "holds = [\"comment\"]\nerase = { rederive = \"h\" }",
        ] {
            assert_eq!(
                parse(&entry(lacking)),
                Err(StoreError::Unreached("view.t".into())),
                "{lacking}"
            );
        }
        for nothing in [
            "holds = []",
            "holds = []\nwhy = \"x\"\nhide = \"read-time\"",
        ] {
            assert_eq!(
                parse(&entry(nothing)),
                Err(StoreError::Nothing("view.t".into())),
                "{nothing}"
            );
        }
        assert!(parse(&entry("holds = []\nwhy = \"a counter\"")).is_ok());
        let twice = format!("undeclared = [\"t\"]\n{}", entry("holds = []\nwhy = \"x\""));
        assert_eq!(parse(&twice), Err(StoreError::Twice("view.t".into())));
        for unknown in [
            "holds = [\"body\"]\nerase = { rederive = \"h\" }\nhide = \"read-time\"",
            "holds = []\nwhy = \"x\"\nread = \"public\"",
            "holds = [\"content\"]\nerase = \"purge\"\nhide = \"read-time\"",
        ] {
            assert!(
                matches!(parse(&entry(unknown)), Err(StoreError::Parse { .. })),
                "{unknown}"
            );
        }
    }
}
