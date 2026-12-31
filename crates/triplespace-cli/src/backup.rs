//! What a bundle holds beside the log, checked as one (01 §8.2, §8.3; 0103 A24): that it was
//! finished, that the files it states the hash of are those it was written with, and of a
//! backup its carried and sealed sections, and the files their manifests name. A restore
//! asks this before it touches the database and `triplespace verify` asks it of a backup it
//! is given, so that a backup `verify` passes is not one a restore then refuses for what is
//! missing, cut short or changed.

use std::fs::File;
use std::io::{BufWriter, Read as _, Write};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use scatter_integrity::bundle::Bundle;
use scatter_log::Lost;
use scatter_log::cbor::Value;
use scatter_log::header::CONFIG_PARTITION;
use sha2::{Digest as _, Sha256};

use crate::carried::Carried;
use crate::loss::{Loss, configs_gone};
use crate::sealed::{Sealed, Table};

/// The length and SHA-256 of a section's file, as the section's manifest states them (0103
/// A13, A24): of a sealed file, of its bytes as they are, sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    /// The file, as its table names it.
    pub file: String,
    /// Its length in bytes.
    pub bytes: u64,
    /// Its SHA-256.
    pub sha256: [u8; 32],
}

/// The digests, as both manifests write them.
pub(crate) fn digests_value(digests: &[Digest]) -> Value {
    let text = |s: &str| Value::text(s);
    Value::Array(
        digests
            .iter()
            .map(|d| {
                Value::map(vec![
                    (text("file"), text(&d.file)),
                    (text("bytes"), Value::Int(i128::from(d.bytes))),
                    (text("sha256"), Value::Bytes(d.sha256.to_vec())),
                ])
            })
            .collect(),
    )
}

/// The digests of a `manifest`, from [`digests_value`]'s form; `None` where it states none,
/// as one from before they were recorded.
pub(crate) fn digests_from(manifest: &Value) -> Result<Option<Vec<Digest>>> {
    let list = match manifest.get("digests") {
        Some(Value::Array(list)) => list,
        Some(_) => bail!("manifest: `digests`"),
        None => return Ok(None),
    };
    list.iter()
        .map(|d| {
            let (Some(file), Some(bytes), Some(Value::Bytes(sha))) = (
                d.get("file").and_then(Value::as_text),
                d.get("bytes").and_then(Value::as_u64),
                d.get("sha256"),
            ) else {
                bail!("manifest: a digest");
            };
            Ok(Digest {
                file: file.to_string(),
                bytes,
                sha256: sha
                    .as_slice()
                    .try_into()
                    .ok()
                    .context("manifest: a digest's `sha256`")?,
            })
        })
        .collect::<Result<_>>()
        .map(Some)
}

/// A section's file as it is written, counted and hashed. It is on the disk once the
/// export's last step has forced the whole bundle there.
pub(crate) struct SectionFile {
    file: String,
    out: BufWriter<File>,
    hash: Sha256,
    bytes: u64,
}

impl SectionFile {
    /// Makes `file` in the section's directory.
    pub(crate) fn create(dir: &Path, file: String) -> Result<Self> {
        let path = dir.join(&file);
        let out = File::create(&path).with_context(|| format!("write {}", path.display()))?;
        Ok(Self {
            file,
            out: BufWriter::new(out),
            hash: Sha256::new(),
            bytes: 0,
        })
    }

    /// Writes what is left, and gives the file's digest.
    pub(crate) fn finish(mut self) -> Result<Digest> {
        self.out.flush()?;
        Ok(Digest {
            file: self.file,
            bytes: self.bytes,
            sha256: self.hash.finalize().into(),
        })
    }
}

impl Write for SectionFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.out.write(buf)?;
        self.hash.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// A section's file as it lies in a backup, with the digest its manifest states for it.
pub(crate) struct Stored<'a> {
    /// The file.
    pub(crate) file: File,
    /// The digest, where the manifest states any.
    pub(crate) digest: Option<&'a Digest>,
}

impl<'a> Stored<'a> {
    /// Opens the file of `table` in the section at `dir`.
    pub(crate) fn open(
        dir: &Path,
        table: &Table,
        digests: Option<&'a Vec<Digest>>,
    ) -> Result<Self> {
        let name = &table.file;
        let file = File::open(dir.join(name)).with_context(|| format!("the backup's {name}"))?;
        let digest = digests
            .map(|d| {
                d.iter()
                    .find(|d| d.file == *name)
                    .with_context(|| format!("the backup states no digest for {name}"))
            })
            .transpose()?;
        Ok(Self { file, digest })
    }

    /// Holds the file to the length stated for it, without reading it.
    fn long_enough(&self) -> Result<()> {
        let bytes = self.file.metadata()?.len();
        match self.digest {
            Some(d) if d.bytes != bytes => bail!(changed(d, bytes)),
            _ => Ok(()),
        }
    }

    /// The file, to be read a piece at a time and held to its digest.
    pub(crate) fn pieces(self) -> Pieces<'a> {
        Pieces {
            stored: self,
            hash: Sha256::new(),
            bytes: 0,
            last: [0; 2],
        }
    }
}

fn changed(d: &Digest, bytes: u64) -> String {
    format!(
        "`{}` is not the file the backup wrote ({bytes} bytes, where it wrote {}): it is cut \
         short or changed",
        d.file, d.bytes
    )
}

/// The last two bytes of every binary `COPY`: the count of fields that says no row follows.
const COPY_END: [u8; 2] = [0xff, 0xff];

/// A section's file read a piece at a time and held to the length and digest stated for it:
/// at the end of the file, a mismatch is an error. One for which none is stated, a carried
/// table's from before 0103 A13, is held to the end a binary `COPY` has, which one cut short
/// has too where it is cut after a row whose last column is null.
pub(crate) struct Pieces<'a> {
    stored: Stored<'a>,
    hash: Sha256,
    bytes: u64,
    last: [u8; 2],
}

impl Pieces<'_> {
    /// The next piece; `None` at the end of a file that is the one the backup wrote.
    pub(crate) fn next(&mut self) -> Result<Option<Vec<u8>>> {
        let mut piece = vec![0; 1 << 20];
        let n = self.stored.file.read(&mut piece)?;
        if n > 0 {
            piece.truncate(n);
            self.hash.update(&piece);
            self.bytes += n as u64;
            for byte in &piece[n.saturating_sub(2)..] {
                self.last = [self.last[1], *byte];
            }
            return Ok(Some(piece));
        }
        match self.stored.digest {
            Some(d)
                if d.bytes != self.bytes
                    || d.sha256 != <[u8; 32]>::from(self.hash.clone().finalize()) =>
            {
                bail!(changed(d, self.bytes))
            }
            None if self.last != COPY_END => bail!("the table's file is cut short"),
            _ => Ok(None),
        }
    }

    /// Reads the file through.
    pub(crate) fn through(mut self) -> Result<()> {
        while self.next()?.is_some() {}
        Ok(())
    }
}

/// Refuses a bundle that did not finish, and a backup that does not say what each partition
/// is registered as.
///
/// # Errors
///
/// As above, naming which.
pub(crate) fn finished(bundle: &Bundle) -> Result<()> {
    let manifest = bundle.manifest();
    if manifest.finished == Some(false) {
        bail!("it says that it is not finished: the export that wrote it stopped");
    }
    if manifest.scope != "backup" {
        return Ok(());
    }
    if manifest.sealed.is_none() {
        // `sealed` is written last, true or false (0103 A8): without it the backup
        // stopped before its carried and sealed sections were whole.
        bail!(
            "it does not say whether it has its sealed sections: the backup that wrote it did \
             not finish"
        );
    }
    if manifest.partitions.iter().any(|p| p.registry.is_none()) {
        bail!("it predates registry rows in bundles and cannot be restored by the binary");
    }
    Ok(())
}

/// Refuses a backup without the instance's own `config`, which says what the instance is.
pub(crate) fn instance(bundle: &Bundle) -> Result<()> {
    let mut partitions = bundle.manifest().partitions.iter();
    if !partitions.any(|p| p.partition == CONFIG_PARTITION) {
        bail!("the instance's own `config` partition is missing");
    }
    Ok(())
}

/// The path in a bundle of the manifest of the section `dir`, which `bundle.cbor` states the
/// hash of: the manifest states the section's files, and nothing in it says which backup it
/// is of.
pub(crate) fn manifest_of(dir: &str) -> String {
    format!("{dir}/manifest.cbor")
}

/// Refuses the bundle where the file at `path`, which it states the hash of, is not the one
/// it was written with. One from before 0103 A24 states none.
fn own(bundle: &Bundle, path: &str) -> Result<()> {
    bundle
        .file(path)
        .map_or(Ok(()), |wrong| Err(anyhow::anyhow!(wrong)))
}

/// The carried sections of the backup `bundle`, which lies at `dir`, naming only what a
/// backup writes.
pub(crate) fn carried(bundle: &Bundle, dir: &Path) -> Result<Carried> {
    own(bundle, &manifest_of(crate::carried::DIR))?;
    let carried = Carried::open(dir)?;
    known_tables(&carried.manifest.tables, &["ops"])?;
    Ok(carried)
}

/// The sealed sections of the backup `bundle`, likewise.
pub(crate) fn sealed(bundle: &Bundle, dir: &Path) -> Result<Sealed> {
    own(bundle, &manifest_of(crate::sealed::DIR))?;
    let sealed = Sealed::open(dir)?;
    known_tables(&sealed.manifest.tables, &["private", "ops"])?;
    Ok(sealed)
}

/// What is wrong with what the bundle, which lies at `dir`, holds of the files its records
/// name (12 §9): a list that is not the one it was written with, or bytes it was written with
/// that are gone. Nothing for one from before 0103 A24, which does not say what it held.
///
/// # Errors
///
/// A list that does not read.
pub(crate) fn files(bundle: &Bundle, dir: &Path) -> Result<Option<String>> {
    if let Some(wrong) = bundle.file(crate::blobs::LIST) {
        return Ok(Some(wrong));
    }
    if bundle.manifest().blobs != Some(true) || dir.join(crate::blobs::DIR).is_dir() {
        return Ok(None);
    }
    let named = crate::blobs::read_list(dir)?.unwrap_or_default();
    Ok((!named.is_empty()).then(|| {
        format!(
            "it was written with the bytes of {} file references, and `{}/` is gone",
            named.len(),
            crate::blobs::DIR
        )
    }))
}

/// Refuses a manifest that names a table outside `schemas`, the bookkeeping table, or a
/// file outside its section: the restore empties and loads what a manifest names, as the
/// database's owner, so a manifest names only what a backup writes.
fn known_tables(tables: &[Table], schemas: &[&str]) -> Result<()> {
    for t in tables {
        let plain = |s: &str| {
            !s.is_empty()
                && !s.starts_with('.')
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        };
        if !schemas.contains(&t.schema.as_str())
            || (t.schema == "ops" && t.table == "migration")
            || !plain(&t.table)
            || !plain(&t.file)
        {
            bail!(
                "the backup names {}.{} in file `{}`, which no backup writes",
                t.schema,
                t.table,
                t.file
            );
        }
    }
    Ok(())
}

/// What `verify` found of what a bundle holds beside the log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    /// What was checked of a backup, and what could not be, a phrase each.
    pub said: Vec<String>,
    /// What is missing, cut short or changed, for which a restore would refuse a backup, or
    /// say what it does without.
    pub problems: Vec<String>,
}

/// Checks what the bundle, which lies at `dir`, holds beside the log. Every file a manifest
/// names is there and as long as stated; with `read`, each is read through and held to its
/// digest. A sealed file is not opened, which takes the shares: where the backup states no
/// digests, its chunks are walked, and what that leaves unseen is said. Of the files its
/// records name, only that what it was written with is there, unless they are looked for in
/// a `store` of their own.
pub async fn check(bundle: &Bundle, dir: &Path, read: bool, store: bool) -> Checked {
    let manifest = bundle.manifest();
    let mut out = Checked::default();
    if let Err(e) = finished(bundle) {
        out.problems.push(format!("{e:#}"));
    }
    match files(bundle, dir) {
        Ok(None) => {}
        Ok(Some(_)) if store && bundle.file(crate::blobs::LIST).is_none() => {}
        Ok(Some(wrong)) => out.problems.push(wrong),
        Err(e) => out.problems.push(format!("{e:#}")),
    }
    if manifest.scope != "backup" {
        return out;
    }
    // Only the whole instance's holds the instance's own `config`, and only that one
    // carries more than its partitions.
    let whole = instance(bundle);
    let sections = [crate::carried::DIR, crate::sealed::DIR];
    if whole.is_err() && sections.iter().all(|section| !dir.join(section).exists()) {
        out.said.push(
            "one tenant's partitions alone, with no carried or sealed tables, which `triplespace \
             restore` does not take"
                .into(),
        );
        out.gone(&configs_gone([], &held(bundle)));
        return out;
    }
    let found = match whole {
        Ok(()) => Loss::of(bundle.store(), Vec::new(), &held(bundle)).await,
        Err(e) => Err(e),
    };
    match found {
        Ok(loss) => out.gone(&loss.lost),
        Err(e) => out.problems.push(format!("{e:#}")),
    }
    out.carried(bundle, dir, read);
    match manifest.sealed {
        None => {}
        Some(false) => out.said.push("sealed: none (--without-private)".into()),
        Some(true) => out.sealed(bundle, dir, read),
    }
    out
}

/// The partitions of a bundle, each with the tenant whose it is, where that is known, and
/// its name.
pub(crate) fn held(bundle: &Bundle) -> Vec<(Option<&str>, &str)> {
    let partitions = &bundle.manifest().partitions;
    partitions
        .iter()
        .map(|p| (bundle.tenant_of(p.partition), p.name.as_str()))
        .collect()
}

impl Checked {
    /// Checks the carried tables.
    fn carried(&mut self, bundle: &Bundle, dir: &Path, read: bool) {
        let carried = match carried(bundle, dir) {
            Ok(carried) => carried,
            Err(e) => return self.unread("carried tables", &e),
        };
        let tables = &carried.manifest.tables;
        let ok = self.each(tables, |t| {
            let stored = carried.stored(t)?;
            if read {
                stored.pieces().through()
            } else {
                stored.long_enough()
            }
        });
        let how = if read {
            "ok"
        } else {
            "there, not read through"
        };
        let unseen = carried.manifest.digests.is_none().then_some(
            "the backup states no digests of them, so a change, or a cut between two rows, may \
             not show",
        );
        self.say("carried tables", (ok, tables.len()), how, unseen);
    }

    /// Checks the sealed files, none of which is opened.
    fn sealed(&mut self, bundle: &Bundle, dir: &Path, read: bool) {
        let sealed = match sealed(bundle, dir) {
            Ok(sealed) => sealed,
            Err(e) => return self.unread("sealed", &e),
        };
        let tables = &sealed.manifest.tables;
        let ok = self.each(tables, |t| {
            let stored = sealed.stored(t)?;
            match (read, stored.digest) {
                (false, _) => stored.long_enough(),
                (true, Some(_)) => stored.pieces().through(),
                (true, None) => {
                    let sealed = std::io::BufReader::new(stored.file);
                    scatter_integrity::backup_key::chunks(sealed)
                        .with_context(|| format!("`{}` is cut short or changed", t.file))?;
                    Ok(())
                }
            }
        });
        let how = if read {
            "files whole, not opened"
        } else {
            "files there, not read through or opened"
        };
        let unseen = match (&sealed.manifest.digests, sealed.key_stated) {
            (None, _) => Some(
                "the backup states no digests of them, so a change, or a cut between two chunks, \
                 would not show",
            ),
            // Resealed by a release that states none.
            (Some(_), false) => {
                Some("their key states no digest, so a change of it would not show")
            }
            (Some(_), true) => None,
        };
        self.say("sealed", (ok, tables.len()), how, unseen);
    }

    /// Keeps the partitions that are gone as problems.
    fn gone(&mut self, lost: &[Lost]) {
        self.problems.extend(lost.iter().map(ToString::to_string));
    }

    /// Runs `check` on each table's file, keeping each failure as a problem; how many
    /// passed.
    fn each(&mut self, tables: &[Table], check: impl Fn(&Table) -> Result<()>) -> usize {
        let before = self.problems.len();
        for t in tables {
            if let Err(e) = check(t) {
                self.problems
                    .push(format!("{}.{}: {e:#}", t.schema, t.table));
            }
        }
        tables.len() - (self.problems.len() - before)
    }

    /// Keeps as a problem why a section was not read, none of whose files were then checked.
    fn unread(&mut self, what: &str, why: &anyhow::Error) {
        self.said.push(format!("{what}: not checked"));
        self.problems.push(format!("{what}: {why:#}"));
    }

    /// Says how many files of a section passed, and what the check could not see.
    fn say(&mut self, what: &str, (ok, of): (usize, usize), how: &str, unseen: Option<&str>) {
        let count = if ok == of {
            of.to_string()
        } else {
            format!("{ok} of {of}")
        };
        let unseen = unseen.map(|u| format!(" ({u})")).unwrap_or_default();
        self.said.push(format!("{what}: {count} {how}{unseen}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_names_only_what_a_backup_writes() {
        let table = |schema: &str, table: &str, file: &str| Table {
            schema: schema.into(),
            table: table.into(),
            file: file.into(),
            columns: Vec::new(),
        };
        known_tables(&[table("ops", "job_queue", "ops.job_queue.bin")], &["ops"]).unwrap();
        known_tables(
            &[table("private", "login", "private.login.bin")],
            &["private", "ops"],
        )
        .unwrap();
        for bad in [
            table("view", "page", "view.page.bin"),
            table("private", "login", "private.login.bin"),
            table("ops", "migration", "ops.migration.bin"),
            table("ops", "job_queue", "../job_queue.bin"),
            table("ops", "job_queue", "a/b.bin"),
        ] {
            assert!(
                known_tables(std::slice::from_ref(&bad), &["ops"]).is_err(),
                "{bad:?}"
            );
        }
    }
}
