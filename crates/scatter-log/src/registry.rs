//! The graph registry (0005 §4.1–4.2; 0015 §3, §5): the reserved graph names of
//! `docs/registry/graphs.toml`, which this crate embeds, and the two `config` record
//! kinds the log cannot start without, `key:` and `graph:` (payloads.md §4).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::cbor::{self, SerdeError, Value};
use crate::record::Record;
use crate::store::Lost;

/// The default registry, `docs/registry/graphs.toml`.
pub const GRAPHS_TOML: &str = include_str!("../../../docs/registry/graphs.toml");

/// The payload type of configuration records.
pub const PAYLOAD_CONFIG: &str = "scatter:v0/config";

/// The one hash function this version defines.
pub const HASH_SHA256: &str = "sha-256";

/// What a graph is (0005 §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A log partition.
    Source,
    /// Computed from source graphs.
    Projection,
}

/// Where a graph exists (0018 §2; 0046 §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Once per tenant, under the tenant's base.
    Tenant,
    /// Once, under `{farm base}/instance/`.
    Instance,
    /// Both an instance graph and one per tenant.
    Both,
}

/// The history policy (0002 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum History {
    /// Every record is kept.
    Full,
    /// Compaction may drop superseded records.
    Latest,
}

impl History {
    /// The policy as the registry's rows and the `graph:` records spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Latest => "latest",
        }
    }

    /// The policy [`History::as_str`] spells `text`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Full, Self::Latest]
            .into_iter()
            .find(|h| h.as_str() == text)
    }
}

/// The integrity policy (0006 §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Integrity {
    /// One tree for the partition, with signed checkpoints.
    Logged,
    /// One tree per sealed segment, with a signed manifest each.
    Hashed,
}

impl Integrity {
    /// The policy as the registry's rows and the `graph:` records spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Logged => "logged",
            Self::Hashed => "hashed",
        }
    }
}

/// The export policy (0005 §4.1; 0007 §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Export {
    /// In the public dump.
    Public,
    /// In the full dump only.
    Internal,
    /// Never leaves the instance except in a tenant move.
    Private,
}

impl Export {
    /// The policy as the registry's rows and the `graph:` records spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Internal => "internal",
            Self::Private => "private",
        }
    }
}

/// What a name's placeholder is instantiated with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Per {
    /// One graph per registered provider: `{provider}` is the provider slug.
    Provider,
    /// One graph per mirrored repository: `{repo}` is the repository name.
    Repo,
    /// One graph for the farm as an issuer: `{farm}` is the farm's slug (0028 §2).
    Farm,
    /// One graph per entity source of a tenant: `{name}` is the source's name (0078 §4).
    Source,
}

impl Per {
    /// The placeholder in the registry name.
    #[must_use]
    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Provider => "{provider}",
            Self::Repo => "{repo}",
            Self::Farm => "{farm}",
            Self::Source => "{name}",
        }
    }
}

/// One row of `graphs.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Graph {
    /// The reserved name, with its placeholder when `per` is set.
    pub name: String,
    /// Source or projection.
    pub kind: Kind,
    /// Tenant, instance or both.
    pub scope: Scope,
    /// The fixed partition number, only for `config` (0).
    pub partition: Option<u64>,
    /// The history policy; sources only.
    pub history: Option<History>,
    /// The integrity policy; sources only.
    pub integrity: Option<Integrity>,
    /// The export policy.
    pub export: Export,
    /// The payload types the partition accepts; sources only.
    pub payload_types: Vec<String>,
    /// What the name's placeholder stands for, when it has one.
    pub per: Option<Per>,
    /// A projection's description.
    pub description: Option<String>,
    /// The ADR sections that define it.
    pub defined_in: String,
    /// The Scatterbase graph it corresponds to.
    pub scatterbase: Option<String>,
}

impl Graph {
    /// The instantiated name for a provider slug, repository or farm: `mirror/wikidata`.
    /// Returns the name itself for a graph without a placeholder.
    #[must_use]
    pub fn instantiate(&self, with: &str) -> String {
        match self.per {
            Some(per) => self.name.replace(per.placeholder(), with),
            None => self.name.clone(),
        }
    }

    /// Whether `name` is this graph: the name itself, or an instantiation of it, in
    /// which case the slug is returned.
    #[must_use]
    pub fn matches<'a>(&self, name: &'a str) -> Option<Option<&'a str>> {
        match self.per {
            None => (name == self.name).then_some(None),
            Some(per) => {
                let (prefix, suffix) = self.name.split_once(per.placeholder())?;
                let rest = name.strip_prefix(prefix)?;
                let slug = rest.strip_suffix(suffix)?;
                (!slug.is_empty() && !slug.contains('/')).then_some(Some(slug))
            }
        }
    }
}

/// Why a `graphs.toml` is not a registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RegistryError {
    /// The TOML does not parse or has an unknown field.
    #[error("graphs.toml: {0}")]
    Toml(String),
    /// A version this crate does not read.
    #[error("graphs.toml: version {0} is not supported")]
    Version(u32),
    /// Two rows share a name.
    #[error("graph `{0}` is declared twice")]
    Duplicate(String),
    /// A row is inconsistent.
    #[error("graph `{0}`: {1}")]
    Row(String, &'static str),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegistry {
    version: u32,
    #[serde(default, rename = "graph")]
    graphs: Vec<RawGraph>,
}

// One `per_*` flag per placeholder kind, as the file spells them.
#[allow(clippy::struct_excessive_bools)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGraph {
    name: String,
    kind: Kind,
    scope: Scope,
    #[serde(default)]
    partition: Option<u64>,
    #[serde(default)]
    history: Option<History>,
    #[serde(default)]
    integrity: Option<Integrity>,
    export: Export,
    #[serde(default)]
    payload_types: Vec<String>,
    #[serde(default)]
    per_provider: bool,
    #[serde(default)]
    per_repo: bool,
    #[serde(default)]
    per_farm: bool,
    #[serde(default)]
    per_source: bool,
    #[serde(default)]
    description: Option<String>,
    defined_in: String,
    #[serde(default)]
    scatterbase: Option<String>,
}

/// The graph registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphRegistry {
    version: u32,
    graphs: Vec<Graph>,
}

impl GraphRegistry {
    /// Parses a `graphs.toml`.
    pub fn parse(text: &str) -> Result<Self, RegistryError> {
        let raw: RawRegistry =
            toml::from_str(text).map_err(|e| RegistryError::Toml(e.to_string()))?;
        if raw.version != 1 {
            return Err(RegistryError::Version(raw.version));
        }
        let mut graphs: Vec<Graph> = Vec::with_capacity(raw.graphs.len());
        for r in raw.graphs {
            if graphs.iter().any(|g| g.name == r.name) {
                return Err(RegistryError::Duplicate(r.name));
            }
            graphs.push(Self::row(r)?);
        }
        Ok(Self {
            version: raw.version,
            graphs,
        })
    }

    fn row(r: RawGraph) -> Result<Graph, RegistryError> {
        let row = |what| RegistryError::Row(r.name.clone(), what);
        let per = match (r.per_provider, r.per_repo, r.per_farm, r.per_source) {
            (false, false, false, false) => None,
            (true, false, false, false) => Some(Per::Provider),
            (false, true, false, false) => Some(Per::Repo),
            (false, false, true, false) => Some(Per::Farm),
            (false, false, false, true) => Some(Per::Source),
            _ => {
                return Err(row(
                    "more than one of per_provider, per_repo, per_farm and per_source",
                ));
            }
        };
        match per {
            Some(p) if !r.name.contains(p.placeholder()) => {
                return Err(row("the name lacks its placeholder"));
            }
            None if r.name.contains('{') => return Err(row("a placeholder without per_*")),
            _ => {}
        }
        match r.kind {
            Kind::Source => {
                if r.history.is_none() || r.integrity.is_none() {
                    return Err(row("a source graph has history and integrity policies"));
                }
                if !policies_agree(r.history, r.integrity) {
                    return Err(row("a `logged` graph keeps its full history"));
                }
                if r.payload_types.is_empty() {
                    return Err(row("a source graph has payload types"));
                }
            }
            Kind::Projection => {
                if r.history.is_some() || r.integrity.is_some() || !r.payload_types.is_empty() {
                    return Err(row("a projection has no log policies"));
                }
                if r.partition.is_some() {
                    return Err(row("a projection has no partition"));
                }
            }
        }
        if r.partition
            .is_some_and(|p| p != crate::header::CONFIG_PARTITION || r.name != "config")
        {
            return Err(row("only `config` has a fixed partition, 0"));
        }
        Ok(Graph {
            name: r.name,
            kind: r.kind,
            scope: r.scope,
            partition: r.partition,
            history: r.history,
            integrity: r.integrity,
            export: r.export,
            payload_types: r.payload_types,
            per,
            description: r.description,
            defined_in: r.defined_in,
            scatterbase: r.scatterbase,
        })
    }

    /// The embedded default registry.
    ///
    /// # Panics
    ///
    /// If the embedded file is invalid, which the tests rule out.
    #[must_use]
    pub fn embedded() -> Self {
        Self::parse(GRAPHS_TOML).expect("docs/registry/graphs.toml is valid")
    }

    /// The file version.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Every row.
    #[must_use]
    pub fn graphs(&self) -> &[Graph] {
        &self.graphs
    }

    /// The row for a name, which may be an instantiated one (`mirror/wikidata`); the
    /// slug it was instantiated with comes back with it.
    #[must_use]
    pub fn lookup<'a>(&self, name: &'a str) -> Option<(&Graph, Option<&'a str>)> {
        // An exact name wins over a template that would also match it.
        if let Some(g) = self.graphs.iter().find(|g| g.name == name) {
            return Some((g, None));
        }
        self.graphs
            .iter()
            .find_map(|g| g.matches(name).map(|s| (g, s)))
    }
}

/// The header key of a configuration record: `{kind}:{code}`.
#[must_use]
pub fn config_key(kind: &str, code: &str) -> String {
    format!("{kind}:{code}")
}

/// The content of a `graph:` record: a registry row with the instance's values filled
/// in (payloads.md §4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphEntry {
    /// Always `graph`.
    pub kind: String,
    /// The instantiated name.
    pub name: String,
    /// The TOML `kind`.
    pub kind_of: Kind,
    /// The scope.
    pub scope: Scope,
    /// The history policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<History>,
    /// The integrity policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<Integrity>,
    /// The export policy.
    pub export: Export,
    /// The partition ID; absent for a projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<u64>,
    /// The segment exponent `k`; absent for a projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_exponent: Option<u8>,
    /// The hash function, `sha-256`; absent for a projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The payload types; absent for a projection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub payload_types: Vec<String>,
}

/// Whether a history and an integrity policy may go together: a `logged` partition is
/// never compacted, so its history is `full` (01 §1.2; 0006 A50). Either one
/// absent, as for a projection, agrees.
#[must_use]
pub fn policies_agree(history: Option<History>, integrity: Option<Integrity>) -> bool {
    !matches!(
        (history, integrity),
        (Some(History::Latest), Some(Integrity::Logged))
    )
}

impl GraphEntry {
    /// The entry for a source partition of the registry row `graph`.
    #[must_use]
    pub fn source(graph: &Graph, name: String, partition: u64, segment_exponent: u8) -> Self {
        Self {
            kind: "graph".into(),
            name,
            kind_of: graph.kind,
            scope: graph.scope,
            history: graph.history,
            integrity: graph.integrity,
            export: graph.export,
            partition: Some(partition),
            segment_exponent: Some(segment_exponent),
            hash: Some(HASH_SHA256.into()),
            payload_types: graph.payload_types.clone(),
        }
    }

    /// The header key, `graph:{name}`.
    #[must_use]
    pub fn key(&self) -> String {
        config_key("graph", &self.name)
    }

    /// The content part's value.
    pub fn to_value(&self) -> Result<Value, SerdeError> {
        cbor::to_value(self)
    }

    /// The entry of a `graph:` record whose content is there and is what its header commits
    /// to; `None` for any other record.
    #[must_use]
    pub fn of(record: &Record) -> Option<Self> {
        let h = record.header();
        let key = h.key.as_deref()?;
        if h.payload_type != PAYLOAD_CONFIG || !key.starts_with("graph:") {
            return None;
        }
        record.body().verify(&h.commitment).ok()?;
        let entry = Self::from_value(record.body().content().value().ok()??).ok()?;
        (key == entry.key()).then_some(entry)
    }

    /// From a content part's value.
    pub fn from_value(v: Value) -> Result<Self, SerdeError> {
        let entry: Self = cbor::from_value(v)?;
        if entry.kind != "graph" {
            return Err(SerdeError::message(format!(
                "a graph entry has kind `graph`, not `{}`",
                entry.kind
            )));
        }
        Ok(entry)
    }
}

/// What `config` partitions say of the partitions their `graph:` records register (01 §8.1;
/// 0006 A83): the signed statement of a partition's policies, of its name and of whose it
/// is, which a database's registry row and a bundle's only repeat.
#[derive(Debug, Clone, Default)]
pub struct Registrations {
    /// By partition, each `graph:` record that names it, in the order noted, with the
    /// tenant whose `config` holds it: `None` for the instance's.
    graphs: BTreeMap<u64, Vec<(Option<String>, GraphEntry)>>,
}

impl Registrations {
    /// Notes `record`, which stands in the `config` of `tenant`, if it registers a
    /// partition. It counts for the partition it gives the ID of, which every header of that
    /// partition repeats, whatever else calls the partition by another name or says it is
    /// another tenant's; and only with a body its header commits to.
    pub fn note(&mut self, tenant: Option<&str>, record: &Record) {
        if let Some(graph) = GraphEntry::of(record)
            && let Some(partition) = graph.partition
        {
            let tenant = tenant.map(str::to_owned);
            self.graphs
                .entry(partition)
                .or_default()
                .push((tenant, graph));
        }
    }

    /// The registrations of `partition`: the first is the one that made it, and a later one
    /// is to say the same, since a partition's policies are fixed when it is created.
    #[must_use]
    pub fn of(&self, partition: u64) -> &[(Option<String>, GraphEntry)] {
        self.graphs.get(&partition).map_or(&[], Vec::as_slice)
    }

    /// The history policy the partition `partition`, called `name`, is held to: `full`
    /// where any registration of it says so, else what one says. Where none does, a `config`
    /// is `full`, since it holds its own registration and no `config` is compacted, and any
    /// other is what `row` says, the registry's row, which nothing signs.
    #[must_use]
    pub fn history(&self, partition: u64, name: &str, row: Option<History>) -> Option<History> {
        let mut said = self.of(partition).iter().filter_map(|(_, g)| g.history);
        match said.next() {
            None if name == "config" => Some(History::Full),
            None => row,
            Some(_) if said.any(|h| h == History::Full) => Some(History::Full),
            first => first,
        }
    }

    /// The partitions registered that `held` does not have: each gone whole.
    #[must_use]
    pub fn missing(&self, held: impl Fn(u64) -> bool) -> Vec<Lost> {
        let gone = self
            .graphs
            .iter()
            .filter(|(partition, _)| !held(**partition));
        gone.filter_map(|(partition, graphs)| {
            let (tenant, graph) = graphs.first()?;
            Some(Lost {
                partition: Some(*partition),
                tenant: tenant.clone(),
                name: graph.name.clone(),
                runs: Vec::new(),
            })
        })
        .collect()
    }
}

/// z-base-32, the text form of identifiers (0006 §2), from `scatter-zbase32` (0121 §1).
pub use scatter_zbase32::encode as zbase32;
/// The key ID of a public key as a type, and the refusal of text that is not one, from
/// `scatter-zbase32` (0121 §1; 0129 §2, A7): the crates above the log name it from here.
pub use scatter_zbase32::{KeyId, NotAKeyId};

/// The key ID of a public key: z-base-32 of its SHA-256 (0015 §1; 0006 §6), which is
/// [`KeyId::of`].
#[must_use]
pub fn key_id(public_key: &[u8]) -> KeyId {
    KeyId::of(public_key)
}

/// The algorithm name of the one signature scheme this version defines.
pub const ALG_ED25519: &str = "ed25519";

/// The content of a `key:` record: the instance's public key (payloads.md §4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEntry {
    /// The signed-note key ID, z-base-32, as the record gives it: text, which
    /// [`KeyEntry::id`] turns into a [`KeyId`] where it is the public key's.
    pub key_id: String,
    /// The algorithm, `ed25519`.
    pub alg: String,
    /// The public key bytes.
    pub public_key: Vec<u8>,
    /// For a tenant move: the tenant's final checkpoint under the old key, as text.
    pub final_checkpoint: Option<String>,
}

impl KeyEntry {
    /// The entry for an Ed25519 public key, with its ID derived.
    #[must_use]
    pub fn ed25519(public_key: [u8; 32]) -> Self {
        Self {
            key_id: KeyId::of(&public_key).to_string(),
            alg: ALG_ED25519.into(),
            public_key: public_key.to_vec(),
            final_checkpoint: None,
        }
    }

    /// Whether the key ID is the one the public key derives.
    #[must_use]
    pub fn id_matches(&self) -> bool {
        self.id().is_some()
    }

    /// The key's ID, where the one the entry gives is the one its public key derives
    /// (22 §1.2 rule 14: the entry's text is compared with [`KeyId::of`] here, once).
    #[must_use]
    pub fn id(&self) -> Option<KeyId> {
        let id = KeyId::of(&self.public_key);
        (self.key_id == id.as_str()).then_some(id)
    }

    /// The header key, `key:{key_id}`.
    #[must_use]
    pub fn key(&self) -> String {
        config_key("key", &self.key_id)
    }

    /// The content part's value.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut pairs = vec![
            (Value::text("kind"), Value::text("key")),
            (Value::text("key_id"), Value::Text(self.key_id.clone())),
            (Value::text("alg"), Value::Text(self.alg.clone())),
            (
                Value::text("public_key"),
                Value::Bytes(self.public_key.clone()),
            ),
        ];
        if let Some(c) = &self.final_checkpoint {
            pairs.push((Value::text("final_checkpoint"), Value::Text(c.clone())));
        }
        Value::map(pairs)
    }

    /// From a content part's value.
    pub fn from_value(v: &Value) -> Result<Self, SerdeError> {
        let Value::Map(pairs) = v else {
            return Err(SerdeError::message("a key entry is a map"));
        };
        let field = |name: &str| pairs.iter().find(|(k, _)| k.text_eq(name)).map(|(_, v)| v);
        let text = |name: &str| match field(name) {
            Some(Value::Text(t)) => Ok(t.clone()),
            _ => Err(SerdeError::message(format!(
                "key entry: `{name}` is a text field"
            ))),
        };
        if text("kind")? != "key" {
            return Err(SerdeError::message("a key entry has kind `key`"));
        }
        let public_key = match field("public_key") {
            Some(Value::Bytes(b)) => b.clone(),
            _ => {
                return Err(SerdeError::message("key entry: `public_key` is bytes"));
            }
        };
        let final_checkpoint = match field("final_checkpoint") {
            None => None,
            Some(Value::Text(t)) => Some(t.clone()),
            Some(_) => {
                return Err(SerdeError::message("key entry: `final_checkpoint` is text"));
            }
        };
        Ok(Self {
            key_id: text("key_id")?,
            alg: text("alg")?,
            public_key,
            final_checkpoint,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::store::LogStore as _;

    use super::*;

    #[test]
    fn the_embedded_registry_is_valid() {
        let r = GraphRegistry::embedded();
        assert_eq!(r.version(), 1);
        let names: Vec<&str> = r.graphs().iter().map(|g| g.name.as_str()).collect();
        for n in [
            "config",
            "local",
            "pages",
            "log",
            "actors",
            "accounts",
            "mirror/{provider}",
            "actors/{provider}",
            "log/{provider}",
            "actors/{farm}",
            "resolved",
            "metadata",
            "files/{repo}",
            "pages/{repo}",
        ] {
            assert!(names.contains(&n), "{n} is registered");
        }
        let config = r.lookup("config").unwrap().0;
        assert_eq!(config.partition, Some(0));
        assert_eq!(config.scope, Scope::Both);
        assert_eq!(config.integrity, Some(Integrity::Logged));
        assert!(config.payload_types.iter().any(|t| t == PAYLOAD_CONFIG));
        let resolved = r.lookup("resolved").unwrap().0;
        assert_eq!(resolved.kind, Kind::Projection);
        assert!(resolved.history.is_none());
    }

    #[test]
    fn templates_instantiate_and_match() {
        let r = GraphRegistry::embedded();
        let (g, slug) = r.lookup("mirror/wikidata").unwrap();
        assert_eq!(g.name, "mirror/{provider}");
        assert_eq!(slug, Some("wikidata"));
        assert_eq!(g.instantiate("wikidata"), "mirror/wikidata");
        let (g, slug) = r.lookup("pages/enwiki").unwrap();
        assert_eq!(g.per, Some(Per::Repo));
        assert_eq!(slug, Some("enwiki"));
        // `pages` itself is the tenant graph, not an instantiation.
        assert_eq!(
            r.lookup("pages").unwrap(),
            (r.lookup("pages").unwrap().0, None)
        );
        assert!(r.lookup("mirror/").is_none());
        assert!(r.lookup("mirror/a/b").is_none());
        assert!(r.lookup("nothing").is_none());
        // `log/x` could be a provider or a farm; the provider row comes first.
        assert_eq!(r.lookup("log/wikidata").unwrap().0.per, Some(Per::Provider));
    }

    #[test]
    fn rows_are_checked() {
        let bad = |body: &str| {
            GraphRegistry::parse(&format!("version = 1\n[[graph]]\n{body}\n")).unwrap_err()
        };
        assert!(matches!(
            bad(
                "name = \"x\"\nkind = \"source\"\nscope = \"tenant\"\nexport = \"public\"\ndefined_in = \"\""
            ),
            RegistryError::Row(_, _)
        ));
        assert!(matches!(
            bad(
                "name = \"x\"\nkind = \"projection\"\nscope = \"tenant\"\nexport = \"public\"\nhistory = \"full\"\ndefined_in = \"\""
            ),
            RegistryError::Row(_, _)
        ));
        assert!(matches!(
            bad(
                "name = \"x/{provider}\"\nkind = \"projection\"\nscope = \"tenant\"\nexport = \"public\"\ndefined_in = \"\""
            ),
            RegistryError::Row(_, _)
        ));
        assert!(matches!(
            bad(
                "name = \"x\"\nkind = \"projection\"\nscope = \"tenant\"\nexport = \"public\"\npartition = 3\ndefined_in = \"\""
            ),
            RegistryError::Row(_, _)
        ));
        // 01 §1.2 (0006 A50): a `logged` graph is never compacted, so it keeps its full history.
        assert!(matches!(
            bad(
                "name = \"x\"\nkind = \"source\"\nscope = \"tenant\"\nexport = \"public\"\nhistory = \"latest\"\nintegrity = \"logged\"\npayload_types = [\"scatter:v0/changeset\"]\ndefined_in = \"\""
            ),
            RegistryError::Row(_, "a `logged` graph keeps its full history")
        ));
        assert!(policies_agree(
            Some(History::Latest),
            Some(Integrity::Hashed)
        ));
        assert!(policies_agree(Some(History::Full), Some(Integrity::Logged)));
        assert!(!policies_agree(
            Some(History::Latest),
            Some(Integrity::Logged)
        ));
        assert!(matches!(
            GraphRegistry::parse("version = 2\n").unwrap_err(),
            RegistryError::Version(2)
        ));
        assert!(matches!(
            GraphRegistry::parse("version = 1\n[[graph]]\nname = \"a\"\nkind = \"projection\"\nscope = \"tenant\"\nexport = \"public\"\ndefined_in = \"\"\n[[graph]]\nname = \"a\"\nkind = \"projection\"\nscope = \"tenant\"\nexport = \"public\"\ndefined_in = \"\"\n").unwrap_err(),
            RegistryError::Duplicate(_)
        ));
    }

    #[test]
    fn entries_round_trip() {
        let registry = GraphRegistry::embedded();
        let graph = registry.lookup("mirror/wikidata").unwrap().0;
        let e = GraphEntry::source(
            graph,
            "mirror/wikidata".into(),
            12_345_678_901_234_567_890,
            16,
        );
        assert_eq!(e.key(), "graph:mirror/wikidata");
        let v = e.to_value().unwrap();
        let bytes = v.encode().unwrap();
        let back = GraphEntry::from_value(cbor::decode(&bytes).unwrap()).unwrap();
        assert_eq!(back, e);
        assert_eq!(back.hash.as_deref(), Some("sha-256"));
        assert_eq!(back.history, Some(History::Latest));
        let json = v.to_json().unwrap();
        assert_eq!(json["kind_of"], "source");
        assert_eq!(json["segment_exponent"], 16);
        let mut wrong = v;
        if let Value::Map(p) = &mut wrong {
            p.iter_mut().find(|(k, _)| k.text_eq("kind")).unwrap().1 = Value::text("key");
        }
        assert!(GraphEntry::from_value(wrong).is_err());

        let k = KeyEntry {
            key_id: "ybndrfg8ejkmcpqxot1uwisza345h769".into(),
            alg: "ed25519".into(),
            public_key: vec![9; 32],
            final_checkpoint: None,
        };
        assert_eq!(k.key(), "key:ybndrfg8ejkmcpqxot1uwisza345h769");
        let v = k.to_value();
        assert_eq!(
            KeyEntry::from_value(&cbor::decode(&v.encode().unwrap()).unwrap()).unwrap(),
            k
        );
        assert!(KeyEntry::from_value(&Value::Null).is_err());
    }

    /// 01 §8.1 (0006 A83): a partition is held to what the signed records that give its ID
    /// say, whatever else calls it, to `full` where any says so, and to its unsigned row
    /// only where none does; one they register and nothing holds is gone.
    #[test]
    fn a_partition_is_what_its_signed_records_say() {
        let registry = GraphRegistry::embedded();
        let mut config = crate::MemoryStore::new();
        pollster::block_on(config.create_partition(1, crate::Segments::new(4).unwrap())).unwrap();
        let mut said = Registrations::default();
        let mut register = |tenant: Option<&str>, key: &str, name: &str, partition, history| {
            let graph = registry.lookup("local").unwrap().0;
            let mut entry = GraphEntry::source(graph, name.into(), partition, 4);
            entry.history = Some(history);
            let mut d = crate::conformance::draft(0);
            d.payload_type = PAYLOAD_CONFIG.into();
            d.key = Some(key.into());
            d.body =
                crate::Body::core(&entry.to_value().unwrap(), &Value::Null, &Value::Null).unwrap();
            pollster::block_on(async {
                let at = config.append(1, d).await.unwrap().offset;
                said.note(tenant, config.read(1, at).await.unwrap().record().unwrap());
            });
        };
        let (full, latest) = (History::Full, History::Latest);
        register(Some("wiki"), "graph:local", "local", 7, full);
        register(None, "graph:mirror/x", "mirror/x", 8, latest);
        register(None, "graph:mirror/y", "mirror/y", 9, latest);
        register(Some("wiki"), "graph:theirs", "theirs", 9, full);
        // Under another key than its own name's, a record registers nothing.
        register(None, "graph:other", "local", 10, latest);

        assert_eq!(said.history(7, "renamed", Some(latest)), Some(full));
        assert_eq!(said.history(8, "mirror/x", Some(full)), Some(latest));
        assert_eq!(said.history(9, "mirror/y", None), Some(full));
        assert!(said.of(10).is_empty());
        assert_eq!(said.history(10, "local", Some(latest)), Some(latest));
        assert_eq!(said.history(10, "local", None), None);
        assert_eq!(said.history(10, "config", Some(latest)), Some(full));

        assert!(said.missing(|_| true).is_empty());
        let gone = said.missing(|p| p == 8);
        assert_eq!(
            Lost::list(&gone),
            "`local` of `wiki` (0x0000000000000007) is gone, the whole partition; \
             `mirror/y` (0x0000000000000009) is gone, the whole partition"
        );
    }

    #[test]
    fn key_ids() {
        let k = KeyEntry::ed25519([7; 32]);
        assert_eq!(k.key_id.len(), 52, "256 bits in z-base-32");
        assert!(k.id_matches());
        assert_eq!(k.alg, "ed25519");
        let mut wrong = k;
        wrong.key_id.replace_range(0..1, "x");
        assert!(!wrong.id_matches());
    }

    /// Farm partitions: "actors/{farm}` (`logged`, `full`, internal), `accounts/{farm}` (`logged`, `full`, private) and `log/{farm}` (`logged`, `full`, internal)" (0018 §2).
    #[test]
    fn farm_partitions_are_logged_full_and_internal_or_private() {
        let r = GraphRegistry::embedded();
        let expected = [
            (
                "actors/{farm}",
                Integrity::Logged,
                History::Full,
                Export::Internal,
            ),
            (
                "accounts/{farm}",
                Integrity::Logged,
                History::Full,
                Export::Private,
            ),
            (
                "log/{farm}",
                Integrity::Logged,
                History::Full,
                Export::Internal,
            ),
        ];
        for (name, integrity, history, export) in expected {
            let (g, slug) = r.lookup(name).unwrap();
            assert_eq!(g.name, name);
            assert_eq!(slug, None, "{name} is a template, not an exact name");
            assert_eq!(g.integrity, Some(integrity), "{name} integrity");
            assert_eq!(g.history, Some(history), "{name} history");
            assert_eq!(g.export, export, "{name} export");
            assert_eq!(g.kind, Kind::Source, "{name} is a source partition");
            assert_eq!(g.per, Some(Per::Farm), "{name} is per farm");
        }
    }

    /// Tenant partitions: "local`, `pages`, `log`, `config`, `actors`, `accounts" (0018 §2).
    #[test]
    fn tenant_scope_covers_local_pages_log_config_actors_accounts() {
        let r = GraphRegistry::embedded();
        for name in ["local", "pages", "actors", "accounts"] {
            let (g, slug) = r.lookup(name).unwrap();
            assert_eq!(slug, None, "{name} is not a template");
            assert_eq!(g.scope, Scope::Tenant, "{name} is a tenant partition");
            assert_eq!(g.kind, Kind::Source, "{name} is a source partition");
        }
        // `config` and `log` are shared: each tenant has its own and the instance
        // holds one too, so their scope is `both`, not `tenant`.
        for name in ["config", "log"] {
            let (g, slug) = r.lookup(name).unwrap();
            assert_eq!(slug, None, "{name} is not a template");
            assert_eq!(g.scope, Scope::Both, "{name} is shared with the instance");
            assert_eq!(g.kind, Kind::Source, "{name} is a source partition");
        }
    }

    /// Instance partitions: "config`, `log`, `mirror/{provider}`, `actors/{provider}`, `log/{provider}`, `files/{repo}" (0018 §2).
    #[test]
    fn instance_scope_covers_config_log_provider_and_repo_partitions() {
        let r = GraphRegistry::embedded();
        for name in ["config", "log"] {
            let (g, slug) = r.lookup(name).unwrap();
            assert_eq!(slug, None, "{name} is not a template");
            assert_eq!(g.scope, Scope::Both, "{name} is shared with tenants");
            assert_eq!(g.kind, Kind::Source, "{name} is a source partition");
        }
        for name in [
            "mirror/{provider}",
            "actors/{provider}",
            "log/{provider}",
            "files/{repo}",
        ] {
            let (g, slug) = r.lookup(name).unwrap();
            assert_eq!(slug, None, "{name} is the template row itself");
            assert_eq!(g.scope, Scope::Instance, "{name} is an instance partition");
            assert_eq!(g.kind, Kind::Source, "{name} is a source partition");
            assert!(
                g.per.is_some(),
                "{name} is instantiated per provider or repo"
            );
        }
    }

    /// The source rows of the graph table: "config` (source, `logged`, public)", "accounts`
    /// (source, `logged`, private)", "log/{provider}` (source, `hashed`, internal)" and the rest
    /// (0005 §4.1). Merged from nine GLM tests, one per row.
    #[test]
    fn source_graphs_have_the_integrity_and_export_of_the_table() {
        let r = GraphRegistry::embedded();
        let expected = [
            ("config", Integrity::Logged, Export::Public, History::Full),
            ("local", Integrity::Logged, Export::Public, History::Full),
            ("pages", Integrity::Logged, Export::Public, History::Full),
            (
                "accounts",
                Integrity::Logged,
                Export::Private,
                History::Full,
            ),
            ("actors", Integrity::Logged, Export::Internal, History::Full),
            ("log", Integrity::Logged, Export::Internal, History::Full),
            ("logins", Integrity::Logged, Export::Private, History::Full),
            (
                "log/{provider}",
                Integrity::Hashed,
                Export::Internal,
                History::Full,
            ),
            (
                "actors/{provider}",
                Integrity::Hashed,
                Export::Internal,
                History::Latest,
            ),
        ];
        for (name, integrity, export, history) in expected {
            let (g, slug) = r
                .lookup(name)
                .unwrap_or_else(|| panic!("{name} is registered"));
            assert_eq!(slug, None, "{name} is the row itself");
            assert_eq!(g.kind, Kind::Source, "{name} is a source graph");
            assert_eq!(g.integrity, Some(integrity), "{name} integrity");
            assert_eq!(g.export, export, "{name} export");
            assert_eq!(g.history, Some(history), "{name} history");
        }
        assert_eq!(r.lookup("logins").unwrap().0.scope, Scope::Instance);
        for (name, slug, full) in [
            ("log/{provider}", "wikidata", "log/wikidata"),
            ("actors/{provider}", "openalex", "actors/openalex"),
        ] {
            let g = r.lookup(name).unwrap().0;
            assert_eq!(g.per, Some(Per::Provider), "{name} is per provider");
            assert_eq!(g.instantiate(slug), full);
        }
    }

    /// Scatterbase correspondence: "local`, `mirror/{provider}`, `metadata`, `log`, `pages`, `accounts`, `actors`, `config` and `resolved` on Triplespace's side against `claim`, `foreign`, `meta`, `mutable` and `server` on Scatterbase's" (0005 §4.1).
    #[test]
    fn scatterbase_correspondence_matches_the_documented_pairs() {
        let r = GraphRegistry::embedded();
        let scatterbase = |name: &str| {
            r.lookup(name)
                .unwrap_or_else(|| panic!("{name} is registered"))
                .0
                .scatterbase
                .clone()
        };
        assert_eq!(scatterbase("config").as_deref(), Some("server"));
        assert_eq!(scatterbase("local").as_deref(), Some("claim"));
        assert_eq!(scatterbase("log").as_deref(), Some("meta"));
        assert_eq!(scatterbase("actors").as_deref(), Some("mutable"));
        assert_eq!(scatterbase("accounts").as_deref(), Some("mutable"));
        assert_eq!(scatterbase("mirror/{provider}").as_deref(), Some("foreign"));
    }

    /// `metadata` has no Scatterbase correspondence: "The table shows a correspondence, not an identity" (0005 §4.1).
    #[test]
    fn metadata_has_no_scatterbase_correspondence() {
        let r = GraphRegistry::embedded();
        let (g, slug) = r.lookup("metadata").expect("metadata is registered");
        assert_eq!(slug, None, "metadata is not a template");
        assert_eq!(
            g.scatterbase, None,
            "metadata corresponds to no Scatterbase graph"
        );
        assert_eq!(g.kind, Kind::Projection, "metadata is a projection");
        assert_eq!(g.history, None, "a projection has no history policy");
        assert_eq!(g.integrity, None, "a projection has no integrity policy");
        assert!(
            g.payload_types.is_empty(),
            "a projection has no payload types"
        );
    }

    /// Entity-source partitions: `source/{name}` is per-source with placeholder `{name}`, so a declared source instantiates to `source/lexemes` and an undeclared one is refused — "one `source/{name}` partition per entity source" (0028 §2).
    #[test]
    fn source_partition_is_per_source_and_instantiates_with_the_source_name() {
        let r = GraphRegistry::embedded();
        let (g, slug) = r
            .lookup("source/{name}")
            .expect("source/{{name}} is registered");
        assert_eq!(slug, None, "source/{{name}} is the template row itself");
        assert_eq!(g.per, Some(Per::Source), "source/{{name}} is per source");
        assert_eq!(g.instantiate("lexemes"), "source/lexemes");
        let (g, slug) = r.lookup("source/lexemes").unwrap();
        assert_eq!(g.name, "source/{name}");
        assert_eq!(slug, Some("lexemes"));
        assert!(r.lookup("source/").is_none(), "an empty slug is refused");
        assert!(
            r.lookup("source/a/b").is_none(),
            "a slug with a slash is refused"
        );
    }
}
