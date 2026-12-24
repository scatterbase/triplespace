//! `GET /jobs` and `GET /jobs/{id}` (0104 §6; 18 §3.2): the tenant's jobs, running and
//! recent, and one job, as `Special:Jobs` and `Special:Jobs/{id}` read them (0010 §9).

use axum::http::Method;
use serde::Deserialize;
use serde_json::Value;

use crate::api::{CacheInfo, Fetched};
use crate::settings::{BASE, Saved, read, saved};
use crate::transport::ClientError;
use crate::{Client, Incoming};

/// An actor as the REST API writes one (09 §9.9): its key and its name. The API writes
/// `null` for an actor hidden from the reader, which a field of `Option<ActorRef>` reads
/// as `None`. A bare string is read as a key with no name, as answers recorded before
/// 0128 A8 wrote a revision's author.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActorRef {
    /// The key.
    pub key: String,
    /// The name, where the actor has one.
    pub name: Option<String>,
}

impl ActorRef {
    /// What to show for the actor: its name, else its key.
    #[must_use]
    pub fn shown(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.key)
    }
}

impl<'de> Deserialize<'de> for ActorRef {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Form {
            Key(String),
            Both {
                #[serde(default)]
                key: String,
                #[serde(default)]
                name: Option<String>,
            },
        }
        Ok(match Form::deserialize(d)? {
            Form::Key(key) => Self { key, name: None },
            Form::Both { key, name } => Self { key, name },
        })
    }
}

/// A job's actor.
pub type JobActor = ActorRef;

/// One reject.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct JobReject {
    /// The line in the batch.
    #[serde(default)]
    pub line: u64,
    /// The match key, where the operation had one.
    #[serde(default)]
    pub r#match: Option<Value>,
    /// Why.
    #[serde(default)]
    pub reason: String,
}

/// A job, as the API shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct JobInfo {
    /// The job ID.
    pub id: u64,
    /// `queued`, `running`, `finished`, `failed`, `interrupted`, `reverted`, …
    pub status: String,
    /// The mode.
    #[serde(default)]
    pub mode: Option<String>,
    /// A queued job's kind.
    #[serde(default)]
    pub kind: Option<String>,
    /// The source.
    #[serde(default)]
    pub source: Option<String>,
    /// The source version.
    #[serde(default)]
    pub version: Option<String>,
    /// The adapter version.
    #[serde(default)]
    pub adapter: Option<String>,
    /// The graph written.
    #[serde(default)]
    pub graph: Option<String>,
    /// The parameters.
    #[serde(default)]
    pub params: Value,
    /// The account it runs as; `None` where its name is hidden from the reader, who is
    /// then given no key either (09 §9.9).
    #[serde(default)]
    pub actor: Option<JobActor>,
    /// The account it ran for, as the reader may see them.
    #[serde(default)]
    pub requested_by: Option<ActorRef>,
    /// When it was submitted, ISO 8601 (a queued job).
    #[serde(default)]
    pub submitted: Option<String>,
    /// When it started, ISO 8601.
    #[serde(default)]
    pub started: Option<String>,
    /// When it ended, ISO 8601.
    #[serde(default)]
    pub finished: Option<String>,
    /// A finished job's counts.
    #[serde(default)]
    pub counts: Option<Value>,
    /// The checkpoint's tree size.
    #[serde(default)]
    pub checkpoint_size: Option<u64>,
    /// A failed job's error.
    #[serde(default)]
    pub error: Option<String>,
    /// The job that found an interrupted one dead.
    #[serde(default)]
    pub interrupted_by: Option<u64>,
    /// A queued job's place in the queue.
    #[serde(default)]
    pub position: Option<u64>,
    /// A running job's progress.
    #[serde(default)]
    pub progress: Option<Value>,
    /// How many times a runner has claimed it.
    #[serde(default)]
    pub attempts: Option<u32>,
    /// The first rejects (`GET /jobs/{id}`).
    #[serde(default)]
    pub rejects: Vec<JobReject>,
    /// A batch's hash (0104 §1).
    #[serde(default)]
    pub batch: Option<String>,
    /// The operator a batch is keyed by, as the reader may see them.
    #[serde(default)]
    pub operator: Option<ActorRef>,
    /// A rejected job's reason.
    #[serde(default)]
    pub reason: Option<String>,
    /// The revert a rejection started.
    #[serde(default)]
    pub revert: Option<u64>,
    /// The revert job that reverted this one.
    #[serde(default)]
    pub reverted_by: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct Listing {
    jobs: Vec<JobInfo>,
}

impl Client {
    /// `GET /jobs`, narrowed to a status when one is given.
    ///
    /// # Errors
    ///
    /// The API's refusal, or the API away or unreadable.
    pub async fn jobs(
        &self,
        incoming: &Incoming,
        status: Option<&str>,
    ) -> Result<Fetched<Vec<JobInfo>>, ClientError> {
        let mut path = format!("{BASE}/jobs");
        if let Some(s) = status {
            path.push_str("?status=");
            path.extend(url::form_urlencoded::byte_serialize(s.as_bytes()));
        }
        let r = self.get(incoming, &path).await?;
        let listing: Listing = read(&r, "jobs")?;
        Ok(Fetched {
            value: listing.jobs,
            cache: CacheInfo::of(&r),
        })
    }

    /// `GET /jobs/{id}`.
    ///
    /// # Errors
    ///
    /// `job-not-found`, or the API away or unreadable.
    pub async fn job(&self, incoming: &Incoming, id: u64) -> Result<Fetched<JobInfo>, ClientError> {
        let r = self.get(incoming, &format!("{BASE}/jobs/{id}")).await?;
        Ok(Fetched {
            value: read(&r, "job")?,
            cache: CacheInfo::of(&r),
        })
    }
}

/// What `POST /jobs/{id}/reject` takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RejectAsk {
    /// The reason.
    pub reason: String,
    /// Also queue a revert.
    pub revert: bool,
    /// The CSRF token.
    pub token: String,
}

impl Client {
    /// `POST /jobs/{id}/reject` (0104 §2).
    ///
    /// # Errors
    ///
    /// The API away or unreadable; a refusal is in the `Saved`.
    pub async fn reject_job(
        &self,
        incoming: &Incoming,
        id: u64,
        ask: &RejectAsk,
    ) -> Result<Saved<Value>, ClientError> {
        let r = self
            .send_json(
                incoming,
                Method::POST,
                &format!("{BASE}/jobs/{id}/reject"),
                &serde_json::json!({"reason": ask.reason, "revert": ask.revert, "token": ask.token}),
            )
            .await?;
        saved(&r, "reject")
    }

    /// `POST /jobs/{id}/revert` (0104 §3): the revert job queued, `job` in the answer.
    ///
    /// # Errors
    ///
    /// The API away or unreadable; a refusal is in the `Saved`.
    pub async fn revert_job(
        &self,
        incoming: &Incoming,
        id: u64,
        reason: &str,
        token: &str,
    ) -> Result<Saved<Value>, ClientError> {
        let r = self
            .send_json(
                incoming,
                Method::POST,
                &format!("{BASE}/jobs/{id}/revert"),
                &serde_json::json!({"reason": reason, "token": token}),
            )
            .await?;
        saved(&r, "revert")
    }

    /// `POST /jobs/{id}/close` (0104 §1).
    ///
    /// # Errors
    ///
    /// The API away or unreadable; a refusal is in the `Saved`.
    pub async fn close_job(
        &self,
        incoming: &Incoming,
        id: u64,
        token: &str,
    ) -> Result<Saved<Value>, ClientError> {
        let r = self
            .send_json(
                incoming,
                Method::POST,
                &format!("{BASE}/jobs/{id}/close"),
                &serde_json::json!({"token": token}),
            )
            .await?;
        saved(&r, "close")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0128 §1, A8; 09 §9.9: an actor is an object of its key and name, `null` when hidden,
    // and a bare string is read as a key.
    #[test]
    fn an_actor_reads_in_both_forms() {
        let read = |v: serde_json::Value| serde_json::from_value::<Option<ActorRef>>(v).unwrap();
        let named = read(serde_json::json!({"key": "lb:7", "name": "Alice"})).unwrap();
        assert_eq!(named.shown(), "Alice");
        assert_eq!(named.key, "lb:7");
        let keyed = read(serde_json::json!("lb:7")).unwrap();
        assert_eq!((keyed.shown(), keyed.name.as_deref()), ("lb:7", None));
        assert_eq!(read(serde_json::Value::Null), None);
    }
}
