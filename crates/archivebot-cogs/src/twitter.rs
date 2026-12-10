//! Announces jobs on Twitter.
//!
//! Messages to post are kept in the `tweets:queue` sorted set (scored by the
//! time they were queued).  Posted messages move to `tweets:done`, scored by
//! the time they were posted, so that the same message is never posted twice;
//! entries older than 30 days are cleaned out daily.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use archivebot::{Job, unix_time};
use redis::aio::ConnectionManager;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{debug, error, info, warn};

use crate::oauth1;

pub const REDIS_KEY_DONE: &str = "tweets:done";
pub const REDIS_KEY_QUEUE: &str = "tweets:queue";
pub const REMOVE_OLD_INTERVAL: Duration = Duration::from_secs(86400);
pub const DONE_RETENTION_SECS: i64 = 2_592_000;
// Adjust times carefully.  Because we post URLs, we need to watch out for
// automatic account suspensions!
pub const PROCESS_QUEUE_INTERVAL: Duration = Duration::from_secs(120);
pub const TWEET_DELAY: Duration = Duration::from_secs(120);
const TRIES: u32 = 20;
const RETRY_DELAY: Duration = Duration::from_secs(30);

const API: &str = "https://api.twitter.com/2";

/// The Twitter key file (see `config/twitter_conf.example.json`).
#[derive(Debug, Clone, Deserialize)]
pub struct TwitterConfig {
    pub username: Option<String>,
    pub consumer_key: String,
    pub consumer_secret: String,
    pub access_token: String,
    pub access_token_secret: String,
}

impl TwitterConfig {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

/// The message to post for a job's update, if any.
pub fn message_for(job: &Job) -> Option<String> {
    if job.data.is_aborted() {
        Some(format!("Aborted archiving of {}", job.url()))
    } else if job.data.is_in_progress() {
        Some(format!("Archiving {}", job.url()))
    } else {
        None
    }
}

pub struct Tweeter {
    redis: ConnectionManager,
    http: reqwest::Client,
    credentials: oauth1::Credentials,
}

impl Tweeter {
    /// Checks the credentials and returns a tweeter.
    pub async fn connect(redis: ConnectionManager, config: TwitterConfig) -> anyhow::Result<Self> {
        let t = Tweeter {
            redis,
            http: reqwest::Client::builder()
                .user_agent("ArchiveBot")
                .build()?,
            credentials: oauth1::Credentials {
                consumer_key: config.consumer_key,
                consumer_secret: config.consumer_secret,
                token: config.access_token,
                token_secret: config.access_token_secret,
            },
        };
        let me = t.verify().await.context("Twitter authentication failed")?;
        if let Some(expected) = &config.username
            && !expected.eq_ignore_ascii_case(&me)
        {
            warn!("Twitter credentials are for @{me}, not @{expected}");
        }
        info!("Twitter authentication success.");
        Ok(t)
    }

    async fn verify(&self) -> anyhow::Result<String> {
        let url = format!("{API}/users/me");
        let resp = self
            .http
            .get(&url)
            .header(
                "Authorization",
                self.credentials.authorization("GET", &url, &[]),
            )
            .send()
            .await?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            bail!("{status}: {body}");
        }
        Ok(body["data"]["username"].as_str().unwrap_or("").to_string())
    }

    /// Queues the message for a job's update, unless it was already queued
    /// or posted.
    pub async fn process(&self, job: &Job) -> redis::RedisResult<()> {
        let Some(message) = message_for(job) else {
            return Ok(());
        };
        if self.queued(&message).await? || self.posted(&message).await? {
            return Ok(());
        }
        debug!("Queue message: {message}");
        let mut con = self.redis.clone();
        redis::cmd("ZADD")
            .arg(REDIS_KEY_QUEUE)
            .arg(unix_time() as i64)
            .arg(&message)
            .query_async(&mut con)
            .await
    }

    async fn score(&self, key: &str, message: &str) -> redis::RedisResult<bool> {
        let mut con = self.redis.clone();
        let score: Option<f64> = redis::cmd("ZSCORE")
            .arg(key)
            .arg(message)
            .query_async(&mut con)
            .await?;
        Ok(score.is_some())
    }

    async fn queued(&self, message: &str) -> redis::RedisResult<bool> {
        self.score(REDIS_KEY_QUEUE, message).await
    }

    async fn posted(&self, message: &str) -> redis::RedisResult<bool> {
        self.score(REDIS_KEY_DONE, message).await
    }

    pub async fn remove_old_messages(&self) -> redis::RedisResult<()> {
        let time = unix_time() as i64 - DONE_RETENTION_SECS;
        debug!("Removing old messages older than {time}.");
        let mut con = self.redis.clone();
        redis::cmd("ZREMRANGEBYSCORE")
            .arg(REDIS_KEY_DONE)
            .arg(0)
            .arg(time)
            .query_async(&mut con)
            .await
    }

    /// Posts every queued message, oldest first, pausing between tweets.
    pub async fn process_queue(&self) -> redis::RedisResult<()> {
        let mut con = self.redis.clone();
        loop {
            let next: Vec<String> = redis::cmd("ZRANGE")
                .arg(REDIS_KEY_QUEUE)
                .arg(0)
                .arg(0)
                .query_async(&mut con)
                .await?;
            let Some(message) = next.into_iter().next() else {
                return Ok(());
            };
            if !self.posted(&message).await? {
                self.post_message(&message).await?;
                tokio::time::sleep(TWEET_DELAY).await;
            }
            let () = redis::cmd("ZREM")
                .arg(REDIS_KEY_QUEUE)
                .arg(&message)
                .query_async(&mut con)
                .await?;
        }
    }

    async fn post_message(&self, message: &str) -> redis::RedisResult<()> {
        for attempt in 1..=TRIES {
            debug!("Attempt to Tweet: {message}.");
            match self.tweet(message).await {
                Ok(()) => {
                    debug!("Tweet OK.");
                    break;
                }
                Err(e) => {
                    error!("Tweet went wrong: {e:#}.");
                    if attempt == TRIES {
                        warn!("Gave up attempt to Tweet, discarding!");
                    } else {
                        tokio::time::sleep(RETRY_DELAY).await;
                    }
                }
            }
        }
        let mut con = self.redis.clone();
        redis::cmd("ZADD")
            .arg(REDIS_KEY_DONE)
            .arg(unix_time() as i64)
            .arg(message)
            .query_async(&mut con)
            .await
    }

    async fn tweet(&self, message: &str) -> anyhow::Result<()> {
        let url = format!("{API}/tweets");
        let resp = self
            .http
            .post(&url)
            .header(
                "Authorization",
                self.credentials.authorization("POST", &url, &[]),
            )
            .json(&json!({ "text": message }))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!("{status}: {body}");
        }
        Ok(())
    }

    /// Runs the queue processor and the cleanup timer forever.
    pub async fn run(&self) {
        let process = async {
            let mut interval = tokio::time::interval(PROCESS_QUEUE_INTERVAL);
            loop {
                interval.tick().await;
                if let Err(e) = self.process_queue().await {
                    error!("processing tweet queue: {e}");
                }
            }
        };
        let cleanup = async {
            let mut interval = tokio::time::interval(REMOVE_OLD_INTERVAL);
            loop {
                interval.tick().await;
                if let Err(e) = self.remove_old_messages().await {
                    error!("removing old tweets: {e}");
                }
            }
        };
        tokio::join!(process, cleanup);
    }
}
