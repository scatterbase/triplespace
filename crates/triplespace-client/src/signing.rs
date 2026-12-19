//! Signing a write (01 §2.4; 07 §5.4; 0015 §1; 0024 §4): a subsidiary's Ed25519 key, the
//! signature over the content and comment parts of the record a write appends, the
//! operator's routes that register and revoke the public half, and an entity write that
//! carries its signatures.
//!
//! The signature is over `H(0x05 ‖ H(0x03 ‖ content) ‖ H(0x03 ‖ comment))`, the two
//! parts being canonical CBOR: the content is the change set's operation as JSON, mapped
//! to CBOR structurally (01 §3.2), and the comment is the edit summary as a text string,
//! or null where there is none. The server verifies against the bytes it is about to
//! append and fills nothing in, so the operation signed has to be the one the write
//! becomes: statements carry their IDs, snaks their datatypes, and the entity its ID. A
//! refusal names the bytes the server would have appended ([`Expected`]), for a client to
//! compare with what it signed.
//!
//! The private half stays with the caller: [`Signer`] holds it, never sends it, and does
//! not print it.

use axum::http::Method;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer as _, SigningKey};
use scatter_log::cbor::Value as Cbor;
use scatter_log::hash::signature_preimage;
use serde_json::{Value, json};

use crate::subsidiaries::{SubsidiaryOutcome, outcome, query, segment};
use crate::{Client, ClientError, Incoming};

const REST: &str = "/w/rest.php/triplespace/v0";

/// The one algorithm.
pub const ED25519: &str = "ed25519";

/// A subsidiary's signing key.
pub struct Signer {
    key: SigningKey,
    key_id: String,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signer")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

/// A signature over one record's content and comment, as a write submits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteSignature {
    /// The key ID.
    pub key: String,
    /// The signature.
    pub sig: [u8; 64],
}

impl WriteSignature {
    /// `{"key", "alg", "sig"}`, the signature in base64: the shape the record route
    /// returns it in.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({"key": self.key, "alg": ED25519, "sig": B64.encode(self.sig)})
    }

    /// The `ts-signature` parameter for a write's records, in the order the write appends
    /// them: one signature, or an array of them.
    #[must_use]
    pub fn param(signatures: &[Self]) -> String {
        match signatures {
            [one] => one.to_json().to_string(),
            many => Value::Array(many.iter().map(Self::to_json).collect()).to_string(),
        }
    }
}

/// The canonical bytes of a record's content and comment parts, as a refusal names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    /// The content part.
    pub content: Vec<u8>,
    /// The comment part.
    pub comment: Vec<u8>,
}

/// A signed write the API refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The code: `ts-bad-signature`, `ts-signature-required`, or any other of the module.
    pub code: String,
    /// The message.
    pub info: String,
    /// For `ts-bad-signature` at the append: the parts the signature had to cover.
    pub expected: Option<Expected>,
}

impl Signer {
    /// The key whose 32-byte seed this is.
    #[must_use]
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let key = SigningKey::from_bytes(seed);
        let key_id = scatter_zbase32::key_id(&key.verifying_key().to_bytes());
        Self { key, key_id }
    }

    /// The key ID: z-base-32 of the SHA-256 of the public key.
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// The public key, which is what is registered.
    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }

    /// Signs a record whose content and comment parts are these canonical bytes.
    #[must_use]
    pub fn sign_parts(&self, content: &[u8], comment: &[u8]) -> WriteSignature {
        WriteSignature {
            key: self.key_id.clone(),
            sig: self
                .key
                .sign(&signature_preimage(content, comment))
                .to_bytes(),
        }
    }

    /// Signs a record whose content is `content`, a change set's operation as JSON, and
    /// whose comment is `summary`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Unexpected`] for content canonical CBOR cannot carry.
    pub fn sign(
        &self,
        content: &Value,
        summary: Option<&str>,
    ) -> Result<WriteSignature, ClientError> {
        let (content, comment) = parts(content, summary)?;
        Ok(self.sign_parts(&content, &comment))
    }
}

/// The canonical bytes of a content part given as JSON and of a comment part: what
/// [`Signer::sign`] signs, and what [`Expected`] is compared with.
///
/// # Errors
///
/// [`ClientError::Unexpected`] for content canonical CBOR cannot carry.
pub fn parts(content: &Value, summary: Option<&str>) -> Result<(Vec<u8>, Vec<u8>), ClientError> {
    let encode = |v: &Cbor| {
        scatter_log::cbor::encode(v).map_err(|e| ClientError::Unexpected(format!("signing: {e}")))
    };
    Ok((
        encode(&Cbor::from_json(content))?,
        encode(&summary.map_or(Cbor::Null, Cbor::text))?,
    ))
}

fn refused(body: &Value) -> Refused {
    let error = &body["error"];
    let bytes = |k: &str| {
        error["expected"][k]
            .as_str()
            .and_then(|t| B64.decode(t).ok())
    };
    Refused {
        code: error["code"].as_str().unwrap_or("internal").to_string(),
        info: error["info"].as_str().unwrap_or_default().to_string(),
        expected: bytes("content")
            .zip(bytes("comment"))
            .map(|(content, comment)| Expected { content, comment }),
    }
}

impl Client {
    /// `GET /account/subsidiaries/{name}/signing-keys`: the subsidiary's signing keys,
    /// revoked ones included.
    ///
    /// # Errors
    ///
    /// The API away or unreadable.
    pub async fn signing_keys(
        &self,
        incoming: &Incoming,
        name: &str,
    ) -> Result<SubsidiaryOutcome, ClientError> {
        let r = self
            .get(
                incoming,
                &format!("{REST}/account/subsidiaries/{}/signing-keys", segment(name)),
            )
            .await?;
        Ok(outcome(&r))
    }

    /// `POST /account/subsidiaries/{name}/signing-keys`: registers a public key for the
    /// subsidiary, valid from now and for `expires_days` where given.
    ///
    /// # Errors
    ///
    /// The API away or unreadable.
    pub async fn register_signing_key(
        &self,
        incoming: &Incoming,
        name: &str,
        public_key: &[u8; 32],
        expires_days: Option<u64>,
        token: &str,
    ) -> Result<SubsidiaryOutcome, ClientError> {
        let r = self
            .send_json(
                incoming,
                Method::POST,
                &format!("{REST}/account/subsidiaries/{}/signing-keys", segment(name)),
                &json!({
                    "public_key": B64.encode(public_key),
                    "expires_days": expires_days,
                    "token": token,
                }),
            )
            .await?;
        Ok(outcome(&r))
    }

    /// `DELETE /account/subsidiaries/{name}/signing-keys?key_id=…&token=…`.
    ///
    /// # Errors
    ///
    /// The API away or unreadable.
    pub async fn revoke_signing_key(
        &self,
        incoming: &Incoming,
        name: &str,
        key_id: &str,
        token: &str,
    ) -> Result<SubsidiaryOutcome, ClientError> {
        let r = self
            .send_json(
                incoming,
                Method::DELETE,
                &format!(
                    "{REST}/account/subsidiaries/{}/signing-keys?key_id={}&token={}",
                    segment(name),
                    query(key_id),
                    query(token)
                ),
                &Value::Null,
            )
            .await?;
        Ok(outcome(&r))
    }

    /// `action=wbeditentity&id={id}` with `data` and `summary`, carrying `signatures` as
    /// `ts-signature`: one for each record the edit appends, in order. The answer is the
    /// module's, or its refusal.
    ///
    /// # Errors
    ///
    /// The API away or unreadable.
    #[allow(clippy::too_many_arguments)]
    pub async fn edit_entity_signed(
        &self,
        incoming: &Incoming,
        id: &str,
        data: &Value,
        summary: Option<&str>,
        signatures: &[WriteSignature],
        token: &str,
    ) -> Result<Result<Value, Refused>, ClientError> {
        self.write_entity_signed(incoming, None, id, data, summary, signatures, token)
            .await
    }

    /// `action=wbeditentity&new={kind}&id={id}`: a signed create under an ID the caller
    /// holds (07 §5.4), such as an award under its request's ID (25 §4.3). The answer is
    /// the module's, or its refusal.
    ///
    /// # Errors
    ///
    /// The API away or unreadable.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_entity_signed(
        &self,
        incoming: &Incoming,
        kind: &str,
        id: &str,
        data: &Value,
        summary: Option<&str>,
        signatures: &[WriteSignature],
        token: &str,
    ) -> Result<Result<Value, Refused>, ClientError> {
        self.write_entity_signed(incoming, Some(kind), id, data, summary, signatures, token)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_entity_signed(
        &self,
        incoming: &Incoming,
        new: Option<&str>,
        id: &str,
        data: &Value,
        summary: Option<&str>,
        signatures: &[WriteSignature],
        token: &str,
    ) -> Result<Result<Value, Refused>, ClientError> {
        let data = data.to_string();
        let signature = WriteSignature::param(signatures);
        let mut form = vec![
            ("action", "wbeditentity"),
            ("format", "json"),
            ("formatversion", "2"),
            ("id", id),
            ("data", data.as_str()),
            ("ts-signature", signature.as_str()),
            ("token", token),
        ];
        if let Some(s) = summary {
            form.push(("summary", s));
        }
        if let Some(kind) = new {
            form.push(("new", kind));
        }
        let r = self.post_form(incoming, "/w/api.php", &form).await?;
        let body: Value = serde_json::from_slice(&r.body)
            .map_err(|e| ClientError::Unexpected(format!("wbeditentity: {e}")))?;
        Ok(if body.get("error").is_some() {
            Err(refused(&body))
        } else {
            Ok(body)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 01 §2.4; 0015 §1: the signature verifies over the `0x05` preimage of the canonical
    /// parts, under the key the ID names.
    #[test]
    fn a_signature_is_over_the_preimage_of_the_canonical_parts() {
        use ed25519_dalek::Verifier as _;
        let signer = Signer::from_seed(&[9; 32]);
        assert_eq!(signer.key_id().len(), 52);
        let content = json!({"op": "add", "id": "Q1", "labels": {"en": "x"}});
        let signature = signer.sign(&content, Some("why")).unwrap();
        let (c, m) = parts(&content, Some("why")).unwrap();
        // Canonical: the keys of a map are ordered whatever order the JSON gave them in.
        let reordered = json!({"labels": {"en": "x"}, "id": "Q1", "op": "add"});
        assert_eq!(parts(&reordered, Some("why")).unwrap().0, c);
        // No summary is a null comment, not an empty text.
        assert_eq!(parts(&content, None).unwrap().1, vec![0xf6]);
        let key = ed25519_dalek::VerifyingKey::from_bytes(&signer.public_key()).unwrap();
        let sig = ed25519_dalek::Signature::from_bytes(&signature.sig);
        key.verify(&signature_preimage(&c, &m), &sig).unwrap();
        assert!(key.verify(&signature_preimage(&c, b"\xf6"), &sig).is_err());
        assert_eq!(signature.key, signer.key_id());
        assert!(!format!("{signer:?}").contains("key:"));
    }

    /// 07 §5.4: one signature is an object, several an array, in the record route's shape.
    #[test]
    fn the_parameter_is_one_signature_or_an_array() {
        let signer = Signer::from_seed(&[3; 32]);
        let s = signer.sign_parts(b"\xa0", b"\xf6");
        let one: Value =
            serde_json::from_str(&WriteSignature::param(std::slice::from_ref(&s))).unwrap();
        assert_eq!(one["alg"], "ed25519");
        assert_eq!(one["key"], signer.key_id());
        assert_eq!(B64.decode(one["sig"].as_str().unwrap()).unwrap().len(), 64);
        let two: Value = serde_json::from_str(&WriteSignature::param(&[s.clone(), s])).unwrap();
        assert_eq!(two.as_array().unwrap().len(), 2);
    }
}
