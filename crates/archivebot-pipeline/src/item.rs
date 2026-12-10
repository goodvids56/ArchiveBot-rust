//! A work item: one job as it moves through the pipeline.

use std::sync::Arc;

use archivebot::control::Control;
use serde_json::{Value, json};

/// Job and path data for one item.  Paths are kept as strings, as the
/// original pipeline built them by string interpolation.
#[derive(Debug, Default, Clone)]
pub struct ItemData {
    /// seesaw-style item id: UNIX time followed by 16 hex digits.
    pub item_id: String,
    /// Per-item scratch directory under the pipeline's data directory.
    pub data_dir: String,

    pub ident: Option<String>,
    pub log_key: Option<String>,
    pub fetch_depth: Option<String>,
    pub pipeline_id: Option<String>,
    pub queued_at: Option<String>,
    pub slug: Option<String>,
    pub started_by: Option<String>,
    pub started_in: Option<String>,
    pub url: String,
    pub url_file: Option<String>,
    pub grabber: Option<String>,
    pub user_agent: Option<String>,
    pub no_offsite_links: Option<String>,
    pub phantomjs_wait: Option<String>,
    pub phantomjs_scroll: Option<String>,
    pub no_phantomjs_smart_scroll: Option<String>,

    pub recursive: bool,
    pub depth: Option<String>,

    pub item_dir: String,
    pub warc_file_base: String,
    pub source_warc_file_prefix: String,
    pub source_info_file: String,
    pub cookie_jar: String,
    pub target_warc_file_prefix: String,
    pub target_info_file: String,
    pub source_url_file: Option<String>,
    pub target_url_file: Option<String>,

    pub aborted: bool,
    pub info: Value,
    pub target_warc_files: Vec<String>,
    pub all_target_files: Vec<String>,
}

/// A string option counts as set if it is present and non-empty (Python
/// truthiness).
pub fn set(v: &Option<String>) -> bool {
    v.as_deref().is_some_and(|s| !s.is_empty())
}

impl ItemData {
    pub fn set_target_paths(&mut self) {
        self.target_warc_file_prefix = format!("{}/{}", self.data_dir, self.warc_file_base);
        self.target_info_file = format!("{}/{}.json", self.data_dir, self.warc_file_base);
    }

    /// The job info document.  Its fields are an externally visible
    /// interface: adding fields is fine, changing them is not.
    pub fn info_doc(&self) -> Value {
        json!({
            "aborted": self.aborted,
            "fetch_depth": self.fetch_depth,
            "pipeline_id": self.pipeline_id,
            "queued_at": self.queued_at,
            "started_by": self.started_by,
            "started_in": self.started_in,
            "url": self.url,
            "url_file": self.url_file,
        })
    }

    pub fn description(&self) -> String {
        match &self.ident {
            Some(i) => format!("Item {i}"),
            None => format!("Item {}", self.item_id),
        }
    }
}

/// An item plus its log, which goes to the console and, once the item has a
/// job, to the job's log on the control node (shown on the dashboard).
pub struct Item {
    pub data: ItemData,
    control: Arc<Control>,
    last_output_ended_line: std::sync::atomic::AtomicBool,
}

impl Item {
    pub fn new(data: ItemData, control: Arc<Control>) -> Self {
        Item {
            data,
            control,
            last_output_ended_line: true.into(),
        }
    }

    /// Logs a complete line.
    pub async fn log(&self, text: impl Into<String>) {
        let mut text = text.into();
        let ended = self
            .last_output_ended_line
            .load(std::sync::atomic::Ordering::Relaxed);
        if !text.is_empty() {
            if !text.starts_with('\n') && !ended {
                text.insert(0, '\n');
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
        }
        self.output(text).await;
    }

    /// Logs raw output (e.g. from a subprocess), which need not be a line.
    pub async fn output(&self, text: String) {
        if text.is_empty() {
            return;
        }
        self.last_output_ended_line
            .store(text.ends_with('\n'), std::sync::atomic::Ordering::Relaxed);
        {
            use std::io::Write;
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes());
            let _ = out.flush();
        }
        if let (Some(ident), Some(log_key)) = (&self.data.ident, &self.data.log_key) {
            let packet = json!({
                "type": "stdout",
                "ts": archivebot::unix_time() as i64,
                "message": text,
            });
            self.control.log(&packet, ident, log_key).await;
        }
    }
}
