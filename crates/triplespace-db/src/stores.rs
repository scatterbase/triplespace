//! What erasure and hiding do to every table of `view` and `private` (03 §9.9; 0126 §1).
//!
//! The declarations are data: `docs/registry/view-tables.toml` and `private-tables.toml`,
//! embedded here. [`declared`] reads them and refuses an entry that holds a part of a
//! record and does not say how an erasure and a hiding reach it; [`check`] holds them
//! against a migrated database, so that a table added with no decision about erasure
//! fails, as one added with no portability class does ([`crate::private`]).
//!
//! The tables that have no entry yet are each file's `undeclared` list (0126 A1), which
//! only shrinks. The outputs' file (`outputs.toml`) is drafted and not read here (0126
//! A19), and the check of a handler's name against the erasure dispatch (03 §9.10) is
//! not built.

use serde::Deserialize;
use tokio_postgres::GenericClient;

/// The registry of `view`'s tables.
pub const VIEW_TABLES_TOML: &str = include_str!("../../../docs/registry/view-tables.toml");
/// The registry of `private`'s tables.
pub const PRIVATE_TABLES_TOML: &str = include_str!("../../../docs/registry/private-tables.toml");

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
    #[error("{schema}-tables.toml: {why}")]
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
