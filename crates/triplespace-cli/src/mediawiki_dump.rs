//! `triplespace mediawiki-dump`: a whole tenant as a MediaWiki dump that a stock MediaWiki
//! with Wikibase imports (0130), so that a wiki can leave if Triplespace fails. It reads the
//! database alone: the server need not run, or work.
//!
//! What it writes into `--out`:
//!
//! - `pages.xml`: every page and local entity that anyone may read, with full history, for
//!   `importDump.php`. What only Triplespace has is written as what MediaWiki has in its place
//!   ([`triplespace_rdf::portable`]).
//! - `restricted.xml`, with `--reader`: what that account may read and the public may not. It
//!   is a file of its own because MediaWiki cannot keep a page's restriction on reading: once
//!   imported, it is as public as the wiki.
//! - `stand-ins.tsv`: the local ID each other wiki's entity was given, and what it stands for.
//! - `LocalSettings.triplespace.php`: the namespaces the pages are in, to include in the new
//!   wiki's settings before the import.
//! - `after-import.sql`: Wikibase's ID counters, which an import leaves at 1.
//! - `manifest.json`: what was written, as what, and what was left out.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use scatter_actors::{Effective, GrantRegistry, Principal, evaluate};
use scatter_log::Lost;
use serde_json::{Value, json};
use triplespace_api_action::mediawiki_xml::Talk;
use triplespace_projections::acl_read::Hidden;
use triplespace_projections::entities::EntityProjection;
use triplespace_projections::pages::TenantNames;
use triplespace_projections::read::iso8601;
use triplespace_rdf::bundle::Reader;
use triplespace_rdf::portable::{self, Left, Options, StandIns, Written};
use triplespace_rdf::xml::{self, BuildError};

use crate::common::{connect, views_whole};
use crate::follow::tenant_registry;

/// The command's arguments.
#[derive(Debug, clap::Args)]
pub struct MediawikiDump {
    /// The Postgres URL; a read replica will do.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL", hide_env_values = true)]
    pub database: String,
    /// The tenant to write.
    #[arg(long)]
    pub tenant: String,
    /// The directory to write into, created if it is not there; files of an earlier dump in it
    /// are replaced.
    #[arg(long)]
    pub out: PathBuf,
    /// An account of the tenant, by name: what it may read and the public may not is written
    /// too, into `restricted.xml`. Without it, only what anyone may read is written.
    #[arg(long)]
    pub reader: Option<String>,
}

/// One document written.
struct Document {
    file: &'static str,
    written: Written,
    missing: Vec<String>,
}

/// Runs the command.
///
/// # Errors
///
/// An unknown tenant or account, a tenant the public may not read without `--reader`, or a
/// database or file failure; and, once everything is written, records the log has lost of
/// what a dump is written from.
#[allow(clippy::too_many_lines)]
pub async fn run(args: MediawikiDump) -> Result<()> {
    let client = connect(&args.database).await?;
    // One snapshot: the server may be writing.
    client
        .batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    views_whole(&client).await?;
    let tenant = args.tenant.as_str();
    let base = triplespace_rdf::bundle::tenant_base(&client, tenant)
        .await
        .map_err(anyhow::Error::msg)?;
    let registry = tenant_registry(&client, tenant).await?;
    let slugs: Vec<&str> = registry
        .providers()
        .iter()
        .map(|p| p.slug.as_str())
        .collect();
    let order = EntityProjection::new(&slugs, registry);
    let site = triplespace_api_action::pages::Site::load_for(&client, tenant)
        .await
        .map_err(|e| anyhow::anyhow!(e.info))?;
    let mut names = TenantNames::load(&client, tenant)
        .await
        .map_err(anyhow::Error::msg)?;
    names.site_name = Some(site.name.clone());
    let info = xml::site_info(
        &names,
        &site.lang,
        &site.name,
        &tenant.replace('-', "_"),
        &format!("{}/wiki/Main_Page", base.trim_end_matches('/')),
        concat!(
            "MediaWiki 1.43.9 (Triplespace ",
            env!("CARGO_PKG_VERSION"),
            ")"
        ),
    );
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_micros(),
    )?;
    std::fs::create_dir_all(&args.out)
        .with_context(|| format!("creating {}", args.out.display()))?;
    // An earlier dump's documents, which this one may not write again: a `restricted.xml` left
    // beside a public dump would be taken for part of it.
    for file in ["pages.xml", "restricted.xml"] {
        match std::fs::remove_file(args.out.join(file)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("replacing {file}"));
            }
            _ => {}
        }
    }

    let groups = triplespace_accounts::groups::registry(&client, tenant)
        .await
        .context("the tenant's groups")?;
    let public = || {
        evaluate(
            &Principal::anonymous(),
            &groups,
            GrantRegistry::default_registry(),
        )
    };
    // The public's document, then the named account's: each a file, its reader, and what the
    // reader before it could read.
    let mut readers: Vec<(&'static str, Effective)> = vec![("pages.xml", public())];
    if let Some(name) = &args.reader {
        let (key, _) = crate::accounts::actor_key(&client, tenant, Some(name), None).await?;
        let effective = triplespace_accounts::identity::effective_of(&client, tenant, &key)
            .await?
            .with_context(|| format!("no account `{name}` on `{tenant}`"))?;
        readers.push(("restricted.xml", effective));
    }

    let mut stand_ins = StandIns::of_tenant(&client, tenant, &base)
        .await
        .map_err(anyhow::Error::msg)?;
    let mut documents: Vec<Document> = Vec::new();
    let mut left = Left::new();
    let mut before: Option<Hidden> = None;
    let mut beside = std::collections::BTreeMap::new();
    for (file, effective) in readers {
        let who = effective.clone();
        let reader = match Reader::new(&client, tenant, effective).await {
            Ok(r) => r,
            Err(_) if args.reader.is_some() && file == "pages.xml" => continue,
            Err(e) => bail!("{e}; name an account that may read it with --reader"),
        };
        let hidden = &reader.viewer.hidden;
        let (mut selection, out_of_it) =
            portable::whole_tenant(&client, tenant, hidden, before.as_ref(), &info)
                .await
                .map_err(anyhow::Error::msg)?;
        // What the document before wrote is not written again: of a page or an entity it
        // holds, only the revisions it left out or wrote with a part hidden (08 §6.9).
        selection.beside = std::mem::take(&mut beside);
        left = out_of_it;
        let plan = xml::plan(
            &client,
            tenant,
            &reader,
            &selection,
            info.clone(),
            usize::MAX,
        )
        .await
        .map_err(anyhow::Error::msg)?;
        stand_ins
            .survey(&client, &reader, registry, &order, &plan)
            .await
            .map_err(anyhow::Error::msg)?;
        let path = args.out.join(file);
        let mut out = std::io::BufWriter::new(
            std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?,
        );
        let talk = Talk {
            client: &client,
            tenant,
            who: &who,
            hidden,
        };
        let options = Options {
            // A second document's stand-ins may say more than the first's, so they are later.
            now: now + 1_000_000 * u64::try_from(documents.len())?,
            own_ids: true,
            chunk: xml::CHUNK,
        };
        let written =
            portable::write_chunks(&client, &plan, &mut stand_ins, &talk, options, |chunk| {
                std::future::ready(
                    out.write_all(&chunk)
                        .map_err(|e| BuildError::Io(e.to_string())),
                )
            })
            .await
            .map_err(anyhow::Error::msg)?;
        out.flush()
            .with_context(|| format!("writing {}", path.display()))?;
        documents.push(Document {
            file,
            written,
            missing: plan.missing.clone(),
        });
        beside = plan.written();
        before = Some(reader.viewer.hidden);
    }
    // The log's own pages and entities, in the same snapshot: a revision whose record is
    // lost is left out of a page without a word (01 §8.3; 0006 A83).
    let rows = triplespace_rdf::bundle::partition_rows(&client, Some(tenant))
        .await
        .map_err(anyhow::Error::msg)?;
    let lost = triplespace_rdf::bundle::lost_from(&client, &rows, &|name, _| {
        ["pages", "local"].contains(&name)
    })
    .await
    .map_err(anyhow::Error::msg)?;
    client.batch_execute("COMMIT").await?;

    // What the last reader's plan still lacks has nothing that reader may read.
    let withheld = documents.last().map_or(0, |d| d.missing.len());
    if withheld > 0 {
        *left
            .entry("pages and entities with nothing the reader may read")
            .or_default() += u64::try_from(withheld)?;
    }
    let corrections: u64 = documents.iter().map(|d| d.written.corrections).sum();
    if corrections > 0 {
        left.insert("corrections of another wiki's statements", corrections);
    }

    let write = |file: &str, text: &str| -> Result<()> {
        let path = args.out.join(file);
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
    };
    write("stand-ins.tsv", &stand_ins.table())?;
    write("after-import.sql", &stand_ins.counters())?;
    write(
        "LocalSettings.triplespace.php",
        &local_settings(&info, &documents, stand_ins.namespaces()),
    )?;
    let manifest = manifest(tenant, &base, now, &documents, &stand_ins, &left);
    write(
        "manifest.json",
        &format!("{}\n", serde_json::to_string_pretty(&manifest)?),
    )?;
    report(&args.out, &documents, &stand_ins, &left);
    if !lost.is_empty() {
        bail!(
            "the dump holds what the log still has, and is not whole: the log has lost records: {}",
            Lost::list(&lost)
        );
    }
    Ok(())
}

/// What was written, as what, and what was left out: with the settings, the counters and the
/// table of stand-ins, what travels beside the pages (implements 0130 §5).
fn manifest(
    tenant: &str,
    base: &str,
    now: u64,
    documents: &[Document],
    stand_ins: &StandIns,
    left: &Left,
) -> Value {
    let files: Vec<Value> = documents
        .iter()
        .map(|d| {
            let models: Vec<Value> = d
                .written
                .models
                .iter()
                .map(|((from, to), n)| json!({"model": from, "written_as": to, "pages": n}))
                .collect();
            json!({
                "file": d.file,
                "pages": d.written.pages,
                "revisions": d.written.revisions,
                "models": models,
            })
        })
        .collect();
    let extensions: Vec<&String> = documents
        .iter()
        .flat_map(|d| &d.written.extensions)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    json!({
        "tenant": tenant,
        "base": base,
        "taken": iso8601(now),
        "generator": concat!("Triplespace ", env!("CARGO_PKG_VERSION")),
        "files": files,
        "extensions": extensions,
        "stand_ins": stand_ins.len(),
        "left_out": left,
    })
}

/// A PHP string.
fn php(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// The settings the new wiki needs before the import: the site's name, and the namespaces
/// that hold pages and that neither MediaWiki nor an extension defines. Without them the
/// importer puts `Table:Journals` in the main namespace.
fn local_settings(
    info: &mwdump::SiteInfo,
    documents: &[Document],
    remotes: &BTreeMap<i64, String>,
) -> String {
    let mut used: BTreeMap<i64, (&str, bool)> = BTreeMap::new();
    for ns in documents.iter().flat_map(|d| &d.written.namespaces) {
        // A subject namespace brings its talk namespace, and a talk namespace its subject.
        for key in [ns & !1, ns | 1] {
            if let Some(n) = info.namespaces.iter().find(|n| n.key == key) {
                used.insert(key, (&n.name, n.case.as_deref() == Some("case-sensitive")));
            }
        }
    }
    // Wikibase's own (120–123), WikibaseLexeme's, EntitySchema's and Scribunto's.
    let theirs = |ns: i64| ns < 100 || matches!(ns, 120..=123 | 146 | 147 | 640 | 641 | 828 | 829);
    let extensions: std::collections::BTreeSet<&str> = documents
        .iter()
        .flat_map(|d| &d.written.extensions)
        .map(String::as_str)
        .collect();
    let mut out = String::from(
        "<?php\n\
         // Written by `triplespace mediawiki-dump`. Include it at the end of LocalSettings.php,\n\
         // before importing pages.xml.\n",
    );
    if !extensions.is_empty() {
        let list: Vec<&str> = extensions.into_iter().collect();
        let _ = writeln!(
            out,
            "// The content needs these extensions, loaded above: {}.",
            list.join(", ")
        );
    }
    if let Some(n) = info.namespaces.iter().find(|n| n.key == 4) {
        let _ = writeln!(
            out,
            "$wgMetaNamespace = {};",
            php(&n.name.replace(' ', "_"))
        );
    }
    out.push_str("// Items and properties are imported as pages.\n");
    out.push_str("$wgWBRepoSettings['allowEntityImport'] = true;\n");
    for (ns, (name, case_sensitive)) in used.into_iter().filter(|(ns, _)| !theirs(*ns)) {
        let _ = writeln!(
            out,
            "$wgExtraNamespaces[{ns}] = {};",
            php(&name.replace(' ', "_"))
        );
        if case_sensitive {
            let _ = writeln!(out, "$wgCapitalLinkOverrides[{ns}] = false;");
        }
    }
    if !remotes.is_empty() {
        out.push_str(
            "// Other wikis' entities under their own IDs, each a redirect to its stand-in.\n",
        );
    }
    for (ns, name) in remotes {
        for (ns, name) in [(*ns, name.clone()), (ns + 1, format!("{name} talk"))] {
            let _ = writeln!(
                out,
                "$wgExtraNamespaces[{ns}] = {};\n$wgCapitalLinkOverrides[{ns}] = false;",
                php(&name.replace(' ', "_"))
            );
        }
    }
    out
}

/// Says what was done.
fn report(out: &Path, documents: &[Document], stand_ins: &StandIns, left: &Left) {
    for d in documents {
        println!(
            "wrote {}: {} pages, {} revisions",
            out.join(d.file).display(),
            d.written.pages,
            d.written.revisions
        );
        for ((from, to), n) in d.written.models.iter().filter(|((a, b), _)| a != b) {
            println!("  {from:<22} as {to:<18} {n:>8} pages");
        }
    }
    if !stand_ins.is_empty() {
        println!(
            "other wikis' entities given local stand-ins: {} (stand-ins.tsv)",
            stand_ins.len()
        );
    }
    for (what, n) in left {
        println!("not carried: {n} {what}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0130 §5.
    #[test]
    fn settings_name_the_namespaces_no_extension_defines() {
        let mut info = mwdump::SiteInfo::default();
        for (key, name, case) in [
            (4, "My Wiki", "first-letter"),
            (120, "Item", "first-letter"),
            (210, "Domain", "case-sensitive"),
            (211, "Domain talk", "first-letter"),
            (218, "Table", "first-letter"),
        ] {
            let mut n = mwdump::Namespace::default();
            n.key = key;
            n.name = name.into();
            n.case = Some(case.into());
            info.namespaces.push(n);
        }
        let mut written = Written::default();
        written.namespaces.extend([4, 120, 210]);
        written.extensions.insert("Scribunto".into());
        let php = local_settings(
            &info,
            &[Document {
                file: "pages.xml",
                written,
                missing: Vec::new(),
            }],
            &BTreeMap::from([(20_002, "Wikidata entity".to_string())]),
        );
        assert!(
            php.contains("$wgExtraNamespaces[20002] = 'Wikidata_entity';"),
            "{php}"
        );
        assert!(php.contains("$wgMetaNamespace = 'My_Wiki';"), "{php}");
        assert!(php.contains("$wgExtraNamespaces[210] = 'Domain';"), "{php}");
        assert!(
            php.contains("$wgExtraNamespaces[211] = 'Domain_talk';"),
            "{php}"
        );
        assert!(
            php.contains("$wgCapitalLinkOverrides[210] = false;"),
            "{php}"
        );
        assert!(!php.contains("[120]") && !php.contains("[218]"), "{php}");
        assert!(php.contains("Scribunto"), "{php}");
        assert_eq!(super::php("it's"), "'it\\'s'");
    }
}
