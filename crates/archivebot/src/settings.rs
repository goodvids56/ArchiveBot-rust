//! A job's live settings, as seen from inside the crawler.
//!
//! [`Settings`] holds the current values; [`SettingsListener`] keeps them
//! fresh by subscribing to the job's pubsub channel (the bot publishes the
//! new settings age whenever something changes) and by re-reading them every
//! 30 seconds in case a message was missed.

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures::StreamExt;
use tokio::task::JoinHandle;

use crate::control::{Control, RawSettings};
use crate::ignoracle::{Ignoracle, parameterize_record_info};
use crate::shared_config::SharedConfig;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Values {
    age: Option<i64>,
    concurrency: Option<i64>,
    aborted: bool,
    delay_min: Option<i64>,
    delay_max: Option<i64>,
    suppress_ignore_reports: bool,
}

/// Python's `int(v) if v else None`.
fn int_or_none(v: Option<&str>) -> Option<i64> {
    v.filter(|s| !s.is_empty())
        .and_then(|s| s.trim().parse().ok())
}

#[derive(Debug, Default)]
pub struct Settings {
    values: RwLock<Values>,
    ignoracle: RwLock<Ignoracle>,
}

impl Settings {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update_settings(&self, new: RawSettings) {
        let truthy = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.is_empty());
        let values = Values {
            delay_min: int_or_none(new.delay_min.as_deref()),
            delay_max: int_or_none(new.delay_max.as_deref()),
            age: int_or_none(new.age.as_deref()),
            concurrency: int_or_none(new.concurrency.as_deref()),
            aborted: truthy(&new.aborted),
            suppress_ignore_reports: truthy(&new.suppress_ignore_reports),
        };
        // Patterns first, so a reader that sees the new age sees the new patterns.
        self.ignoracle
            .write()
            .unwrap()
            .set_patterns(new.ignore_patterns);
        *self.values.write().unwrap() = values;
    }

    pub fn age(&self) -> i64 {
        self.values.read().unwrap().age.unwrap_or(0)
    }

    /// Returns the ignore pattern responsible for ignoring a URL, if any.
    pub fn ignore_url_p(
        &self,
        url: &str,
        level: Option<i64>,
        record_url: Option<&str>,
        top_url: Option<&str>,
    ) -> Option<String> {
        let params = parameterize_record_info(level, record_url, top_url);
        self.ignoracle
            .read()
            .unwrap()
            .ignores(
                url,
                params.primary_url.as_deref(),
                params.primary_netloc.as_deref(),
            )
            .map(str::to_string)
    }

    pub fn aborted(&self) -> bool {
        self.values.read().unwrap().aborted
    }

    /// The (min, max) inter-request delay in milliseconds.
    pub fn delay_time_range(&self) -> (i64, i64) {
        let v = self.values.read().unwrap();
        (v.delay_min.unwrap_or(0), v.delay_max.unwrap_or(0))
    }

    /// Number of fetchers to run (`0` counts as unset, as in Python).
    pub fn concurrency(&self) -> i64 {
        self.values
            .read()
            .unwrap()
            .concurrency
            .filter(|&c| c != 0)
            .unwrap_or(1)
    }

    pub fn suppress_ignore_reports(&self) -> bool {
        self.values.read().unwrap().suppress_ignore_reports
    }

    /// A one-line description of the current settings.
    pub fn inspect(&self) -> String {
        let iglen = self.ignoracle.read().unwrap().len();
        let (sl, sm) = self.delay_time_range();
        let reports = if self.suppress_ignore_reports() {
            "suppressing ignore reports"
        } else {
            "showing ignore reports"
        };
        format!(
            "{} workers, {iglen} ignores, delay min/max: [{sl}, {sm}] ms, {reports}",
            self.concurrency()
        )
    }
}

/// Keeps [`Settings`] synchronized with Redis in a background task.
pub struct SettingsListener {
    redis_url: String,
    settings: Arc<Settings>,
    control: Arc<Control>,
    ident: String,
    runtime: tokio::runtime::Handle,
    task: Mutex<Option<JoinHandle<()>>>,
}

const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

impl SettingsListener {
    pub fn new(
        redis_url: &str,
        settings: Arc<Settings>,
        control: Arc<Control>,
        ident: &str,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        SettingsListener {
            redis_url: redis_url.to_string(),
            settings,
            control,
            ident: ident.to_string(),
            runtime,
            task: Mutex::new(None),
        }
    }

    /// Starts listening, replacing any existing listener.
    pub fn start(&self) {
        self.stop();
        let worker = Worker {
            redis_url: self.redis_url.clone(),
            settings: self.settings.clone(),
            control: self.control.clone(),
            ident: self.ident.clone(),
        };
        *self.task.lock().unwrap() = Some(self.runtime.spawn(worker.run()));
    }

    /// Restarts the listener if it has died.
    pub fn check(&self) {
        let dead = self
            .task
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(JoinHandle::is_finished);
        if dead {
            println!("Settings listener died; restarting.");
            self.start();
        }
    }

    pub fn stop(&self) {
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
    }
}

impl Drop for SettingsListener {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Worker {
    redis_url: String,
    settings: Arc<Settings>,
    control: Arc<Control>,
    ident: String,
}

impl Worker {
    async fn run(self) {
        loop {
            if let Err(e) = self.listen().await {
                println!(
                    "Settings listener disconnected (cause: {e}).  Reconnecting in {} seconds.",
                    RECONNECT_DELAY.as_secs_f64()
                );
                tokio::time::sleep(RECONNECT_DELAY).await;
            }
        }
    }

    async fn update_settings(&self) -> redis::RedisResult<()> {
        let new = self.control.get_settings(&self.ident).await?;
        self.settings.update_settings(new);
        Ok(())
    }

    async fn listen(&self) -> anyhow::Result<()> {
        self.update_settings().await?;
        let mut last_run = tokio::time::Instant::now();

        let client = redis::Client::open(self.redis_url.as_str())?;
        let mut pubsub = client.get_async_pubsub().await?;
        pubsub
            .subscribe(SharedConfig::get().job_channel(&self.ident))
            .await?;
        println!("Settings listener connected.");
        let mut messages = pubsub.on_message();

        loop {
            tokio::select! {
                msg = messages.next() => {
                    let Some(msg) = msg else { anyhow::bail!("subscription closed") };
                    let new_age = msg.get_payload::<String>().ok().and_then(|s| s.trim().parse::<i64>().ok());
                    if new_age.is_some_and(|age| self.settings.age() < age) {
                        self.update_settings().await?;
                    }
                }
                _ = tokio::time::sleep_until(last_run + REFRESH_INTERVAL) => {
                    self.update_settings().await?;
                    last_run = tokio::time::Instant::now();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw() -> RawSettings {
        RawSettings {
            delay_min: Some("250".into()),
            delay_max: Some("375".into()),
            concurrency: Some("3".into()),
            age: Some("2".into()),
            aborted: None,
            suppress_ignore_reports: Some("true".into()),
            ignore_patterns: vec!["foo".into(), "bar".into()],
        }
    }

    #[test]
    fn update_and_inspect() {
        let s = Settings::new();
        assert_eq!(s.concurrency(), 1);
        assert_eq!(s.delay_time_range(), (0, 0));
        s.update_settings(raw());
        assert_eq!(s.age(), 2);
        assert!(!s.aborted());
        assert_eq!(
            s.inspect(),
            "3 workers, 2 ignores, delay min/max: [250, 375] ms, suppressing ignore reports"
        );
        assert_eq!(
            s.ignore_url_p("http://x/foo", None, None, None).as_deref(),
            Some("foo")
        );
    }
}
