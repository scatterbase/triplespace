//! Uploading a file (`action=upload`; 0039 §17; 12 §3.1): the request, as a
//! `multipart/form-data` body carrying the bytes or naming a stashed upload, and what
//! the API answers: `result` `Success` with the file's `imageinfo`, or `Warnings` with
//! the `warnings` and the `filekey` to repeat the request with.

use axum::http::{HeaderValue, Method, StatusCode, header};
use serde_json::Value;

use crate::api::check;
use crate::{ApiRequest, Client, ClientError, Incoming, forward};

/// What to upload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadAsk {
    /// The file's name, with or without the `File:` prefix.
    pub filename: String,
    /// The bytes (`file`); `None` where `filekey` names an upload stashed before.
    pub file: Option<Vec<u8>>,
    /// The key of a stashed upload (`filekey`).
    pub filekey: Option<String>,
    /// The upload's comment.
    pub comment: String,
    /// The description page's text on a first upload; the comment where empty.
    pub text: String,
    /// Publish in spite of warnings (`ignorewarnings`).
    pub ignore_warnings: bool,
    /// Stash the bytes and publish nothing (`stash`).
    pub stash: bool,
    /// The CSRF token.
    pub token: String,
}

/// The multipart body of an ask, and its content type.
#[must_use]
pub fn multipart(ask: &UploadAsk) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "----triplespace-upload-8c1f4e2a7b9d";
    let mut body = Vec::new();
    let mut field = |name: &str, value: &str| {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    };
    field("token", &ask.token);
    field("filename", &ask.filename);
    if !ask.comment.is_empty() {
        field("comment", &ask.comment);
    }
    if !ask.text.is_empty() {
        field("text", &ask.text);
    }
    if let Some(key) = &ask.filekey {
        field("filekey", key);
    }
    if ask.ignore_warnings {
        field("ignorewarnings", "1");
    }
    if ask.stash {
        field("stash", "1");
    }
    if let Some(bytes) = &ask.file {
        let name = ask.filename.replace(['"', '\r', '\n'], "_");
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={BOUNDARY}"), body)
}

impl Client {
    /// `action=upload`: the API's `upload` object, or its refusal as its code and message.
    ///
    /// # Errors
    ///
    /// The API's refusal, or the API away or unreadable.
    pub async fn upload(&self, incoming: &Incoming, ask: &UploadAsk) -> Result<Value, ClientError> {
        let mut headers = forward::headers(incoming, self.transport());
        let (content_type, body) = multipart(ask);
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&content_type)
                .map_err(|e| ClientError::Unexpected(e.to_string()))?,
        );
        let r = self
            .transport()
            .send(ApiRequest {
                method: Method::POST,
                path_and_query: "/w/api.php?action=upload&format=json&formatversion=2".to_string(),
                headers,
                body,
                peer: incoming.peer,
            })
            .await
            .and_then(crate::transport::admitted)?;
        if r.status != StatusCode::OK {
            return Err(ClientError::Unexpected(format!("HTTP {}", r.status)));
        }
        Ok(check(&r)?["upload"].take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0039 §17: the body `action=upload` reads.
    #[test]
    fn the_body_carries_the_fields_and_the_file() {
        let (ct, body) = multipart(&UploadAsk {
            filename: "Logo.png".into(),
            file: Some(b"\x89PNG".to_vec()),
            comment: "why".into(),
            ignore_warnings: true,
            token: "t+\\".into(),
            ..UploadAsk::default()
        });
        assert!(ct.starts_with("multipart/form-data; boundary="));
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"token\"\r\n\r\nt+\\\r\n"));
        assert!(text.contains("name=\"filename\"\r\n\r\nLogo.png\r\n"));
        assert!(text.contains("name=\"ignorewarnings\"\r\n\r\n1\r\n"));
        assert!(!text.contains("name=\"stash\""));
        assert!(!text.contains("name=\"filekey\""));
        assert!(text.contains("name=\"file\"; filename=\"Logo.png\"\r\n"));
        assert!(text.ends_with("--\r\n"));
    }
}
