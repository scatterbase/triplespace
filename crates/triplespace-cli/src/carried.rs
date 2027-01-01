//! A backup's carried sections (0103 A4, A9): the `ops` tables classed `carried`
//! ([`triplespace_db::ops`]), each its binary `COPY` in the clear, and the value of every
//! sequence in `log`, which numbers revisions, log events, pages, users, minted entities and
//! surrogates per tenant. Written from the backup's own snapshot, beside the log and the
//! sealed sections, so that a restore hands out no ID a restored record already holds.
//!
//! ```text
//! {bundle}/carried/
//!   manifest.cbor        {"format": 1, "tables": [{"schema", "table", "file", "columns"}],
//!                         "sequences": [{"name", "value", "called"}],
//!                         "migrations": [{"crate", "name", "checksum"}]}
//!   ops.{table}.bin      each table's binary COPY
//! ```
//!
//! `digests` is each table file's length and SHA-256 (`[{"file", "bytes", "sha256"}]`,
//! 0103 A13), which a restore checks as it loads; a backup from before A13 lacks the key.
//!
//! `migrations` is every migration the database had applied (0103 A11), so that a restore
//! makes the schema the tables came from even for a backup without sealed sections, whose
//! manifest records the same; a backup from before A11 lacks the key.
//!
//! The sequences of `ops` and `private` are not carried: each numbers a column of a table the
//! backup holds, and a restore sets it past that column and, but for the login IDs, which
//! the log holds, to the restore's time in microseconds (0103 A25).

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use scatter_log::cbor::{self, Value};

use std::io::Write as _;

use crate::backup::{Digest, SectionFile, Stored, digests_from, digests_value};
use crate::sealed::{
    Table, applied_migrations, columns, copy_out, migrations_from, migrations_value, table_from,
    table_value,
};

/// The directory of the carried sections inside a bundle.
pub const DIR: &str = "carried";
const MANIFEST_FILE: &str = "manifest.cbor";
/// The format of `carried/manifest.cbor`.
pub const FORMAT: u64 = 1;

/// A sequence's state, as `setval` takes it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sequence {
    /// The sequence's name in `log`, `{tenant}.{kind}`.
    pub name: String,
    /// Its last value, or its start while never called.
    pub value: i64,
    /// Whether `nextval` has been called: the next value is `value + 1`, else `value`.
    pub called: bool,
}

/// What `carried/manifest.cbor` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The carried tables.
    pub tables: Vec<Table>,
    /// Every sequence in `log`.
    pub sequences: Vec<Sequence>,
    /// `(crate, migration, checksum)` of every migration the database had applied; `None`
    /// in a backup written before they were recorded here.
    pub migrations: Option<Vec<(String, String, String)>>,
    /// Each table file's length and SHA-256 (0103 A13): the carried tables are in the
    /// clear, with nothing else to say that a file is whole. `None` in a backup written
    /// before they were recorded.
    pub digests: Option<Vec<Digest>>,
}

/// Writes the carried sections of a backup into `bundle` from `client`'s snapshot.
///
/// # Errors
///
/// A database or file failure.
pub async fn write(client: &tokio_postgres::Transaction<'_>, bundle: &Path) -> Result<Manifest> {
    let dir = bundle.join(DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let mut tables = Vec::new();
    let mut digests = Vec::new();
    for table in triplespace_db::ops::carried_tables() {
        let columns = columns(client, "ops", table).await?;
        let file = format!("ops.{table}.bin");
        let mut out = SectionFile::create(&dir, file.clone())?;
        copy_out(client, "ops", table, &columns, |piece| out.write_all(piece)).await?;
        digests.push(out.finish()?);
        tables.push(Table {
            schema: "ops".into(),
            table: table.into(),
            file,
            columns,
        });
    }
    let sequences = client
        .query(
            "SELECT sequencename::text, coalesce(last_value, start_value), last_value IS NOT NULL
             FROM pg_sequences WHERE schemaname = 'log' ORDER BY sequencename",
            &[],
        )
        .await?
        .iter()
        .map(|r| Sequence {
            name: r.get(0),
            value: r.get(1),
            called: r.get(2),
        })
        .collect();
    let manifest = Manifest {
        tables,
        sequences,
        migrations: Some(applied_migrations(client).await?),
        digests: Some(digests),
    };
    std::fs::write(dir.join(MANIFEST_FILE), cbor::encode(&manifest.to_value())?)?;
    Ok(manifest)
}

impl Manifest {
    fn to_value(&self) -> Value {
        let text = |s: &str| Value::text(s);
        let mut pairs = vec![
            (text("format"), Value::Int(i128::from(FORMAT))),
            (
                text("tables"),
                Value::Array(self.tables.iter().map(table_value).collect()),
            ),
            (
                text("sequences"),
                Value::Array(
                    self.sequences
                        .iter()
                        .map(|s| {
                            Value::map(vec![
                                (text("name"), text(&s.name)),
                                (text("value"), Value::Int(i128::from(s.value))),
                                (text("called"), Value::Bool(s.called)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ];
        if let Some(m) = &self.migrations {
            pairs.push((text("migrations"), migrations_value(m)));
        }
        if let Some(d) = &self.digests {
            pairs.push((text("digests"), digests_value(d)));
        }
        Value::map(pairs)
    }

    fn from_value(v: &Value) -> Result<Self> {
        if v.get("format").and_then(Value::as_u64) != Some(FORMAT) {
            bail!("carried manifest: an unknown format");
        }
        let list = |k: &str| -> Result<&Vec<Value>> {
            match v.get(k) {
                Some(Value::Array(a)) => Ok(a),
                _ => bail!("carried manifest: `{k}`"),
            }
        };
        let tables = list("tables")?
            .iter()
            .map(table_from)
            .collect::<Result<_>>()?;
        let sequences = list("sequences")?
            .iter()
            .map(|s| {
                let Some(Value::Int(value)) = s.get("value") else {
                    bail!("carried manifest: a sequence's `value`");
                };
                Ok(Sequence {
                    name: s
                        .get("name")
                        .and_then(Value::as_text)
                        .context("carried manifest: a sequence's `name`")?
                        .to_string(),
                    value: i64::try_from(*value)
                        .context("carried manifest: a sequence's `value`")?,
                    called: matches!(s.get("called"), Some(Value::Bool(true))),
                })
            })
            .collect::<Result<_>>()?;
        let migrations = match v.get("migrations") {
            Some(Value::Array(m)) => Some(migrations_from(m)?),
            Some(_) => bail!("carried manifest: `migrations`"),
            None => None,
        };
        Ok(Self {
            tables,
            sequences,
            migrations,
            digests: digests_from(v).context("carried")?,
        })
    }
}

/// A backup's carried sections, opened for reading.
#[derive(Debug, Clone)]
pub struct Carried {
    dir: PathBuf,
    /// The manifest.
    pub manifest: Manifest,
}

impl Carried {
    /// Opens `bundle`'s carried sections.
    ///
    /// # Errors
    ///
    /// A backup without them, or files that do not read.
    pub fn open(bundle: &Path) -> Result<Self> {
        let dir = bundle.join(DIR);
        let manifest = Manifest::from_value(
            &cbor::decode(
                &std::fs::read(dir.join(MANIFEST_FILE))
                    .with_context(|| format!("{} has no carried sections", bundle.display()))?,
            )
            .context("carried manifest")?,
        )?;
        Ok(Self { dir, manifest })
    }

    /// The file of `table`, one of the manifest's: its binary `COPY`, with the digest the
    /// manifest states for it, which the reader checks once it has read the file through.
    ///
    /// # Errors
    ///
    /// A file that does not open, or one the manifest states no digest for though it states
    /// others'.
    pub(crate) fn stored(&self, table: &Table) -> Result<Stored<'_>> {
        Stored::open(&self.dir, table, self.manifest.digests.as_ref())
    }
}
