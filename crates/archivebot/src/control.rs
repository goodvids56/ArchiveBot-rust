//! The pipeline side of the control protocol.
//!
//! Pipelines and the wpull hooks talk to the control node only through
//! Redis.  [`Control`] wraps every operation they perform.  The connection
//! reconnects automatically; operations that may be dropped (heartbeats, log
//! lines, counters) swallow errors, and the rest return them so the caller
//! can retry.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Mutex;

use redis::Script;
use redis::aio::ConnectionManager;
use serde_json::Value;

use crate::redis_util;

pub type Result<T> = redis::RedisResult<T>;

const MARK_DONE_SCRIPT: &str = r#"
local ident = KEYS[1]
local expire_time = ARGV[1]
local log_channel = ARGV[2]
local finished_at = ARGV[3]
local info = ARGV[4]
local log_key = ARGV[5]

redis.call('hmset', ident, 'finished_at', finished_at)
redis.call('lrem', 'working', 1, ident)

local was_aborted = redis.call('hget', ident, 'aborted')

-- If the job was aborted, we ignore the given expire time.  Instead, we set a
-- much shorter expire time -- one that's long enough for (most) subscribers
-- to read a message, but short enough to not cause undue suffering in the
-- case of retrying an aborted job.
if was_aborted then
    redis.call('incr', 'jobs_aborted')
    redis.call('expire', ident, 5)
    redis.call('expire', log_key, 5)
    redis.call('expire', ident..'_ignores', 5)
else
    redis.call('incr', 'jobs_completed')
    redis.call('expire', ident, expire_time)
    redis.call('expire', log_key, expire_time)
    redis.call('expire', ident..'_ignores', expire_time)
end

redis.call('rpush', 'finish_notifications', info)
redis.call('publish', log_channel, ident)
"#;

const MARK_ABORTED_SCRIPT: &str = r#"
local ident = KEYS[1]
local log_channel = ARGV[1]

redis.call('hset', ident, 'aborted', 'true')
redis.call('publish', log_channel, ident)
"#;

const LOGGER_SCRIPT: &str = r#"
local ident = KEYS[1]
local message = ARGV[1]
local log_channel = ARGV[2]
local log_key = ARGV[3]

local nextseq = redis.call('hincrby', ident, 'log_score', 1)

redis.call('zadd', log_key, nextseq, message)
redis.call('publish', log_channel, ident)
"#;

/// Names of the queues a pipeline checks for work, in order.
///
/// A named queue `pending:NAME` applies if NAME is a substring of the
/// pipeline's nickname.  `!ao`-only pipelines check only `pending-ao`.
pub fn candidate_queues(
    named_queues: &BTreeSet<String>,
    pipeline_nick: &str,
    ao_only: bool,
) -> Vec<String> {
    if ao_only {
        return vec!["pending-ao".to_string()];
    }
    let mut matches: Vec<String> = named_queues
        .iter()
        .filter(|q| pipeline_nick.contains(q.strip_prefix("pending:").unwrap_or(q)))
        .cloned()
        .collect();
    matches.push("pending-ao".to_string());
    matches.push("pending".to_string());
    matches
}

/// Job settings as stored in Redis.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawSettings {
    pub delay_min: Option<String>,
    pub delay_max: Option<String>,
    pub concurrency: Option<String>,
    pub age: Option<String>,
    pub aborted: Option<String>,
    pub suppress_ignore_reports: Option<String>,
    pub ignore_patterns: Vec<String>,
}

#[derive(Default)]
struct Outstanding {
    bytes: i64,
    items_downloaded: i64,
    items_queued: i64,
}

pub struct Control {
    redis: ConnectionManager,
    log_channel: String,
    pipeline_channel: String,
    mark_done: Script,
    mark_aborted: Script,
    logger: Script,
    outstanding: Mutex<Outstanding>,
}

impl Control {
    pub async fn connect(
        redis_url: &str,
        log_channel: &str,
        pipeline_channel: &str,
    ) -> Result<Self> {
        Ok(Self::new(
            redis_util::connect(redis_url).await?,
            log_channel,
            pipeline_channel,
        ))
    }

    pub fn new(redis: ConnectionManager, log_channel: &str, pipeline_channel: &str) -> Self {
        Control {
            redis,
            log_channel: log_channel.to_string(),
            pipeline_channel: pipeline_channel.to_string(),
            mark_done: Script::new(MARK_DONE_SCRIPT),
            mark_aborted: Script::new(MARK_ABORTED_SCRIPT),
            logger: Script::new(LOGGER_SCRIPT),
            outstanding: Mutex::new(Outstanding::default()),
        }
    }

    fn con(&self) -> ConnectionManager {
        self.redis.clone()
    }

    pub async fn all_named_pending_queues(&self) -> Result<BTreeSet<String>> {
        let mut con = self.con();
        let mut cursor: u64 = 0;
        let mut out = BTreeSet::new();
        loop {
            let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg("pending:*")
                .query_async(&mut con)
                .await?;
            out.extend(keys);
            if next == 0 {
                return Ok(out);
            }
            cursor = next;
        }
    }

    /// Takes a job off the first non-empty candidate queue and claims it for
    /// this pipeline.  Returns the ident and the job's hash.
    pub async fn reserve_job(
        &self,
        pipeline_id: &str,
        pipeline_nick: &str,
        ao_only: bool,
    ) -> Result<Option<(String, HashMap<String, String>)>> {
        let named = self.all_named_pending_queues().await?;
        for queue in candidate_queues(&named, pipeline_nick, ao_only) {
            if let Some(ident) = self.dequeue_item(&queue).await? {
                return self
                    .complete_reservation(&ident, pipeline_id)
                    .await
                    .map(Some);
            }
        }
        Ok(None)
    }

    pub async fn dequeue_item(&self, queue: &str) -> Result<Option<String>> {
        let mut con = self.con();
        redis::cmd("RPOPLPUSH")
            .arg(queue)
            .arg("working")
            .query_async(&mut con)
            .await
    }

    async fn complete_reservation(
        &self,
        ident: &str,
        pipeline_id: &str,
    ) -> Result<(String, HashMap<String, String>)> {
        let mut con = self.con();
        redis::cmd("HSET")
            .arg(ident)
            .arg("started_at")
            .arg(crate::unix_time())
            .arg("pipeline_id")
            .arg(pipeline_id)
            .exec_async(&mut con)
            .await?;
        let data = redis::cmd("HGETALL")
            .arg(ident)
            .query_async(&mut con)
            .await?;
        Ok((ident.to_string(), data))
    }

    pub async fn heartbeat(&self, ident: &str) {
        let mut con = self.con();
        let _: Result<()> = redis::cmd("HINCRBY")
            .arg(ident)
            .arg("heartbeat")
            .arg(1)
            .exec_async(&mut con)
            .await;
    }

    /// Records the total size of the given WARC files.
    pub async fn set_warc_size(
        &self,
        ident: &str,
        warc_paths: &[impl AsRef<Path>],
    ) -> anyhow::Result<()> {
        let mut size = 0u64;
        for p in warc_paths {
            size += std::fs::metadata(p)?.len();
        }
        let mut con = self.con();
        redis::cmd("HSET")
            .arg(ident)
            .arg("warc_size")
            .arg(size)
            .exec_async(&mut con)
            .await?;
        Ok(())
    }

    pub async fn is_aborted(&self, ident: &str) -> Result<bool> {
        let mut con = self.con();
        let v: Option<String> = redis::cmd("HGET")
            .arg(ident)
            .arg("aborted")
            .query_async(&mut con)
            .await?;
        Ok(v.is_some())
    }

    /// Marks a job finished, announces it, and sets its expiry.
    pub async fn mark_done(
        &self,
        ident: &str,
        log_key: &str,
        info: &Value,
        expire_time: i64,
    ) -> Result<()> {
        let mut con = self.con();
        self.mark_done
            .key(ident)
            .arg(expire_time)
            .arg(&self.log_channel)
            .arg(crate::unix_time() as i64)
            .arg(info.to_string())
            .arg(log_key)
            .invoke_async::<()>(&mut con)
            .await
    }

    pub async fn mark_aborted(&self, ident: &str) -> Result<()> {
        let mut con = self.con();
        self.mark_aborted
            .key(ident)
            .arg(&self.log_channel)
            .invoke_async::<()>(&mut con)
            .await
    }

    pub async fn update_bytes_downloaded(&self, ident: &str, size: i64) {
        let amount = {
            let mut o = self.outstanding.lock().unwrap();
            o.bytes += size;
            o.bytes
        };
        let mut con = self.con();
        let r: Result<()> = redis::cmd("HINCRBY")
            .arg(ident)
            .arg("bytes_downloaded")
            .arg(amount)
            .exec_async(&mut con)
            .await;
        if r.is_ok() {
            self.outstanding.lock().unwrap().bytes -= amount;
        }
    }

    pub fn update_items_downloaded(&self, count: i64) {
        self.outstanding.lock().unwrap().items_downloaded += count;
    }

    pub fn update_items_queued(&self, count: i64) {
        self.outstanding.lock().unwrap().items_queued += count;
    }

    /// Sends accumulated queued/downloaded counts.  Counts are kept for the
    /// next flush if Redis is unreachable.
    pub async fn flush_item_counts(&self, ident: &str) {
        let (downloaded, queued) = {
            let o = self.outstanding.lock().unwrap();
            (o.items_downloaded, o.items_queued)
        };
        let mut con = self.con();
        let r: Result<()> = redis::cmd("HINCRBY")
            .arg(ident)
            .arg("items_downloaded")
            .arg(downloaded)
            .exec_async(&mut con)
            .await;
        if r.is_err() {
            return;
        }
        self.outstanding.lock().unwrap().items_downloaded -= downloaded;
        let r: Result<()> = redis::cmd("HINCRBY")
            .arg(ident)
            .arg("items_queued")
            .arg(queued)
            .exec_async(&mut con)
            .await;
        if r.is_ok() {
            self.outstanding.lock().unwrap().items_queued -= queued;
        }
    }

    /// Publishes a pipeline's health report.
    pub async fn pipeline_report(&self, pipeline_id: &str, report: &[(&str, String)]) {
        let mut con = self.con();
        let mut hset = redis::cmd("HSET");
        hset.arg(pipeline_id);
        for (k, v) in report {
            hset.arg(*k).arg(v);
        }
        let _: Result<()> = redis::pipe()
            .add_command(hset)
            .ignore()
            .cmd("SADD")
            .arg("pipelines")
            .arg(pipeline_id)
            .ignore()
            .cmd("PUBLISH")
            .arg(&self.pipeline_channel)
            .arg(pipeline_id)
            .ignore()
            .exec_async(&mut con)
            .await;
    }

    pub async fn unregister_pipeline(&self, pipeline_id: &str) {
        let mut con = self.con();
        let _: Result<()> = redis::pipe()
            .cmd("DEL")
            .arg(pipeline_id)
            .ignore()
            .cmd("SREM")
            .arg("pipelines")
            .arg(pipeline_id)
            .ignore()
            .cmd("PUBLISH")
            .arg(&self.pipeline_channel)
            .arg(pipeline_id)
            .ignore()
            .exec_async(&mut con)
            .await;
    }

    /// Appends a JSON packet to a job's log and announces it.
    pub async fn log(&self, packet: &Value, ident: &str, log_key: &str) {
        let mut con = self.con();
        let r = self
            .logger
            .key(ident)
            .arg(packet.to_string())
            .arg(&self.log_channel)
            .arg(log_key)
            .invoke_async::<()>(&mut con)
            .await;
        if let Err(e) = r {
            tracing::debug!("dropping log packet for {ident}: {e}");
        }
    }

    pub async fn get_url_file(&self, ident: &str) -> Option<String> {
        let mut con = self.con();
        redis::cmd("HGET")
            .arg(ident)
            .arg("url_file")
            .query_async(&mut con)
            .await
            .ok()
            .flatten()
    }

    pub async fn get_settings(&self, ident: &str) -> Result<RawSettings> {
        let mut con = self.con();
        let data: Vec<Option<String>> = redis::cmd("HMGET")
            .arg(ident)
            .arg(&[
                "delay_min",
                "delay_max",
                "concurrency",
                "settings_age",
                "aborted",
                "suppress_ignore_reports",
                "ignore_patterns_set_key",
            ])
            .query_async(&mut con)
            .await?;
        let mut it = data.into_iter();
        let mut next = || it.next().flatten();
        let mut s = RawSettings {
            delay_min: next(),
            delay_max: next(),
            concurrency: next(),
            age: next(),
            aborted: next(),
            suppress_ignore_reports: next(),
            ignore_patterns: Vec::new(),
        };
        if let Some(key) = next() {
            s.ignore_patterns = redis::cmd("SMEMBERS")
                .arg(key)
                .query_async(&mut con)
                .await?;
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named() -> BTreeSet<String> {
        [
            "pending:internetcentrum",
            "pending:reddit-over18",
            "pending:ovhca1-47",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }

    #[test]
    fn selects_exact_match_on_nick() {
        assert_eq!(
            candidate_queues(&named(), "ovhca1-47", false),
            vec!["pending:ovhca1-47", "pending-ao", "pending"]
        );
    }

    #[test]
    fn selects_substring_match_on_nick() {
        assert_eq!(
            candidate_queues(&named(), "ovhca1-reddit-over18-55", false),
            vec!["pending:reddit-over18", "pending-ao", "pending"]
        );
    }

    #[test]
    fn only_checks_pending_ao_if_ao_only() {
        assert_eq!(
            candidate_queues(&named(), "ovhca1-reddit-over18-55", true),
            vec!["pending-ao"]
        );
    }
}
