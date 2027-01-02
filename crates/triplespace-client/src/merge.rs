//! Making two items one (`Special:MergeItems`) and an ID stand for another
//! (`Special:RedirectEntity`; 21 §3.1), through `wbmergeitems` and `wbcreateredirect`, the
//! modules every other client uses.

use serde_json::Value;

use crate::forward::Incoming;
use crate::settings::Saved;
use crate::transport::ClientError;
use crate::{Client, api};

/// What the merge form asks for.
#[derive(Debug, Clone, Copy)]
pub struct MergeForm<'a> {
    /// The item to merge.
    pub from: &'a str,
    /// The item it is merged into.
    pub to: &'a str,
    /// The kinds of conflict to merge past: `description`, `sitelink`, `statement`.
    pub ignore: &'a [String],
    /// The edit summary.
    pub summary: &'a str,
    /// Whether two items of two namespaces may be linked instead (18 §2.5). Without it they
    /// are refused, with [`CROSS_NAMESPACE`].
    pub link: bool,
}

/// The code of the refusal of a merge across namespaces.
pub const CROSS_NAMESPACE: &str = "ts-cross-namespace-merge";

/// How a merge went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// The source is a redirect to the target.
    Redirected,
    /// What could move has moved; the source kept what it was asked to keep.
    Kept,
    /// The two are linked as the same thing.
    Linked {
        /// Whether the link is held, and has no effect yet (04 §4.11).
        held: bool,
    },
    /// Refused, and nothing written.
    Refused {
        /// The API's code.
        code: String,
        /// Why.
        message: String,
        /// The kind of conflict in the way, which the form may ask to merge past.
        conflict: Option<String>,
    },
}

/// What `wbmergeitems` answered.
fn outcome(answer: &Value) -> MergeOutcome {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    if let Some(e) = answer.get("error") {
        return MergeOutcome::Refused {
            code: text(&e["code"]),
            message: text(&e["info"]),
            conflict: e["conflict"]["kind"].as_str().map(str::to_string),
        };
    }
    match (&answer["redirected"], answer["ts-link"].as_str()) {
        (_, Some(link)) => MergeOutcome::Linked {
            held: link == "held",
        },
        (redirected, None) if redirected.as_u64() == Some(1) => MergeOutcome::Redirected,
        _ => MergeOutcome::Kept,
    }
}

impl Client {
    /// `action=wbmergeitems`, with the viewer's cookie and CSRF token.
    ///
    /// # Errors
    ///
    /// The API away or unreadable; its refusal is [`MergeOutcome::Refused`].
    pub async fn merge_items(
        &self,
        incoming: &Incoming,
        form: &MergeForm<'_>,
        token: &str,
    ) -> Result<MergeOutcome, ClientError> {
        let ignore = form.ignore.join("|");
        let mut fields = vec![
            ("action", "wbmergeitems"),
            ("format", "json"),
            ("formatversion", "2"),
            ("fromid", form.from),
            ("toid", form.to),
            ("ignoreconflicts", &ignore),
            ("summary", form.summary),
            ("token", token),
        ];
        if !form.link {
            fields.push(("ts-nolink", "1"));
        }
        let r = self.post_form(incoming, "/w/api.php", &fields).await?;
        Ok(outcome(&api::body(&r)?))
    }

    /// `action=wbcreateredirect`, likewise.
    ///
    /// # Errors
    ///
    /// The API away or unreadable.
    pub async fn create_redirect(
        &self,
        incoming: &Incoming,
        from: &str,
        to: &str,
        summary: &str,
        token: &str,
    ) -> Result<Saved<Value>, ClientError> {
        self.action(
            incoming,
            &[
                ("action", "wbcreateredirect"),
                ("from", from),
                ("to", to),
                ("summary", summary),
                ("token", token),
            ],
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 18 §2.5: what became of the two items is read from the answer, not from what was asked.
    #[test]
    fn how_a_merge_went() {
        let of = |v: Value| outcome(&v);
        assert_eq!(
            of(json!({"success": 1, "redirected": 1})),
            MergeOutcome::Redirected
        );
        assert_eq!(
            of(json!({"success": 1, "redirected": 0})),
            MergeOutcome::Kept
        );
        for (link, held) in [("active", false), ("held", true)] {
            assert_eq!(
                of(json!({"success": 1, "redirected": 0, "ts-link": link})),
                MergeOutcome::Linked { held }
            );
        }
        assert_eq!(
            of(
                json!({"error": {"code": "failed-modify", "info": "Conflicting descriptions for language en.",
                "conflict": {"kind": "description", "on": "en"}}})
            ),
            MergeOutcome::Refused {
                code: "failed-modify".into(),
                message: "Conflicting descriptions for language en.".into(),
                conflict: Some("description".into()),
            }
        );
    }
}
