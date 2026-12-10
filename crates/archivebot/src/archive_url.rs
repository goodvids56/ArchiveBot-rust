//! A pointer to a WARC produced by an ArchiveBot job.

use serde_json::{Value, json};
use uuid::Uuid;

use crate::ruby::{value_to_i, value_to_s};

/// Namespace for archive URL UUIDs (ArchiveBot v0).
pub const ARCHIVEBOT_V0_NAMESPACE: Uuid = uuid::uuid!("7eb4872c-d60d-4a08-a4c9-53a85dd345fa");

#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveUrl {
    /// The job's URL.  Required; with `queued_at` it identifies the job.
    pub url: Option<Value>,
    /// When the job was queued, as a UNIX timestamp.  Required.
    pub queued_at: Option<Value>,
    /// Direct link to the WARC.  Required.
    pub archive_url: Option<String>,
    /// The job ident.  Optional: older WARCs do not record it.
    pub ident: Option<Value>,
    /// Size of the WARC in bytes.  Optional.
    pub file_size: Option<Value>,
}

fn present(v: &Option<Value>) -> bool {
    !matches!(v, None | Some(Value::Null) | Some(Value::Bool(false)))
}

impl ArchiveUrl {
    /// A v5 UUID of url, queued_at and archive_url.
    pub fn uuid(&self) -> Uuid {
        let name = format!(
            "{}{}{}",
            value_to_s(self.url.as_ref()),
            value_to_s(self.queued_at.as_ref()),
            self.archive_url.as_deref().unwrap_or("")
        );
        Uuid::new_v5(&ARCHIVEBOT_V0_NAMESPACE, name.as_bytes())
    }

    pub fn is_valid(&self) -> bool {
        present(&self.url) && present(&self.queued_at) && self.archive_url.is_some()
    }

    pub fn as_json(&self) -> Value {
        json!({
            "url": self.url,
            "queued_at": value_to_i(self.queued_at.as_ref()),
            "ident": self.ident,
            "file_size": value_to_i(self.file_size.as_ref()),
            "type": "archive_url",
            "archive_url": self.archive_url,
        })
    }
}
