//! The archive job model.
//!
//! A job is a Redis hash keyed by its ident, plus a sorted set of log entries
//! (`IDENT_log`) and a set of ignore patterns (`IDENT_ignores`).  The ident is
//! derived from the job's URL, so asking to archive the same URL twice finds
//! the existing job.
//!
//! As in the original implementation, mutators write to Redis but do not
//! refresh the cached [`JobData`]; call [`Job::amplify`] to re-read it.

use std::collections::HashMap;

use redis::aio::ConnectionManager;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::ruby::{self, opt_to_f, opt_to_i};
use crate::ruby_uri::{InvalidUri, RubyUri};
use crate::shared_config::SharedConfig;

/// Namespace for job idents (ArchiveBot v0).
pub const ARCHIVEBOT_V0_NAMESPACE: Uuid = uuid::uuid!("82244de1-c354-4c89-bf2b-f153ce23af43");

/// Response-code buckets as (lower bound, upper bound exclusive, field name).
/// Codes outside every range land in `runk`.
pub const RESPONSE_BUCKETS: [(i64, i64, &str); 5] = [
    (100, 200, "r1xx"),
    (200, 300, "r2xx"),
    (300, 400, "r3xx"),
    (400, 500, "r4xx"),
    (500, 600, "r5xx"),
];
pub const UNKNOWN_BUCKET: &str = "runk";

/// Returns the bucket a response code is counted in.
pub fn response_bucket(code: i64) -> &'static str {
    RESPONSE_BUCKETS
        .iter()
        .find(|(lo, hi, _)| (*lo..*hi).contains(&code))
        .map(|(_, _, name)| *name)
        .unwrap_or(UNKNOWN_BUCKET)
}

/// Computes a job ident: a UUIDv5 of the normalized URL, in base 36.
pub fn ident_for(uri: &RubyUri) -> String {
    let normalized = uri.normalize().to_string();
    let uuid = Uuid::new_v5(&ARCHIVEBOT_V0_NAMESPACE, normalized.as_bytes());
    to_base36(uuid.as_u128())
}

fn to_base36(mut n: u128) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).expect("ascii")
}

/// Fetch depth of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// Recursive retrieval (`!archive`).
    Inf,
    /// No recursion (`!archiveonly`).
    Shallow,
}

impl Depth {
    pub fn as_str(self) -> &'static str {
        match self {
            Depth::Inf => "inf",
            Depth::Shallow => "shallow",
        }
    }
}

/// A snapshot of a job's Redis hash, decoded the way the Ruby code did.
#[derive(Debug, Clone, Default)]
pub struct JobData {
    pub raw: HashMap<String, String>,
    pub aborted: Option<String>,
    pub depth: Option<String>,
    pub bytes_downloaded: i64,
    pub items_downloaded: i64,
    pub items_queued: i64,
    pub pipeline_id: Option<String>,
    pub warc_size: i64,
    pub error_count: i64,
    pub queued_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub started_at: Option<i64>,
    pub started_by: Option<String>,
    pub started_in: Option<String>,
    pub last_analyzed_log_entry: f64,
    pub last_broadcasted_log_entry: f64,
    pub last_trimmed_log_entry: f64,
    pub suppress_ignore_reports: Option<String>,
    pub concurrency: i64,
    pub delay_min: f64,
    pub delay_max: f64,
    pub note: Option<String>,
    pub responses: [i64; 6],
    pub phantomjs_wait: Option<String>,
    pub phantomjs_scroll: Option<String>,
    pub no_phantomjs_smart_scroll: Option<String>,
}

impl JobData {
    pub fn from_hash(h: HashMap<String, String>) -> Self {
        let get = |k: &str| h.get(k).map(String::as_str);
        let s = |k: &str| h.get(k).cloned();
        let ts = |k: &str| get(k).map(ruby::to_i);
        let mut responses = [0; 6];
        for (i, (_, _, name)) in RESPONSE_BUCKETS.iter().enumerate() {
            responses[i] = opt_to_i(get(name));
        }
        responses[5] = opt_to_i(get(UNKNOWN_BUCKET));

        JobData {
            aborted: s("aborted"),
            depth: s("fetch_depth"),
            bytes_downloaded: opt_to_i(get("bytes_downloaded")),
            items_downloaded: opt_to_i(get("items_downloaded")),
            items_queued: opt_to_i(get("items_queued")),
            pipeline_id: s("pipeline_id"),
            warc_size: opt_to_i(get("warc_size")),
            error_count: opt_to_i(get("error_count")),
            queued_at: ts("queued_at"),
            finished_at: ts("finished_at"),
            started_at: ts("started_at"),
            started_by: s("started_by"),
            started_in: s("started_in"),
            last_analyzed_log_entry: opt_to_f(get("last_analyzed_log_entry")),
            last_broadcasted_log_entry: opt_to_f(get("last_broadcasted_log_entry")),
            last_trimmed_log_entry: opt_to_f(get("last_trimmed_log_entry")),
            suppress_ignore_reports: s("suppress_ignore_reports"),
            concurrency: opt_to_i(get("concurrency")),
            delay_min: opt_to_f(get("delay_min")),
            delay_max: opt_to_f(get("delay_max")),
            note: s("note"),
            responses,
            phantomjs_wait: s("phantomjs_wait"),
            phantomjs_scroll: s("phantomjs_scroll"),
            no_phantomjs_smart_scroll: s("no_phantomjs_smart_scroll"),
            raw: h,
        }
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.is_some()
    }

    pub fn is_finished(&self) -> bool {
        self.finished_at.is_some()
    }

    pub fn is_pending(&self) -> bool {
        self.started_at.is_none()
    }

    pub fn is_in_progress(&self) -> bool {
        !self.is_finished() && !self.is_pending()
    }

    pub fn total_responses(&self) -> i64 {
        self.responses.iter().sum()
    }
}

/// Settings and behaviour of a job.
#[derive(Clone)]
pub struct Job {
    uri: RubyUri,
    url: String,
    ident: String,
    redis: ConnectionManager,
    pub data: JobData,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("ident", &self.ident)
            .field("url", &self.url)
            .finish()
    }
}

type R<T> = redis::RedisResult<T>;

impl Job {
    pub fn new(uri: RubyUri, redis: ConnectionManager) -> Self {
        let url = uri.to_string();
        let ident = ident_for(&uri);
        Job {
            uri,
            url,
            ident,
            redis,
            data: JobData::default(),
        }
    }

    pub fn from_url(url: &str, redis: ConnectionManager) -> Result<Self, InvalidUri> {
        Ok(Self::new(RubyUri::parse(url)?, redis))
    }

    /// Loads a job by ident; `None` if no such job exists.
    pub async fn from_ident(ident: &str, redis: &ConnectionManager) -> R<Option<Self>> {
        let mut con = redis.clone();
        let url: Option<String> = redis::cmd("HGET")
            .arg(ident)
            .arg("url")
            .query_async(&mut con)
            .await?;
        let Some(url) = url else { return Ok(None) };
        let Ok(uri) = RubyUri::parse(&url) else {
            return Ok(None);
        };
        let mut job = Self::new(uri, con);
        job.amplify().await?;
        Ok(Some(job))
    }

    pub async fn working_job_idents(redis: &ConnectionManager) -> R<Vec<String>> {
        let mut con = redis.clone();
        redis::cmd("LRANGE")
            .arg("working")
            .arg(0)
            .arg(-1)
            .query_async(&mut con)
            .await
    }

    /// All jobs in the working list that still have a record.
    pub async fn working(redis: &ConnectionManager) -> R<Vec<Self>> {
        let mut jobs = Vec::new();
        for ident in Self::working_job_idents(redis).await? {
            if let Some(job) = Self::from_ident(&ident, redis).await? {
                jobs.push(job);
            }
        }
        Ok(jobs)
    }

    pub fn ident(&self) -> &str {
        &self.ident
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn uri(&self) -> &RubyUri {
        &self.uri
    }

    pub fn redis(&self) -> &ConnectionManager {
        &self.redis
    }

    pub fn ignore_patterns_set_key(&self) -> String {
        format!("{}_ignores", self.ident)
    }

    pub fn log_key(&self) -> String {
        format!("{}_log", self.ident)
    }

    /// Re-reads the job's hash into [`Job::data`].
    pub async fn amplify(&mut self) -> R<()> {
        let mut con = self.redis.clone();
        let h: HashMap<String, String> = redis::cmd("HGETALL")
            .arg(&self.ident)
            .query_async(&mut con)
            .await?;
        self.data = JobData::from_hash(h);
        Ok(())
    }

    pub async fn exists(&self) -> R<bool> {
        let mut con = self.redis.clone();
        redis::cmd("EXISTS")
            .arg(&self.ident)
            .query_async(&mut con)
            .await
    }

    pub async fn ttl(&self) -> R<i64> {
        let mut con = self.redis.clone();
        redis::cmd("TTL")
            .arg(&self.ident)
            .query_async(&mut con)
            .await
    }

    /// Bumps the settings age and tells listening pipelines about it.
    async fn job_parameters_changed(&self, announce: bool) -> R<()> {
        let mut con = self.redis.clone();
        let age: i64 = redis::cmd("HINCRBY")
            .arg(&self.ident)
            .arg("settings_age")
            .arg(1)
            .query_async(&mut con)
            .await?;
        if announce {
            redis::cmd("PUBLISH")
                .arg(SharedConfig::get().job_channel(&self.ident))
                .arg(age)
                .exec_async(&mut con)
                .await?;
        }
        Ok(())
    }

    pub async fn add_ignore_pattern(&self, pattern: &str) -> R<()> {
        self.add_ignore_patterns(&[pattern.to_string()]).await
    }

    pub async fn add_ignore_patterns(&self, patterns: &[String]) -> R<()> {
        if !patterns.is_empty() {
            let mut con = self.redis.clone();
            redis::cmd("SADD")
                .arg(self.ignore_patterns_set_key())
                .arg(patterns)
                .exec_async(&mut con)
                .await?;
        }
        self.job_parameters_changed(true).await
    }

    pub async fn remove_ignore_pattern(&self, pattern: &str) -> R<()> {
        let mut con = self.redis.clone();
        redis::cmd("SREM")
            .arg(self.ignore_patterns_set_key())
            .arg(pattern)
            .exec_async(&mut con)
            .await?;
        self.job_parameters_changed(true).await
    }

    pub async fn abort(&self) -> R<()> {
        let mut con = self.redis.clone();
        // abort_requested is kept for older pipelines.
        redis::cmd("HSET")
            .arg(&self.ident)
            .arg("aborted")
            .arg("true")
            .arg("abort_requested")
            .arg("true")
            .exec_async(&mut con)
            .await?;
        self.job_parameters_changed(true).await
    }

    pub async fn fail(&self) -> R<()> {
        let mut con = self.redis.clone();
        redis::pipe()
            .cmd("HSET")
            .arg(&self.ident)
            .arg("failed")
            .arg("true")
            .ignore()
            .cmd("INCR")
            .arg("jobs_failed")
            .ignore()
            .cmd("LREM")
            .arg("pending")
            .arg(0)
            .arg(&self.ident)
            .ignore()
            .cmd("LREM")
            .arg("working")
            .arg(0)
            .arg(&self.ident)
            .ignore()
            .cmd("EXPIRE")
            .arg(&self.ident)
            .arg(5)
            .ignore()
            .cmd("EXPIRE")
            .arg(self.log_key())
            .arg(5)
            .ignore()
            .cmd("EXPIRE")
            .arg(self.ignore_patterns_set_key())
            .arg(5)
            .ignore()
            .exec_async(&mut con)
            .await
    }

    /// Puts the job on a queue: `pending:DEST` if a pipeline was requested,
    /// else `pending-ao` for shallow jobs or `pending`.
    pub async fn queue(&self, depth: Depth, destination: Option<&str>) -> R<()> {
        let queue = match (destination, depth) {
            (Some(d), _) => format!("pending:{d}"),
            (None, Depth::Shallow) => "pending-ao".to_string(),
            (None, Depth::Inf) => "pending".to_string(),
        };
        let mut con = self.redis.clone();
        redis::pipe()
            .atomic()
            .cmd("LPUSH")
            .arg(&queue)
            .arg(&self.ident)
            .ignore()
            .cmd("HSET")
            .arg(&self.ident)
            .arg("queued_at")
            .arg(crate::unix_time() as i64)
            .ignore()
            .exec_async(&mut con)
            .await
    }

    /// Writes a new job record with default settings.
    pub async fn register(
        &self,
        depth: Depth,
        started_by: &str,
        started_in: &str,
        user_agent: Option<&str>,
        url_file: bool,
    ) -> R<()> {
        let host = self.uri.host().unwrap_or("");
        let slug = if url_file {
            let last = self
                .uri
                .path()
                .split('/')
                .rfind(|s| !s.is_empty())
                .unwrap_or("");
            format!("urls-{host}-{last}-{}", depth.as_str())
        } else {
            format!("{host}-{}", depth.as_str())
        };
        let mut con = self.redis.clone();
        let mut pipe = redis::pipe();
        pipe.cmd("HSET")
            .arg(&self.ident)
            .arg("url")
            .arg(&self.url)
            .arg("fetch_depth")
            .arg(depth.as_str())
            .arg("log_key")
            .arg(self.log_key())
            .arg("user_agent")
            .arg(user_agent.unwrap_or(""))
            .arg("ignore_patterns_set_key")
            .arg(self.ignore_patterns_set_key())
            .arg("slug")
            .arg(&slug)
            .arg("started_by")
            .arg(started_by)
            .arg("started_in")
            .arg(started_in)
            .ignore();
        // A missing user agent is stored as "" (redis-rb's encoding of nil);
        // pipelines treat that as "use the default".
        if url_file {
            pipe.cmd("HSET")
                .arg(&self.ident)
                .arg("url_file")
                .arg(&self.url)
                .ignore();
        }
        let concurrency = if self.url.starts_with("ftp://") { 1 } else { 3 };
        pipe.cmd("HSET")
            .arg(&self.ident)
            .arg("delay_min")
            .arg(250)
            .arg("delay_max")
            .arg(375)
            .ignore()
            .cmd("HINCRBY")
            .arg(&self.ident)
            .arg("settings_age")
            .arg(1)
            .ignore()
            .cmd("HSET")
            .arg(&self.ident)
            .arg("concurrency")
            .arg(concurrency)
            .ignore()
            .cmd("HINCRBY")
            .arg(&self.ident)
            .arg("settings_age")
            .arg(1)
            .ignore();
        pipe.exec_async(&mut con).await
    }

    pub async fn set_delay(&self, min: &str, max: &str) -> R<()> {
        let mut con = self.redis.clone();
        redis::cmd("HSET")
            .arg(&self.ident)
            .arg("delay_min")
            .arg(min)
            .arg("delay_max")
            .arg(max)
            .exec_async(&mut con)
            .await?;
        self.job_parameters_changed(true).await
    }

    pub async fn set_concurrency(&self, level: i64) -> R<()> {
        let mut con = self.redis.clone();
        redis::cmd("HSET")
            .arg(&self.ident)
            .arg("concurrency")
            .arg(level)
            .exec_async(&mut con)
            .await?;
        self.job_parameters_changed(true).await
    }

    pub async fn toggle_ignores(&self, enabled: bool) -> R<()> {
        let mut con = self.redis.clone();
        if enabled {
            redis::cmd("HDEL")
                .arg(&self.ident)
                .arg("suppress_ignore_reports")
                .exec_async(&mut con)
                .await?;
        } else {
            redis::cmd("HSET")
                .arg(&self.ident)
                .arg("suppress_ignore_reports")
                .arg("true")
                .exec_async(&mut con)
                .await?;
        }
        self.job_parameters_changed(true).await
    }

    pub async fn add_note(&self, note: &str) -> R<()> {
        let mut con = self.redis.clone();
        redis::cmd("HSET")
            .arg(&self.ident)
            .arg("note")
            .arg(note)
            .exec_async(&mut con)
            .await
    }

    pub async fn no_offsite_links(&self) -> R<()> {
        let mut con = self.redis.clone();
        redis::cmd("HSET")
            .arg(&self.ident)
            .arg("no_offsite_links")
            .arg("true")
            .exec_async(&mut con)
            .await
    }

    /// Zero delay, four workers.
    pub async fn yahoo(&self) -> R<()> {
        let mut con = self.redis.clone();
        redis::pipe()
            .cmd("HSET")
            .arg(&self.ident)
            .arg("delay_min")
            .arg(0)
            .arg("delay_max")
            .arg(0)
            .ignore()
            .cmd("HINCRBY")
            .arg(&self.ident)
            .arg("settings_age")
            .arg(1)
            .ignore()
            .cmd("HSET")
            .arg(&self.ident)
            .arg("concurrency")
            .arg(4)
            .ignore()
            .cmd("HINCRBY")
            .arg(&self.ident)
            .arg("settings_age")
            .arg(1)
            .ignore()
            .exec_async(&mut con)
            .await?;
        self.job_parameters_changed(true).await
    }

    /// Expires the job's keys immediately.
    pub async fn expire(&self) -> R<()> {
        let mut con = self.redis.clone();
        let mut pipe = redis::pipe();
        for k in [
            self.ident.clone(),
            self.log_key(),
            self.ignore_patterns_set_key(),
        ] {
            pipe.cmd("EXPIRE").arg(k).arg(0).ignore();
        }
        pipe.exec_async(&mut con).await
    }

    pub async fn incr_error_count(&self, by: i64) -> R<()> {
        let mut con = self.redis.clone();
        redis::cmd("HINCRBY")
            .arg(&self.ident)
            .arg("error_count")
            .arg(by)
            .exec_async(&mut con)
            .await
    }

    /// Tells pipelines to grab the site with PhantomJS, filling in defaults
    /// for unspecified settings.  Updates [`Job::data`] with what was set.
    pub async fn use_phantomjs(
        &mut self,
        scroll: Option<i64>,
        wait: Option<f64>,
        no_smart_scroll: bool,
    ) -> R<()> {
        let wait = wait.unwrap_or(2.0);
        let scroll = scroll.unwrap_or(100);
        self.data.phantomjs_wait = Some(ruby::float_to_s(wait));
        self.data.phantomjs_scroll = Some(scroll.to_string());
        self.data.no_phantomjs_smart_scroll = no_smart_scroll.then(|| "true".to_string());

        let mut cmd = redis::cmd("HSET");
        cmd.arg(&self.ident)
            .arg("grabber")
            .arg("phantomjs")
            .arg("phantomjs_wait")
            .arg(ruby::float_to_s(wait))
            .arg("phantomjs_scroll")
            .arg(scroll);
        // Ruby dropped false values from this hash.
        if no_smart_scroll {
            cmd.arg("no_phantomjs_smart_scroll").arg("true");
        }
        let mut con = self.redis.clone();
        cmd.exec_async(&mut con).await
    }

    /// PhantomJS settings in human-readable form.
    pub fn phantomjs_info(&self) -> String {
        format!(
            "Max scroll count: {}, Wait time: {} sec, Use smart scroll: {}",
            self.data.phantomjs_scroll.as_deref().unwrap_or(""),
            self.data.phantomjs_wait.as_deref().unwrap_or(""),
            self.data.no_phantomjs_smart_scroll.is_none()
        )
    }

    /// The job as the dashboard sees it.
    pub fn as_json(&self) -> Value {
        let d = &self.data;
        let mut m = Map::new();
        m.insert("aborted".into(), json!(d.is_aborted()));
        m.insert("bytes_downloaded".into(), json!(d.bytes_downloaded));
        m.insert("items_downloaded".into(), json!(d.items_downloaded));
        m.insert("items_queued".into(), json!(d.items_queued));
        m.insert("pipeline_id".into(), json!(d.pipeline_id));
        m.insert("depth".into(), json!(d.depth));
        m.insert("error_count".into(), json!(d.error_count));
        m.insert("finished".into(), json!(d.is_finished()));
        m.insert("ident".into(), json!(self.ident));
        m.insert("finished_at".into(), json!(d.finished_at));
        m.insert("queued_at".into(), json!(d.queued_at));
        m.insert("started_at".into(), json!(d.started_at));
        m.insert("started_by".into(), json!(d.started_by));
        m.insert("started_in".into(), json!(d.started_in));
        m.insert("url".into(), json!(self.url));
        m.insert("warc_size".into(), json!(d.warc_size));
        m.insert(
            "suppress_ignore_reports".into(),
            json!(d.suppress_ignore_reports),
        );
        m.insert("concurrency".into(), json!(d.concurrency));
        m.insert("delay_min".into(), json!(d.delay_min));
        m.insert("delay_max".into(), json!(d.delay_max));
        m.insert("note".into(), json!(d.note));
        for (i, (_, _, name)) in RESPONSE_BUCKETS.iter().enumerate() {
            m.insert((*name).into(), json!(d.responses[i]));
        }
        m.insert(UNKNOWN_BUCKET.into(), json!(d.responses[5]));
        Value::Object(m)
    }

    /// The `count` most recent raw log entries.
    pub async fn most_recent_log_entries(&self, count: i64) -> R<Vec<String>> {
        let mut con = self.redis.clone();
        redis::cmd("ZRANGE")
            .arg(self.log_key())
            .arg(-count)
            .arg(-1)
            .query_async(&mut con)
            .await
    }

    async fn new_entries(&self, start: f64) -> R<Vec<(String, f64)>> {
        let mut con = self.redis.clone();
        redis::cmd("ZRANGEBYSCORE")
            .arg(self.log_key())
            .arg(format!("({}", ruby::float_to_s(start)))
            .arg("+inf")
            .arg("WITHSCORES")
            .query_async(&mut con)
            .await
    }

    /// Clears analysis checkpoints and response counts.
    pub async fn reset_analysis(&self) -> R<()> {
        let mut con = self.redis.clone();
        let mut fields = vec!["last_analyzed_log_entry", "last_broadcasted_log_entry"];
        fields.extend(RESPONSE_BUCKETS.iter().map(|b| b.2));
        fields.push(UNKNOWN_BUCKET);
        redis::pipe()
            .atomic()
            .cmd("HDEL")
            .arg(&self.ident)
            .arg(fields)
            .ignore()
            .exec_async(&mut con)
            .await
    }

    /// Returns log entries newer than the broadcast checkpoint and advances it.
    pub async fn read_new_entries(&self) -> R<Vec<Value>> {
        let mut con = self.redis.clone();
        let start: Option<String> = redis::cmd("HGET")
            .arg(&self.ident)
            .arg("last_broadcasted_log_entry")
            .query_async(&mut con)
            .await?;
        let entries = self.new_entries(opt_to_f(start.as_deref())).await?;
        let Some((_, last)) = entries.last() else {
            return Ok(Vec::new());
        };
        redis::cmd("HSET")
            .arg(&self.ident)
            .arg("last_broadcasted_log_entry")
            .arg(ruby::float_to_s(*last))
            .exec_async(&mut con)
            .await?;
        Ok(entries
            .iter()
            .filter_map(|(e, _)| serde_json::from_str(e).ok())
            .collect())
    }

    /// Counts responses and errors in log entries newer than the analysis
    /// checkpoint, then advances the checkpoint.
    pub async fn analyze(&self) -> R<()> {
        let mut con = self.redis.clone();
        let start: Option<String> = redis::cmd("HGET")
            .arg(&self.ident)
            .arg("last_analyzed_log_entry")
            .query_async(&mut con)
            .await?;
        let resps = self.new_entries(opt_to_f(start.as_deref())).await?;
        let Some((_, last)) = resps.last() else {
            return Ok(());
        };
        let mut pipe = redis::pipe();
        for (entry, _) in &resps {
            let Ok(entry) = serde_json::from_str::<Value>(entry) else {
                continue;
            };
            if entry.get("type").and_then(Value::as_str) != Some("download") {
                continue;
            }
            if ruby::truthy(entry.get("is_error")) {
                pipe.cmd("HINCRBY")
                    .arg(&self.ident)
                    .arg("error_count")
                    .arg(1)
                    .ignore();
            }
            let code = ruby::value_to_i(entry.get("response_code"));
            pipe.cmd("HINCRBY")
                .arg(&self.ident)
                .arg(response_bucket(code))
                .arg(1)
                .ignore();
        }
        pipe.cmd("HSET")
            .arg(&self.ident)
            .arg("last_analyzed_log_entry")
            .arg(ruby::float_to_s(*last))
            .ignore();
        pipe.exec_async(&mut con).await
    }

    /// Removes and returns log entries that every consumer has seen, if
    /// there is a gap of at least `threshold` entries since the last trim.
    pub async fn trim_logs(&self, threshold: f64) -> R<Vec<(String, f64)>> {
        let d = &self.data;
        let m = d.last_analyzed_log_entry.min(d.last_broadcasted_log_entry);
        let l = d.last_trimmed_log_entry;
        if m - l < threshold {
            return Ok(Vec::new());
        }
        let mut con = self.redis.clone();
        let (l, m) = (ruby::float_to_s(l), ruby::float_to_s(m));
        let entries: Vec<(String, f64)> = redis::cmd("ZRANGEBYSCORE")
            .arg(self.log_key())
            .arg(&l)
            .arg(&m)
            .arg("WITHSCORES")
            .query_async(&mut con)
            .await?;
        redis::cmd("ZREMRANGEBYSCORE")
            .arg(self.log_key())
            .arg(&l)
            .arg(&m)
            .exec_async(&mut con)
            .await?;
        redis::cmd("HSET")
            .arg(&self.ident)
            .arg("last_trimmed_log_entry")
            .arg(&m)
            .exec_async(&mut con)
            .await?;
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(url: &str) -> String {
        ident_for(&RubyUri::parse(url).unwrap())
    }

    #[test]
    fn idents_match_ruby() {
        // Generated with the original Ruby implementation.
        assert_eq!(ident("http://www.example.com"), "eed6rdmqqi18ps2eqfatkjyld");
        assert_eq!(
            ident("HTTP://WWW.Example.COM:80"),
            "eed6rdmqqi18ps2eqfatkjyld"
        );
        assert_eq!(
            ident("https://x.com:443/a?b#c"),
            "9g1fyl8gpvegzkbio7o345ntf"
        );
        assert_eq!(ident("http://x.com:8080"), "ttow2r5oexzjt0r2clrgfce2");
        assert_eq!(ident("ftp://ftp.x.org"), "e2cx0dex30jy2agm6s4ho6ad");
        assert_eq!(ident("ftp://ftp.x.org/pub/"), "62epl94qzsgd9in5rkt7b275k");
        assert_eq!(
            ident("http://u:p@x.com/%7Efoo"),
            "95qar9qjd6vqvemfegmpmi0vi"
        );
        assert_eq!(ident("http://[::1]:80/"), "5sk5aosqeawrjwo4jqz0x8hjr");
        assert_eq!(ident("http://x.com?q"), "a3jvok93k2ach5ct6x56qysx2");
    }

    #[test]
    fn ident_uses_normalized_url() {
        assert_eq!(
            ident("http://www.example.com"),
            ident("http://www.example.com/")
        );
    }

    #[test]
    fn nil_finished_at_is_not_finished() {
        let d = JobData::from_hash(HashMap::new());
        assert!(!d.is_finished());
    }

    #[test]
    fn finished_at_is_an_integer() {
        let d = JobData::from_hash(HashMap::from([(
            "finished_at".to_string(),
            "1234567890".to_string(),
        )]));
        assert_eq!(d.finished_at, Some(1234567890));
    }

    #[test]
    fn response_buckets() {
        assert_eq!(response_bucket(200), "r2xx");
        assert_eq!(response_bucket(404), "r4xx");
        assert_eq!(response_bucket(0), "runk");
        assert_eq!(response_bucket(600), "runk");
    }
}
