//! What the bot does for each command.
//!
//! The brain is independent of IRC: handlers receive a [`MessageContext`]
//! describing who spoke where, and return the messages to send as
//! [`Outgoing`] values.

use archivebot::couchdb::Couchdb;
use archivebot::job::{Depth, Job};
use archivebot::job_status;
use archivebot::pipeline_info::PipelineInfo;
use archivebot::ruby::{self, value_to_i};
use archivebot::ruby_uri::RubyUri;
use archivebot::summary::Summary;
use redis::aio::ConnectionManager;
use serde_json::Value;

use crate::commands::Command;
use crate::job_options::{self, JobOptions};

/// Who sent a message, and where.
#[derive(Debug, Clone)]
pub struct MessageContext {
    pub nick: String,
    /// `None` for private messages.
    pub channel: Option<String>,
    pub opped: bool,
    pub voiced: bool,
}

/// A message to send in response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outgoing {
    /// A reply, addressed to the sender in the channel (`nick: text`), or a
    /// private reply if the command came in privately.
    Reply(String),
    /// A private message to the sender.
    Privmsg(String),
    /// A plain message to the channel.
    Channel(String),
}

#[derive(Debug, Default)]
pub struct Replies(pub Vec<Outgoing>);

impl Replies {
    fn reply(&mut self, s: impl Into<String>) {
        self.0.push(Outgoing::Reply(s.into()));
    }

    fn replies<I: IntoIterator<Item = String>>(&mut self, lines: I) {
        self.0.extend(lines.into_iter().map(Outgoing::Reply));
    }

    fn privmsg(&mut self, s: impl Into<String>) {
        self.0.push(Outgoing::Privmsg(s.into()));
    }
}

pub struct Brain {
    pub schemes: Vec<String>,
    pub redis: ConnectionManager,
    pub couchdb: Couchdb,
}

type Result<T = ()> = anyhow::Result<T>;

impl Brain {
    pub fn new(schemes: Vec<String>, redis: ConnectionManager, couchdb: Couchdb) -> Self {
        Brain {
            schemes,
            redis,
            couchdb,
        }
    }

    /// Runs one command and returns the messages to send.  On error, the
    /// messages produced before the error are returned along with it.
    pub async fn handle(&self, m: &MessageContext, cmd: Command) -> (Replies, Result) {
        let mut r = Replies::default();
        let result = self.dispatch(m, cmd, &mut r).await;
        (r, result)
    }

    async fn dispatch(&self, m: &MessageContext, cmd: Command, r: &mut Replies) -> Result {
        match cmd {
            Command::Archive {
                target,
                params,
                shallow,
                url_file,
            } => {
                let depth = if shallow { Depth::Shallow } else { Depth::Inf };
                self.request_archive(m, r, &target, params.as_deref(), depth, url_file)
                    .await
            }
            Command::StatusSummary => {
                r.reply(Summary::run(&self.redis).await?.to_string());
                Ok(())
            }
            Command::StatusIdent(ident) => {
                if let Some(job) = self.find_job(&ident, r).await? {
                    r.replies(job_status::to_status(&job).await?);
                }
                Ok(())
            }
            Command::StatusUrl(url) => self.request_status_by_url(r, &url).await,
            Command::Pending => self.show_pending(r).await,
            Command::Stanbush(nick) => {
                r.0.push(Outgoing::Channel(format!(
                    "{nick}: http://youtu.be/AZKpByV5764?t=3s"
                )));
                Ok(())
            }
            Command::Ignore { ident, pattern } => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    job.add_ignore_pattern(&pattern).await?;
                    r.reply(format!(
                        "Added ignore pattern {pattern} to job {}.",
                        job.ident()
                    ));
                    Ok(())
                })
                .await
            }
            Command::Unignore { ident, pattern } => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    job.remove_ignore_pattern(&pattern).await?;
                    r.reply(format!(
                        "Removed ignore pattern {pattern} from job {}.",
                        job.ident()
                    ));
                    Ok(())
                })
                .await
            }
            Command::IgnoreSets { ident, sets } => {
                let names: Vec<String> = sets
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    self.add_ignore_sets(&job, &names, r).await
                })
                .await
            }
            Command::Expire(ident) => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    if job.ttl().await? < 0 {
                        r.reply(format!(
                            "Job {} does not yet have an expiry timer.",
                            job.ident()
                        ));
                    } else {
                        job.expire().await?;
                        r.reply(format!("Job {} expired.", job.ident()));
                    }
                    Ok(())
                })
                .await
            }
            Command::SetDelay { ident, min, max } => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    if ruby::to_f(&min) > ruby::to_f(&max) {
                        r.reply("Sorry, min delay must be less than or equal to max delay.");
                        return Ok(());
                    }
                    job.set_delay(&min, &max).await?;
                    r.reply(format!(
                        "Inter-request delay for job {} set to [{min}, {max}] ms.",
                        job.ident()
                    ));
                    Ok(())
                })
                .await
            }
            Command::SetConcurrency { ident, level } => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    let n = ruby::to_i(&level);
                    if n < 1 {
                        r.reply("Sorry, concurrency level must be at least 1.");
                        return Ok(());
                    }
                    job.set_concurrency(n).await?;
                    let noun = if n == 1 { "worker" } else { "workers" };
                    r.reply(format!("Job {} set to use {level} {noun}.", job.ident()));
                    Ok(())
                })
                .await
            }
            Command::Yahoo(ident) => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    job.yahoo().await?;
                    r.reply(format!("Job {} set to Yahoo! mode.", job.ident()));
                    Ok(())
                })
                .await
            }
            Command::Abort(ident) => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    job.abort().await?;
                    r.reply(format!("Initiated abort for {}.", job.url()));
                    Ok(())
                })
                .await
            }
            Command::ToggleIgnores { ident, enabled } => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    self.toggle_ignores(&job, enabled, r).await
                })
                .await
            }
            Command::Explain { ident, note } => {
                self.with_job(m, &ident, r, async |job: Job, r: &mut Replies| {
                    job.add_note(&note).await?;
                    r.reply(format!("Added note \"{note}\" to job {}.", job.ident()));
                    Ok(())
                })
                .await
            }
            Command::WhereIs(ident) => {
                if let Some(job) = self.find_job(&ident, r).await? {
                    match PipelineInfo::from_pipeline_id(
                        &self.redis,
                        job.data.pipeline_id.as_deref(),
                    )
                    .await?
                    {
                        None => r.reply(format!("Job {} is not on a pipeline.", job.ident())),
                        Some(p) => r.reply(format!(
                            "Job {} is on pipeline \"{}\" ({}).",
                            job.ident(),
                            p.nickname,
                            p.id
                        )),
                    }
                }
                Ok(())
            }
        }
    }

    fn authorized(&self, m: &MessageContext, r: &mut Replies) -> bool {
        if m.channel.is_none() {
            // Privileged commands only work in a channel.
            return false;
        }
        if !(m.opped || m.voiced) {
            r.reply("Sorry, only channel operators or voiced users may use that command.");
            return false;
        }
        true
    }

    async fn find_job(&self, ident: &str, r: &mut Replies) -> Result<Option<Job>> {
        let job = Job::from_ident(ident, &self.redis).await?;
        if job.is_none() {
            r.reply(format!("Sorry, I don't know anything about {ident}."));
        }
        Ok(job)
    }

    /// Looks up a job and, if the sender is authorized, runs `f` on it.
    async fn with_job<F>(&self, m: &MessageContext, ident: &str, r: &mut Replies, f: F) -> Result
    where
        F: AsyncFnOnce(Job, &mut Replies) -> Result,
    {
        let Some(job) = self.find_job(ident, r).await? else {
            return Ok(());
        };
        if !self.authorized(m, r) {
            return Ok(());
        }
        f(job, r).await
    }

    async fn toggle_ignores(&self, job: &Job, enabled: bool, r: &mut Replies) -> Result {
        job.toggle_ignores(enabled).await?;
        if enabled {
            r.reply(format!(
                "Showing ignore pattern reports for job {}.",
                job.ident()
            ));
        } else {
            r.reply(format!(
                "Suppressing ignore pattern reports for job {}.",
                job.ident()
            ));
        }
        Ok(())
    }

    async fn add_ignore_sets(&self, job: &Job, names: &[String], r: &mut Replies) -> Result {
        if names.is_empty() {
            return Ok(());
        }
        let pairs = self.couchdb.resolve_ignore_sets(names).await?;
        let mut resolved: Vec<String> = Vec::new();
        for (name, _) in &pairs {
            if !resolved.contains(name) {
                resolved.push(name.clone());
            }
        }
        let patterns: Vec<String> = pairs.into_iter().map(|(_, p)| p).collect();
        if !patterns.is_empty() {
            job.add_ignore_patterns(&patterns).await?;
        }
        if resolved.len() > 1 {
            r.reply(format!(
                "Added {} patterns from ignore sets {{{}}} to job {}.",
                patterns.len(),
                resolved.join(", "),
                job.ident()
            ));
        } else {
            r.reply(format!(
                "Added {} patterns from ignore set {} to job {}.",
                patterns.len(),
                resolved.first().map(String::as_str).unwrap_or(""),
                job.ident()
            ));
        }
        let unknown: Vec<&str> = names
            .iter()
            .filter(|n| !resolved.contains(n))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            r.reply(format!(
                "The following sets are unknown: {}",
                unknown.join(", ")
            ));
        }
        Ok(())
    }

    async fn request_archive(
        &self,
        m: &MessageContext,
        r: &mut Replies,
        target: &str,
        params: Option<&str>,
        depth: Depth,
        url_file: bool,
    ) -> Result {
        if !self.authorized(m, r) {
            return Ok(());
        }
        // `!a < FILE` is a niche feature, so it is limited to operators.
        if depth == Depth::Inf && url_file && !m.opped {
            return Ok(());
        }

        let Ok(uri) = RubyUri::parse(target) else {
            r.reply("Sorry, that doesn't look like a URL to me.");
            return Ok(());
        };

        let opts: JobOptions = match job_options::parse(params) {
            Ok(o) => o,
            Err(e) => {
                r.reply(format!("Sorry, I can't parse that.  The error: {e}."));
                return Ok(());
            }
        };

        if !uri
            .scheme
            .as_ref()
            .is_some_and(|s| self.schemes.contains(s))
        {
            r.reply(format!(
                "Sorry, I can only handle {}.",
                self.schemes.join(", ")
            ));
            return Ok(());
        }

        let mut job = Job::new(uri.clone(), self.redis.clone());

        if job.exists().await? {
            r.reply(format!("Job for {uri} already exists."));
            job.amplify().await?;
            r.replies(job_status::to_status(&job).await?);
            return Ok(());
        }

        let mut user_agent = None;
        if let Some(alias) = &opts.user_agent_alias {
            match self.couchdb.user_agent_for_alias(alias).await? {
                Some(ua) => user_agent = Some(ua),
                None => {
                    r.reply(format!(
                        "Sorry, I don't know what the user agent \"{alias}\" is."
                    ));
                    return Ok(());
                }
            }
        }

        // Replies are batched: if anything fails, nothing is sent.
        let mut batch = Replies::default();
        let channel = m.channel.as_deref().unwrap_or("");
        job.register(depth, &m.nick, channel, user_agent.as_deref(), url_file)
            .await?;
        let urls_in = if url_file { "URLs in " } else { "" };
        match depth {
            Depth::Shallow => batch.reply(format!(
                "Queued {urls_in}{uri} for archival without recursion."
            )),
            Depth::Inf => batch.reply(format!("Queued {urls_in}{uri}.")),
        }
        if let Some(ua) = &user_agent {
            batch.reply(format!("Using user-agent {ua}."));
        }
        batch.reply(format!(
            "Use !status {} for updates, !abort {} to abort.",
            job.ident(),
            job.ident()
        ));

        self.run_post_registration_hooks(&mut job, &opts, &mut batch)
            .await?;
        self.add_ignore_sets(&job, &["global".to_string()], &mut batch)
            .await?;
        self.toggle_ignores(&job, false, &mut batch).await?;
        job.queue(depth, opts.pipeline.as_deref()).await?;

        r.0.extend(batch.0);
        Ok(())
    }

    /// Applies job options that take effect after registration.
    async fn run_post_registration_hooks(
        &self,
        job: &mut Job,
        opts: &JobOptions,
        r: &mut Replies,
    ) -> Result {
        if let Some(p) = &opts.pipeline {
            r.reply(format!(
                "Job will run on a pipeline whose name contains \"{p}\"."
            ));
        }

        let phantomjs = opts.phantomjs
            || opts.phantomjs_scroll.is_some()
            || opts.phantomjs_wait.is_some()
            || opts.no_phantomjs_smart_scroll;
        if phantomjs {
            job.use_phantomjs(
                opts.phantomjs_scroll,
                opts.phantomjs_wait,
                opts.no_phantomjs_smart_scroll,
            )
            .await?;
            r.reply("Job will run using PhantomJS.");
            r.reply(format!("PhantomJS settings: {}", job.phantomjs_info()));
        }

        if opts.no_offsite_links {
            job.no_offsite_links().await?;
            r.reply("Offsite links will not be grabbed.");
        }

        if let Some(sets) = &opts.ignore_sets {
            self.add_ignore_sets(job, sets, r).await?;
        }
        Ok(())
    }

    async fn request_status_by_url(&self, r: &mut Replies, url: &str) -> Result {
        let Ok(mut job) = Job::from_url(url, self.redis.clone()) else {
            r.reply("Sorry, that doesn't look like a URL to me.");
            return Ok(());
        };

        if job.exists().await? {
            job.amplify().await?;
            r.replies(job_status::to_status(&job).await?);
            return Ok(());
        }

        let mut rep = Vec::new();
        match self.couchdb.latest_job_record(url).await? {
            Some(doc) => {
                let queued_time = match doc.get("queued_at") {
                    Some(v) if ruby::truthy(Some(v)) => format_time(value_to_i(Some(v))),
                    _ => "(unknown)".to_string(),
                };
                rep.push(format!("{url}:"));
                if ruby::truthy(doc.get("finished")) || ruby::truthy(doc.get("finished_at")) {
                    rep.push(format!("Job finished; last ran at {queued_time}."));
                    rep.push("Eligible for re-archiving.".to_string());
                } else if ruby::truthy(doc.get("aborted")) {
                    rep.push(format!("Job aborted; last ran at {queued_time}."));
                    rep.push("Eligible for re-archiving.".to_string());
                } else {
                    rep.push(format!(
                        "Hmm...I've seen {url} before, but I can't figure out its status :("
                    ));
                }
            }
            None => {
                rep.push(format!("{url} has not been archived."));
                let attempts = self.couchdb.attempts_on_children(url).await?;
                if attempts > 0 {
                    if attempts == 1 {
                        rep.push(format!(
                            "However, there has been {attempts} download attempt on child URLs."
                        ));
                    } else {
                        rep.push(format!(
                            "However, there have been {attempts} download attempts on child URLs."
                        ));
                    }
                    let host = job.uri().host().unwrap_or("");
                    rep.push(format!(
                        "More info: http://archive.fart.website/archivebot/viewer/?q={host}"
                    ));
                }
            }
        }
        r.replies(rep);
        Ok(())
    }

    async fn show_pending(&self, r: &mut Replies) -> Result {
        let mut con = self.redis.clone();
        let mut idents: Vec<String> = redis::cmd("LRANGE")
            .arg("pending")
            .arg(0)
            .arg(-1)
            .query_async(&mut con)
            .await?;
        idents.reverse();
        let mut pipe = redis::pipe();
        for ident in &idents {
            pipe.cmd("HGET").arg(ident).arg("url");
        }
        let urls: Vec<Option<String>> = if idents.is_empty() {
            Vec::new()
        } else {
            pipe.query_async(&mut con).await?
        };

        r.privmsg(format!("{} pending jobs:", urls.len()));
        for (i, (ident, url)) in idents.iter().zip(urls).enumerate() {
            r.privmsg(format!("{}. {} ({ident})", i + 1, url.unwrap_or_default()));
        }
        Ok(())
    }
}

/// Ruby's `Time#to_s` for a UNIX timestamp, in local time.
fn format_time(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(t) => t.format("%Y-%m-%d %H:%M:%S %z").to_string(),
        None => ts.to_string(),
    }
}

/// Unused by the brain itself, but handy for tests and tools.
pub fn value_str(v: &Value) -> String {
    ruby::value_to_s(Some(v))
}
