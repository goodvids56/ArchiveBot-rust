//! The parts of ArchiveBot that run inside wpull.
//!
//! wpull loads Python hook and plugin scripts; ArchiveBot's are thin shims
//! (`pipeline/wpull_hooks.py`, `pipeline/wpull_plugin.py`) over this crate,
//! which is built as the `archivebot_wpull` Python extension module with the
//! `python` feature.  Everything is implemented, and testable, in plain Rust:
//! see [`Hooks`] and [`DupeSpotter`].

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::Context;
use archivebot::SharedConfig;
use archivebot::control::Control;
use archivebot::settings::{Settings, SettingsListener};
use dupespotter::{DupesDb, DupesInMemory, DupesOnDisk};
use rand::Rng;
use regex::Regex;
use serde_json::json;

#[cfg(feature = "python")]
mod python;

/// What wpull should do after a hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Normal,
    Finish,
    Stop,
}

impl Action {
    /// The name of the matching `wpull_hook.actions` constant.
    pub fn name(self) -> &'static str {
        match self {
            Action::Normal => "NORMAL",
            Action::Finish => "FINISH",
            Action::Stop => "STOP",
        }
    }
}

/// The fields of wpull's `record_info` that ignore patterns use.
#[derive(Debug, Clone, Default)]
pub struct RecordInfo {
    pub level: Option<i64>,
    pub url: Option<String>,
    pub top_url: Option<String>,
}

/// The result of a hook: what to do, and lines to print.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome<T> {
    pub value: T,
    /// Lines for wpull's console and log.
    pub messages: Vec<String>,
    /// Set when the job's concurrency setting changed.
    pub concurrency: Option<i64>,
}

impl<T> Outcome<T> {
    fn new(value: T) -> Self {
        Outcome {
            value,
            messages: Vec::new(),
            concurrency: None,
        }
    }
}

pub fn is_error(statcode: i64, err: &str) -> bool {
    statcode >= 500 || err != "OK"
}

pub fn is_warning(statcode: i64, _err: &str) -> bool {
    (400..500).contains(&statcode)
}

/// The hooks for one job.
pub struct Hooks {
    rt: tokio::runtime::Runtime,
    control: Arc<Control>,
    settings: Arc<Settings>,
    listener: SettingsListener,
    ident: String,
    log_key: String,
    last_age: AtomicI64,
    icy_field: Regex,
    icy_server: Regex,
}

impl Hooks {
    /// Sets up hooks from `ITEM_IDENT`, `LOG_KEY` and `REDIS_URL`.
    pub fn from_env() -> anyhow::Result<Self> {
        let var = |k: &str| std::env::var(k).with_context(|| format!("{k} not set"));
        Hooks::new(&var("REDIS_URL")?, &var("ITEM_IDENT")?, &var("LOG_KEY")?)
    }

    pub fn new(redis_url: &str, ident: &str, log_key: &str) -> anyhow::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let shared = SharedConfig::get();
        let control = Arc::new(rt.block_on(Control::connect(
            redis_url,
            shared.log_channel(),
            shared.pipeline_channel(),
        ))?);
        let settings = Arc::new(Settings::new());
        let listener = SettingsListener::new(
            redis_url,
            settings.clone(),
            control.clone(),
            ident,
            rt.handle().clone(),
        );
        listener.start();
        Ok(Hooks {
            rt,
            control,
            settings,
            listener,
            ident: ident.to_string(),
            log_key: log_key.to_string(),
            last_age: AtomicI64::new(0),
            icy_field: Regex::new("^(?:Icy-|Ice-|X-Audiocast-)").unwrap(),
            icy_server: Regex::new("(?i)^icecast").unwrap(),
        })
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    fn log_packet(&self, packet: serde_json::Value) {
        self.rt
            .block_on(self.control.log(&packet, &self.ident, &self.log_key));
    }

    /// Reports an ignored URL (unless reports are suppressed) and returns the
    /// line for wpull's log.
    fn maybe_log_ignore(&self, url: &str, pattern: &str) -> String {
        if !self.settings.suppress_ignore_reports() {
            self.log_packet(json!({
                "ts": archivebot::unix_time(),
                "url": url,
                "pattern": pattern,
                "type": "ignore",
            }));
        }
        format!("Ignore {url} using pattern {pattern}")
    }

    /// `accept_url`: drops `data:` URLs and URLs matching an ignore pattern;
    /// otherwise keeps wpull's verdict.
    pub fn accept_url(&self, url: &str, record: &RecordInfo, verdict: bool) -> Outcome<bool> {
        if url.starts_with("data:") {
            return Outcome::new(false);
        }
        if let Some(pattern) = self.ignore_pattern(url, record) {
            let mut o = Outcome::new(false);
            o.messages.push(self.maybe_log_ignore(url, &pattern));
            return o;
        }
        Outcome::new(verdict)
    }

    fn ignore_pattern(&self, url: &str, record: &RecordInfo) -> Option<String> {
        self.settings.ignore_url_p(
            url,
            record.level,
            record.url.as_deref(),
            record.top_url.as_deref(),
        )
    }

    pub fn queued_url(&self) {
        self.control.update_items_queued(1);
    }

    pub fn dequeued_url(&self) {
        self.control.update_items_downloaded(1);
    }

    /// `handle_response` / `handle_error`.  `statcode` is the HTTP status or
    /// FTP reply code (0 if none), `error` wpull's error name if the fetch
    /// failed, and `content_size` the body size if there was a body.
    pub fn handle_result(
        &self,
        url: &str,
        record: &RecordInfo,
        statcode: i64,
        error: Option<&str>,
        content_size: Option<i64>,
    ) -> Outcome<Action> {
        if let Some(size) = content_size {
            self.rt
                .block_on(self.control.update_bytes_downloaded(&self.ident, size));
        }

        if let Some(pattern) = self.ignore_pattern(url, record) {
            let mut o = Outcome::new(Action::Finish);
            o.messages.push(self.maybe_log_ignore(url, &pattern));
            return o;
        }

        let error = error.unwrap_or("OK");
        self.log_packet(json!({
            "ts": archivebot::unix_time(),
            "url": url,
            "response_code": statcode,
            "wget_code": error,
            "is_error": is_error(statcode, error),
            "is_warning": is_warning(statcode, error),
            "type": "download",
        }));

        let mut o = Outcome::new(Action::Normal);
        let age = self.settings.age();
        if self.last_age.load(Ordering::Relaxed) < age {
            self.last_age.store(age, Ordering::Relaxed);
            o.messages
                .push(format!("Settings updated:  {}", self.settings.inspect()));
            o.concurrency = Some(self.settings.concurrency());
        }

        // Make sure the settings listener is still running.
        self.listener.check();
        self.rt
            .block_on(self.control.flush_item_counts(&self.ident));

        if self.settings.aborted() {
            o.messages
                .push(format!("Abort received, stopping job  {}", self.ident));
            o.value = Action::Stop;
        }
        o
    }

    /// `handle_pre_response`: skips Icecast/SHOUTcast streams, which never
    /// end.
    pub fn handle_pre_response(
        &self,
        url: &str,
        version: Option<&str>,
        fields: &[(String, String)],
    ) -> Outcome<Action> {
        let skip = |reason: &str| {
            let mut o = Outcome::new(Action::Finish);
            o.messages.push(self.maybe_log_ignore(url, reason));
            o
        };
        if version == Some("ICY") {
            return skip("[icy version]");
        }
        for (field, value) in fields {
            if self.icy_field.is_match(field) {
                return skip("[icy field]");
            }
            if field == "Server" && self.icy_server.is_match(value) {
                return skip("[icy server]");
            }
        }
        Outcome::new(Action::Normal)
    }

    /// Seconds to wait between requests: uniform in the job's delay range.
    pub fn wait_time(&self) -> f64 {
        let (lo, hi) = self.settings.delay_time_range();
        let (lo, hi) = (lo as f64, hi as f64);
        let ms = if hi > lo {
            rand::rng().random_range(lo..=hi)
        } else {
            lo
        };
        ms / 1000.0
    }

    pub fn finish_statistics(&self, bytes_downloaded: i64) -> String {
        format!("  {bytes_downloaded} bytes.")
    }

    pub fn exit_status(&self, exit_code: i64) -> i64 {
        self.listener.stop();
        exit_code
    }
}

/// Spots pages whose content (minus noise like timestamps and session ids)
/// has been seen before, so their links are not followed again.
pub struct DupeSpotter {
    db: Box<dyn DupesDb>,
}

/// Bodies this large are not checked.
pub const MAX_CHECKED_BODY: usize = 30 * 1024 * 1024;

impl DupeSpotter {
    /// `None` or `":memory:"` keeps the database in memory; otherwise it is
    /// stored in the given directory.
    pub fn open(dir: Option<&str>) -> anyhow::Result<Self> {
        let db: Box<dyn DupesDb> = match dir {
            None | Some(":memory:") => Box::new(DupesInMemory::new()),
            Some(d) => Box::new(DupesOnDisk::open(d)?),
        };
        Ok(DupeSpotter { db })
    }

    /// Returns the URL this page duplicates, or records the page and
    /// returns `None`.
    pub fn check(&self, body: &[u8], url: &str, is_html: bool) -> Option<String> {
        if body.len() >= MAX_CHECKED_BODY {
            return None;
        }
        let digest = dupespotter::digest(body, url, is_html);
        match self.db.get_old_url(&digest) {
            Some(old) => Some(old),
            None => {
                self.db.set_old_url(&digest, url);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_and_warning_classification() {
        assert!(is_error(500, "OK"));
        assert!(is_error(0, "ConnectionRefused"));
        assert!(!is_error(404, "OK"));
        assert!(is_warning(404, "OK"));
        assert!(!is_warning(500, "OK"));
        assert!(!is_warning(200, "OK"));
    }

    #[test]
    fn dupes_are_spotted() {
        let d = DupeSpotter::open(None).unwrap();
        let page = b"<html><body>Hello</body></html>";
        assert_eq!(d.check(page, "http://x/a", true), None);
        assert_eq!(
            d.check(page, "http://x/b", true).as_deref(),
            Some("http://x/a")
        );
        assert_eq!(d.check(b"other", "http://x/c", false), None);
    }
}
