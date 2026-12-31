//! `GET /nuke/preview` and `POST /nuke` (0047 §7; 18 §3.2; 21 §4.1): what an account or
//! a change tag did, by kind, and the job that undoes the selection.

use axum::http::Method;
use serde::Deserialize;
use serde_json::Value;

use crate::settings::{BASE, Saved, saved};
use crate::transport::ClientError;
use crate::{Client, Incoming};

/// What to list: the target and the filters, as the form holds them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NukeAsk {
    /// An account, by user name or actor key.
    pub target: String,
    /// A change tag, in place of an account.
    pub tag: String,
    /// Whether the account's subsidiaries go with it.
    pub subsidiaries: bool,
    /// The start of the window, a timestamp; empty for the default.
    pub from: String,
    /// The end of the window; empty for none.
    pub until: String,
    /// A `LIKE` pattern on titles.
    pub pattern: String,
    /// A namespace number.
    pub namespace: String,
}

/// What the job does besides its groups (21 §4.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NukeOptions {
    /// A deleted page's talk page goes with it.
    pub deletetalk: bool,
    /// The edit summaries of the target's records are hidden; needs `deleterevision`.
    pub hide_summaries: bool,
}

impl NukeAsk {
    /// The fields that are set, by name.
    fn fields(&self) -> Vec<(&'static str, &str)> {
        let mut out: Vec<(&'static str, &str)> = [
            ("target", self.target.as_str()),
            ("tag", self.tag.as_str()),
            ("from", self.from.as_str()),
            ("until", self.until.as_str()),
            ("pattern", self.pattern.as_str()),
            ("namespace", self.namespace.as_str()),
        ]
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .collect();
        if !self.subsidiaries {
            out.push(("subsidiaries", "0"));
        }
        out
    }
}

/// One thing the target did.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NukeCandidate {
    /// Its name in a selection.
    pub id: String,
    /// `created-page`, `created-thread`, `created-entity`, `edited-page`, `edited-entity`
    /// or `post`.
    pub group: String,
    /// Its title.
    pub title: String,
    /// How many of the target's records it stands for.
    #[serde(default)]
    pub records: u64,
    /// Why it will be left alone, where it will.
    #[serde(default)]
    pub left: Option<String>,
}

/// `GET /nuke/preview`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NukePreview {
    /// The target as it was named.
    pub named: String,
    /// Candidates above which the job asks for the name again.
    #[serde(default)]
    pub confirm_threshold: u64,
    /// How many candidates would be acted on.
    #[serde(default)]
    pub actionable: u64,
    /// The candidates, in the order of their groups.
    #[serde(default)]
    pub candidates: Vec<NukeCandidate>,
}

impl Client {
    /// `GET /nuke/preview`.
    ///
    /// # Errors
    ///
    /// The API away or unreadable; a refusal (no such user, no right) is in the `Saved`.
    pub async fn nuke_preview(
        &self,
        incoming: &Incoming,
        ask: &NukeAsk,
    ) -> Result<Saved<NukePreview>, ClientError> {
        let mut path = format!("{BASE}/nuke/preview?");
        for (i, (name, value)) in ask.fields().into_iter().enumerate() {
            if i > 0 {
                path.push('&');
            }
            path.push_str(name);
            path.push('=');
            path.extend(url::form_urlencoded::byte_serialize(
                value.trim().as_bytes(),
            ));
        }
        let r = self.get(incoming, &path).await?;
        saved(&r, "nuke preview")
    }

    /// `POST /nuke`: the job queued, `job` in the answer.
    ///
    /// # Errors
    ///
    /// The API away or unreadable; a refusal is in the `Saved`.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_nuke(
        &self,
        incoming: &Incoming,
        ask: &NukeAsk,
        options: NukeOptions,
        select: &[String],
        reason: &str,
        confirm: &str,
        token: &str,
    ) -> Result<Saved<Value>, ClientError> {
        let mut body = serde_json::Map::new();
        for (name, value) in ask.fields() {
            body.insert(name.into(), value.trim().into());
        }
        body.insert("select".into(), serde_json::json!(select));
        body.insert("reason".into(), reason.into());
        if options.deletetalk {
            body.insert("deletetalk".into(), true.into());
        }
        if options.hide_summaries {
            body.insert("hide_summaries".into(), true.into());
        }
        if !confirm.trim().is_empty() {
            body.insert("confirm".into(), confirm.trim().into());
        }
        body.insert("token".into(), token.into());
        let r = self
            .send_json(
                incoming,
                Method::POST,
                &format!("{BASE}/nuke"),
                &Value::Object(body),
            )
            .await?;
        saved(&r, "nuke")
    }
}
