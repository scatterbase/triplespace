//! What erasure and hiding do to every table of `view`, `private` and `ops` (03 §9.9).
//!
//! The declarations are data: `docs/registry/view-tables.toml`, `private-tables.toml` and
//! `ops-tables.toml`, embedded here. [`declared`] reads them and refuses an entry that holds a part of a
//! record and does not say how an erasure and a hiding reach it; [`check`] holds them
//! against a migrated database, so that a table added with no decision about erasure
//! fails, as one added with no portability class does ([`crate::private`]).
//!
//! Every table has an entry (0126 A39): the list of tables with none yet, which each file
//! opened with (0126 A1), is gone with its last name, and a file that names one does not
//! parse. A table nothing writes yet is declared with no owner, and holds nothing.
//!
//! The outputs, what holds or sends content other than an answer built for the viewer
//! who asked, are declared the same way in `outputs.toml`, which [`outputs`] reads (0126
//! A27): each says its audience and where it is kept, and one that holds a part of a
//! record says how an erasure and a hiding reach it, with three ways a table does not
//! have. An output is not a table, so nothing holds the list against a database.
//!
//! The handlers the entries name are held against the handlers that exist by
//! `triplespace_projections::erasure::check_handlers`, which is above this crate (0126 A28).
//!
//! implements 0126 §1 (A66)

use serde::Deserialize;
use tokio_postgres::GenericClient;

/// The registry of `view`'s tables.
pub const VIEW_TABLES_TOML: &str = include_str!("../../../docs/registry/view-tables.toml");
/// The registry of `private`'s tables.
pub const PRIVATE_TABLES_TOML: &str = include_str!("../../../docs/registry/private-tables.toml");

/// The registry of `ops`' tables (0126 A37).
pub const OPS_TABLES_TOML: &str = include_str!("../../../docs/registry/ops-tables.toml");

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
    /// A table of `ops` alone (0126 A37): the row is deleted by the work it waits for and
    /// by nothing an erasure does. A setting's key or a duration where the wait has a
    /// ceiling; otherwise what ends it.
    Expires(String),
}

/// How a deletion, a hiding or a `read` restriction reaches a table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Hide {
    /// Filtered by the viewer at every read (09 §9.3).
    ReadTime,
    /// The handler that sets a stored flag, or takes the rows while the part they are
    /// made from is hidden and writes them again once it is shown (0126 A69).
    Flag(String),
    /// A table of `ops` alone, as [`Erase::Expires`].
    Expires(String),
}

/// How the erasure of a whole tenant takes its accounts' rows from a table of `private`
/// (08 §6.6; 0111 A8).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EraseTenant {
    /// By the table's `tenant` column alone.
    Tenant,
    /// By the column that holds an account's key, whose issuer code is the tenant's, and by
    /// a `tenant` column where there is one.
    Account(String),
    /// It does not: the rows are no tenant's, and `why` says whose they are.
    Kept,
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
    /// Dropped by tag or key through the purge queue (03 §9.6), or, for what a process
    /// keeps in memory (L0), by its epoch, a notice or a version's stamp, as its entry
    /// says of each kind of entry (03 §12.2; 0126 A43).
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

/// What reaches a store: an erasure, or a hiding (a deletion, a hiding of a part, a `read`
/// restriction).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Act {
    /// An erasure (01 §5.3).
    Erase,
    /// A hiding (09 §6.3).
    Hide,
}

/// What an output may still hold of a record once an act has reached it and the work the
/// act queued has run (03 §9.11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allowance {
    /// Nothing: a part found in it is a leak.
    Nothing,
    /// What it held before, until this ceiling has passed: a setting's key, or a duration.
    Until(String),
}

impl Output {
    /// What this output may still hold of what `act` reached, once the queues the act
    /// wrote to have been consumed: an output that says `expires` for the act keeps it
    /// until its ceiling, and every other holds nothing, whichever way it is reached. The
    /// erasure battery asks this of each output it finds a marker in (03 §9.11), so the
    /// allowance is read from the registry and written in no test. It is the one piece of
    /// the battery that is not a test: the tests are `triplespace-server`'s `moderation`
    /// tests (`battery`, `hiding`).
    ///
    /// implements 0126 §3 (A80)
    #[must_use]
    pub fn may_hold_after(&self, act: Act) -> Allowance {
        let reach = match act {
            Act::Erase => &self.erase,
            Act::Hide => &self.hide,
        };
        match reach {
            Some(Reach::Expires(ceiling)) => Allowance::Until(ceiling.clone()),
            _ => Allowance::Nothing,
        }
    }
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
    /// The one module that writes it, as `crate::module` (22 §1.2 rule 13; 0129 §1), which
    /// `cargo xtask sql` holds every write to; absent for a table nothing writes yet, which
    /// therefore holds nothing, and for a table of `ops`, which names none (0126 A37).
    pub owner: Option<String>,
    /// The parts it can hold.
    pub holds: Vec<Part>,
    /// How an erasure reaches it; present exactly where `holds` is not empty.
    pub erase: Option<Erase>,
    /// How hiding reaches it; present exactly where `holds` is not empty.
    pub hide: Option<Hide>,
    /// How the erasure of a tenant takes its accounts' rows; present exactly in `private`.
    pub erase_tenant: Option<EraseTenant>,
    /// Why it holds nothing, or a note on what it holds.
    pub why: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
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
    /// A table outside `ops` that waits for its rows to expire, or an empty value.
    #[error("{0}: only a table of `ops` says `expires`, and it says until what")]
    Expires(String),
    /// A table of `view` or `private` that names no owner and holds a part of a record:
    /// nothing may write a table with no owner, so it has no row to hold one in.
    #[error("{0} names no owner, so nothing writes it: it holds nothing")]
    Unowned(String),
    /// A table of `private` that does not say how the erasure of a tenant reaches it, one
    /// that says it is kept and not why, or a table elsewhere that says either.
    #[error(
        "{0}: a table of `private` says in `erase_tenant` how the erasure of a tenant takes \
         its accounts' rows, and why where they are kept; no other table says it"
    )]
    Tenant(String),
    /// A table of `private` whose `erase_tenant` is not true of its columns.
    #[error("{table}: {why}")]
    TenantColumn {
        /// The table.
        table: String,
        /// What is wrong.
        why: String,
    },
    /// A table named by two entries.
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
    for name in file.table.iter().map(|t| &t.name) {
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
        for until in [
            match &table.erase {
                Some(Erase::Expires(u)) => Some(u),
                _ => None,
            },
            match &table.hide {
                Some(Hide::Expires(u)) => Some(u),
                _ => None,
            },
        ]
        .into_iter()
        .flatten()
        {
            if schema != "ops" || until.trim().is_empty() {
                return Err(StoreError::Expires(name()));
            }
        }
        // `cargo xtask sql` refuses a write to a table of `view` or `private` with no owner
        // (22 §1.2 rule 13), so the entry of one says what is true of a table with no row.
        if schema != "ops" && table.owner.is_none() && !table.holds.is_empty() {
            return Err(StoreError::Unowned(name()));
        }
        match &table.erase_tenant {
            Some(EraseTenant::Kept) if table.why.is_none() => {
                return Err(StoreError::Tenant(name()));
            }
            said if said.is_some() != (schema == "private") => {
                return Err(StoreError::Tenant(name()));
            }
            _ => {}
        }
    }
    Ok(Declared {
        schema,
        tables: file.table,
    })
}

/// The declarations of `view`, of `private` and of `ops`.
///
/// # Errors
///
/// As [`parse`].
pub fn declared() -> Result<[Declared; 3], StoreError> {
    Ok([
        parse("view", VIEW_TABLES_TOML)?,
        parse("private", PRIVATE_TABLES_TOML)?,
        parse("ops", OPS_TABLES_TOML)?,
    ])
}

/// The tables of `private` whose rows are an account's and not by a `tenant` column a
/// tenant's, each with the column that holds the account's key: what the erasure of a
/// tenant deletes from by the tenant's issuer code (08 §6.6; 0111 A8).
///
/// # Errors
///
/// As [`parse`].
pub fn of_accounts() -> Result<Vec<(String, String)>, StoreError> {
    Ok(parse("private", PRIVATE_TABLES_TOML)?
        .tables
        .into_iter()
        .filter_map(|t| match t.erase_tenant {
            Some(EraseTenant::Account(column)) => Some((t.name, column)),
            _ => None,
        })
        .collect())
}

/// Checks that every table of `view`, `private` and `ops` in a migrated database is declared,
/// that every name in the registry is a table, and that what a table of `private` says of a
/// tenant's erasure is true of its columns.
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
    let known: Vec<&str> = declared.tables.iter().map(|t| t.name.as_str()).collect();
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
    check_erase_tenant(client, declared).await
}

/// The columns of `private` that hold the key of the account a row is about, by the names
/// they have. A table with one says so, also where it has a `tenant` column: a later tenant
/// may have the slug, and none has the issuer code (0111 A8).
const OF_AN_ACCOUNT: [&str; 2] = ["actor_key", "holder"];

async fn check_erase_tenant<C: GenericClient>(
    client: &C,
    declared: &Declared,
) -> Result<(), StoreError> {
    let rows = client
        .query(
            "SELECT table_name::text, column_name::text, data_type = 'text'
             FROM information_schema.columns WHERE table_schema = $1",
            &[&declared.schema],
        )
        .await
        .map_err(|e| StoreError::Sql(e.to_string()))?;
    let columns: Vec<(String, String, bool)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    for table in &declared.tables {
        let has = |column: &str| {
            columns
                .iter()
                .any(|(t, c, text)| *t == table.name && c == column && *text)
        };
        let wrong = |why: String| {
            Err(StoreError::TenantColumn {
                table: format!("{}.{}", declared.schema, table.name),
                why,
            })
        };
        match &table.erase_tenant {
            Some(EraseTenant::Account(column)) if !has(column) => {
                return wrong(format!("it has no text column `{column}`"));
            }
            Some(EraseTenant::Tenant) if !has("tenant") => {
                return wrong("it has no text column `tenant`".into());
            }
            Some(said @ (EraseTenant::Tenant | EraseTenant::Kept)) => {
                if let Some(column) = OF_AN_ACCOUNT.iter().find(|c| has(c)) {
                    let said = if *said == EraseTenant::Kept {
                        "kept"
                    } else {
                        "tenant"
                    };
                    return wrong(format!(
                        "it is `{said}`, and `{column}` holds an account's key"
                    ));
                }
            }
            _ => {}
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
        let [view, private, ops] = declared().unwrap();
        let activity = view.tables.iter().find(|t| t.name == "activity").unwrap();
        assert!(activity.holds.contains(&Part::Comment));
        assert_eq!(activity.erase, Some(Erase::Rederive("activity".into())));
        assert_eq!(activity.hide, Some(Hide::Flag("moderation".into())));
        // 0126 §2 (A9, A10): of `private`, the indexes of bindings and of logins alone
        // hold a part of a record, and their handlers are the accounts service's.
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
        // 0126 §1 (A39): every table of `view` is declared, the one nothing writes yet
        // with no owner and no part of a record; a table of `view` or `private` that
        // names no owner holds nothing.
        let match_key = view.tables.iter().find(|t| t.name == "match_key").unwrap();
        assert!(match_key.owner.is_none() && match_key.holds.is_empty());
        for schema in [&view, &private] {
            assert!(
                schema
                    .tables
                    .iter()
                    .all(|t| t.owner.is_some() || t.holds.is_empty())
            );
        }
        // 0126 §1 (A29, A37), §2 (A57): every table of `ops` is declared; seven can hold a
        // part of a record. A hiding waits for their rows to go, and so does an erasure
        // but in the queue whose rows it takes itself.
        let holding: Vec<_> = ops
            .tables
            .iter()
            .filter(|t| !t.holds.is_empty())
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(
            holding,
            [
                "job_queue",
                "repo_cursor",
                "composition_failure",
                "purge",
                "blob_delete",
                "upload_stash",
                "projection_work"
            ]
        );
        assert!(ops.tables.iter().all(|t| match (&t.erase, &t.hide) {
            (None, None) => t.holds.is_empty(),
            (Some(Erase::Expires(_)), Some(Hide::Expires(_))) => true,
            (Some(Erase::Rederive(handler)), Some(Hide::Expires(_))) =>
                t.name == "projection_work" && handler == "reports",
            _ => false,
        }));
        assert!(ops.tables.iter().all(|t| t.owner.is_none()));
        // Only a table of `ops` waits for its rows to expire, and it says until what.
        let entry = |until: &str| {
            format!(
                "[[table]]\nname = \"q\"\nholds = [\"content\"]\n\
                 erase = {{ expires = \"{until}\" }}\nhide = \"read-time\"\n"
            )
        };
        assert!(parse("ops", &entry("PT5M")).is_ok());
        assert_eq!(
            parse("view", &entry("PT5M")),
            Err(StoreError::Expires("view.q".into()))
        );
        assert_eq!(
            parse("ops", &entry(" ")),
            Err(StoreError::Expires("ops.q".into()))
        );
    }

    // 08 §6.6; 0111 §10 (A8): every table of `private` says how the erasure of a tenant takes
    // its accounts' rows, and no other table does.
    #[test]
    fn a_private_table_says_how_a_tenants_erasure_reaches_it() {
        let [view, private, ops] = declared().unwrap();
        assert!(private.tables.iter().all(|t| t.erase_tenant.is_some()));
        assert!(
            [view, ops]
                .iter()
                .all(|s| s.tables.iter().all(|t| t.erase_tenant.is_none()))
        );
        let kept: Vec<_> = private
            .tables
            .iter()
            .filter(|t| t.erase_tenant == Some(EraseTenant::Kept))
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(kept, ["login", "name_tombstone"]);

        let entry =
            |rest: &str| format!("[[table]]\nname = \"t\"\nholds = []\nwhy = \"x\"\n{rest}");
        let silent = Err(StoreError::Tenant("private.t".into()));
        assert_eq!(parse("private", &entry("")), silent);
        for said in ["\"tenant\"", "{ account = \"actor_key\" }", "\"kept\""] {
            let toml = entry(&format!("erase_tenant = {said}"));
            assert!(parse("private", &toml).is_ok(), "{said}");
            assert_eq!(
                parse("view", &toml),
                Err(StoreError::Tenant("view.t".into()))
            );
        }
    }

    // 0129 §1 (A6); 22 §1.2 rule 13: a table's erasure and hiding handler is its owner's
    // module, but for eight tables whose handler is the module that does one act for
    // several owners and writes each table through its owner's functions: `moderation`,
    // which sets the stored flag of a hiding, and `entities`, whose composition an
    // erasure runs. A ninth is a decision, not an entry: this list is the whole of it.
    #[test]
    fn a_handler_is_the_owners_module_but_for_eight() {
        let [view, private, _] = declared().unwrap();
        let mut elsewhere = Vec::new();
        let mut own = 0;
        for schema in [&view, &private] {
            for table in &schema.tables {
                let named = [
                    match &table.erase {
                        Some(Erase::Rederive(h)) => Some(("erase", h)),
                        _ => None,
                    },
                    match &table.hide {
                        Some(Hide::Flag(h)) => Some(("hide", h)),
                        _ => None,
                    },
                ];
                for (act, handler) in named.into_iter().flatten() {
                    // An entry that names a handler holds a part, so it names an owner.
                    let owner = table.owner.as_deref().unwrap();
                    let module = owner.rsplit("::").next().unwrap();
                    if handler == module {
                        own += 1;
                    } else {
                        elsewhere.push((
                            format!("{}.{}", schema.schema, table.name),
                            owner.to_string(),
                            act,
                            handler.clone(),
                        ));
                    }
                }
            }
        }
        let p = |module: &str| format!("triplespace-projections::{module}");
        let pinned = [
            ("view.activity", p("activity"), "hide", "moderation"),
            ("view.page", p("pages"), "hide", "moderation"),
            ("view.entity", p("entities"), "hide", "moderation"),
            ("view.sitelink", p("entities"), "hide", "sitelinks"),
            ("view.entity_ref", p("refs"), "erase", "entities"),
            ("view.entity_ref_delta", p("refs"), "erase", "entities"),
            ("view.entity_ref_count", p("refs"), "erase", "entities"),
            ("view.file_version", p("files"), "hide", "moderation"),
            (
                "view.projected_statement",
                p("inverse"),
                "erase",
                "entities",
            ),
        ]
        .map(|(table, owner, act, handler)| (table.to_string(), owner, act, handler.to_string()));
        assert_eq!(elsewhere, pinned);
        // The rule is not vacuous: most handlers are their table's owner.
        assert!(own > 40, "{own}");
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

    // 0126 §3; 03 §9.11: an output that says `expires` is the only one allowed a marker
    // after the act it says it of, and until the ceiling it names; an output that holds
    // nothing, or is reached any other way, is allowed none.
    #[test]
    fn only_an_output_that_expires_may_hold_a_part_after() {
        let outputs = outputs().unwrap();
        let allowed = |act: Act| -> Vec<(String, Allowance)> {
            outputs
                .iter()
                .map(|o| (o.name.clone(), o.may_hold_after(act)))
                .filter(|(_, a)| *a != Allowance::Nothing)
                .collect()
        };
        assert_eq!(
            allowed(Act::Erase),
            vec![("web-cache".to_string(), Allowance::Until("PT1H".into()))]
        );
        assert_eq!(
            allowed(Act::Hide),
            vec![
                (
                    "export-files".to_string(),
                    Allowance::Until("export.keep_days".into())
                ),
                ("web-cache".to_string(), Allowance::Until("PT1H".into())),
            ]
        );
        // Every way but `expires` allows nothing, for either act.
        let entry = |erase: &str, hide: &str| {
            let toml = format!(
                "[[output]]\nname = \"o\"\naudience = \"public\"\nstored = \"s\"\nwhy = \"w\"\n\
                 holds = [\"content\"]\nerase = {erase}\nhide = {hide}\n"
            );
            parse_outputs(&toml).unwrap().remove(0)
        };
        for (erase, hide) in [
            ("\"purge\"", "\"purge\""),
            ("\"withdrawn\"", "\"withdrawn\""),
            ("{ rederive = \"h\" }", "{ flag = \"h\" }"),
            ("{ rederive = \"h\" }", "\"read-time\""),
        ] {
            let o = entry(erase, hide);
            assert_eq!(o.may_hold_after(Act::Erase), Allowance::Nothing, "{erase}");
            assert_eq!(o.may_hold_after(Act::Hide), Allowance::Nothing, "{hide}");
        }
        let o = entry("\"withdrawn\"", "{ expires = \"P7D\" }");
        assert_eq!(o.may_hold_after(Act::Erase), Allowance::Nothing);
        assert_eq!(o.may_hold_after(Act::Hide), Allowance::Until("P7D".into()));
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
                "owner = \"a::b\"\nholds = [\"content\"]\nerase = { rederive = \"h\" }\nhide = \"read-time\""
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
        let nothing = entry("holds = []\nwhy = \"x\"");
        let twice = format!("{nothing}{nothing}");
        assert_eq!(parse(&twice), Err(StoreError::Twice("view.t".into())));
        // 0126 §1 (A39): no file lists a table as having no entry yet, and a table of
        // `view` with no owner holds nothing, since nothing may write it.
        assert!(matches!(
            parse(&format!("undeclared = [\"u\"]\n{nothing}")),
            Err(StoreError::Parse { .. })
        ));
        let held = "holds = [\"content\"]\nerase = { rederive = \"h\" }\nhide = \"read-time\"";
        assert_eq!(
            parse(&entry(held)),
            Err(StoreError::Unowned("view.t".into()))
        );
        assert!(parse(&entry(&format!("owner = \"a::b\"\n{held}"))).is_ok());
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
