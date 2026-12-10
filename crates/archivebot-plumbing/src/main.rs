//! ArchiveBot's plumbing tools.
//!
//! Each subcommand replaces one of the original plumbing scripts and keeps
//! its name.  Tools that act on job updates read job idents from standard
//! input (as produced by `updates-listener`); `analyzer`, `trimmer` and
//! `recorder` subscribe to the updates channel themselves, replacing the
//! shell pipelines of the same names.

use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use archivebot::SharedConfig;
use archivebot::archive_url::ArchiveUrl;
use archivebot::archive_url_generators::{self, Recorder};
use archivebot::couchdb::Couchdb;
use archivebot::redis_util;
use archivebot_plumbing as p;
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use futures::StreamExt;
use zeromq::{Socket, SocketRecv, SocketSend};

#[derive(Parser)]
#[command(name = "archivebot-plumbing", about = "ArchiveBot's plumbing tools")]
struct Opts {
    /// URL of Redis server
    #[arg(
        long,
        global = true,
        env = "REDIS_URL",
        default_value = "redis://localhost:6379/0"
    )]
    redis: String,

    /// Pubsub channel on which job updates are announced (default: the
    /// shared configuration's log channel)
    #[arg(long, global = true, env = "UPDATES_CHANNEL")]
    updates_channel: Option<String>,

    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the ident of each updated job
    UpdatesListener,
    /// Count response codes in new log entries (reads idents from stdin)
    AnalyzeLogs,
    /// analyze-logs on every update
    Analyzer,
    /// Spool and remove log entries everyone has processed (reads idents from stdin)
    TrimLogs,
    /// trim-logs on every update
    Trimmer,
    /// Record finished jobs in CouchDB (reads idents from stdin)
    RecordJobs {
        /// CouchDB database URL
        #[arg(env = "COUCHDB_URL")]
        db: String,
    },
    /// record-jobs on every update
    Recorder {
        /// CouchDB database URL
        #[arg(env = "COUCHDB_URL")]
        db: String,
    },
    /// Update download watermarks (reads idents from stdin)
    SetWatermarks,
    /// Print recent log entries (reads idents from stdin)
    RecentLogs {
        #[arg(default_value_t = 10)]
        max: i64,
    },
    /// Publish new log entries on a ZeroMQ PUB socket (reads idents from stdin)
    LogFirehose {
        /// Address to bind, e.g. tcp://127.0.0.1:12345
        #[arg(long, env = "FIREHOSE_SOCKET_URL")]
        socket: String,
        /// Subscribe to the updates channel instead of reading stdin
        #[arg(long)]
        listen: bool,
    },
    /// Print messages published on the firehose
    FirehoseClient {
        /// Address to connect to, e.g. tcp://127.0.0.1:12345
        #[arg(long, env = "FIREHOSE_SOCKET_URL")]
        socket: String,
    },
    /// Reverse the pending queue
    ReversePending,
    /// Print a JSON report of working jobs and their pipelines
    StatusReport,
    /// Print the idents of working jobs
    WorkingJobs,
    /// Find WARCs uploaded to the Internet Archive and record where they are
    ArchiveUrlGenerator {
        /// Record archive URLs in this CouchDB database instead of JSON files
        #[arg(long)]
        db: Option<String>,
        /// Directory for JSON output and the `lastpack` state file
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let opts = Opts::parse();
    let channel = opts
        .updates_channel
        .clone()
        .unwrap_or_else(|| SharedConfig::get().log_channel().to_string());
    let url = opts.redis.as_str();

    match opts.command {
        Cmd::UpdatesListener => {
            p::for_each_update(url, Some(&channel), async |ident| {
                if !p::emit(&[ident]) {
                    std::process::exit(0);
                }
                Ok(())
            })
            .await?;
        }
        Cmd::AnalyzeLogs | Cmd::Analyzer => {
            let listen = matches!(opts.command, Cmd::Analyzer).then_some(channel.as_str());
            let mut con = redis_util::connect(url).await?;
            p::for_each_update(url, listen, async |ident| {
                p::analyze(&mut con, &ident).await
            })
            .await?;
        }
        Cmd::TrimLogs | Cmd::Trimmer => {
            let listen = matches!(opts.command, Cmd::Trimmer).then_some(channel.as_str());
            let mut con = redis_util::connect(url).await?;
            p::for_each_update(url, listen, async |ident| {
                let lines = p::trim(&mut con, &ident).await?;
                if !p::emit(&lines) {
                    std::process::exit(0);
                }
                Ok(())
            })
            .await?;
        }
        Cmd::RecordJobs { ref db } | Cmd::Recorder { ref db } => {
            let listen = matches!(opts.command, Cmd::Recorder { .. }).then_some(channel.as_str());
            let mut con = redis_util::connect(url).await?;
            let db = Couchdb::new(db, None)?;
            p::for_each_update(url, listen, async |ident| {
                p::record(&mut con, &db, &ident).await
            })
            .await?;
        }
        Cmd::SetWatermarks => {
            let mut con = redis_util::connect(url).await?;
            p::for_each_update(url, None, async |ident| {
                p::set_watermark(&mut con, &ident).await
            })
            .await?;
        }
        Cmd::RecentLogs { max } => {
            let mut con = redis_util::connect(url).await?;
            p::for_each_update(url, None, async |ident| {
                if !p::emit(&p::recent_lines(&mut con, &ident, max).await?) {
                    std::process::exit(0);
                }
                Ok(())
            })
            .await?;
        }
        Cmd::LogFirehose { socket, listen } => {
            let mut publisher = zeromq::PubSocket::new();
            publisher
                .bind(&socket)
                .await
                .with_context(|| format!("unable to bind to {socket}"))?;
            let mut con = redis_util::connect(url).await?;
            let listen = listen.then_some(channel.as_str());
            p::for_each_update(url, listen, async |ident| {
                for line in p::broadcast_lines(&mut con, &ident).await? {
                    publisher
                        .send(line.into())
                        .await
                        .context("unable to publish log message")?;
                }
                Ok(())
            })
            .await?;
        }
        Cmd::FirehoseClient { socket } => {
            let mut subscriber = zeromq::SubSocket::new();
            subscriber
                .connect(&socket)
                .await
                .with_context(|| format!("unable to connect to {socket}"))?;
            subscriber.subscribe("").await?;
            let mut out = std::io::stdout().lock();
            loop {
                let msg = subscriber.recv().await?;
                for frame in msg.into_vec() {
                    out.write_all(&frame)?;
                }
                if out.write_all(b"\n").and_then(|_| out.flush()).is_err() {
                    return Ok(());
                }
            }
        }
        Cmd::ReversePending => {
            let url = url.to_string();
            let ok = tokio::task::spawn_blocking(move || p::reverse_pending(&url)).await??;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Cmd::StatusReport => {
            let mut con = redis_util::connect(url).await?;
            println!("{}", p::status_report(&mut con).await?);
        }
        Cmd::WorkingJobs => {
            let mut con = redis_util::connect(url).await?;
            let idents: Vec<String> = redis::cmd("LRANGE")
                .arg("working")
                .arg(0)
                .arg(-1)
                .query_async(&mut con)
                .await?;
            p::emit(&idents);
        }
        Cmd::ArchiveUrlGenerator { db, dir } => {
            let lastpack = dir.join("lastpack");
            let start_at = std::fs::read_to_string(&lastpack)
                .ok()
                .and_then(|s| archive_url_generators::parse_time(s.trim()))
                .map(|t| t.format("%Y-%m-%d").to_string());
            let client = reqwest::Client::builder()
                .user_agent("ArchiveBot")
                .build()?;
            let mut recorder = FileRecorder {
                dir,
                lastpack,
                db: db.map(|u| Couchdb::new(&u, None)).transpose()?,
                failed: Vec::new(),
                current: None,
            };
            archive_url_generators::run_check(&client, start_at.as_deref(), &mut recorder).await?;
            for url in &recorder.failed {
                tracing::error!("failed: {url}");
            }
        }
    }
    Ok(())
}

/// Records archive URLs as JSON files (or CouchDB documents) and remembers
/// the newest processed pack in `lastpack`.
struct FileRecorder {
    dir: PathBuf,
    lastpack: PathBuf,
    db: Option<Couchdb>,
    failed: Vec<String>,
    current: Option<Vec<serde_json::Value>>,
}

impl Recorder for FileRecorder {
    async fn record_archive_urls(&mut self, urls: &[ArchiveUrl]) -> bool {
        let docs: Vec<serde_json::Value> = urls
            .iter()
            .filter(|u| u.is_valid())
            .map(ArchiveUrl::as_json)
            .collect();
        match &self.db {
            Some(db) => {
                let results = futures::stream::iter(urls.iter().filter(|u| u.is_valid()))
                    .map(|u| async move { db.put(&u.uuid().to_string(), &u.as_json()).await })
                    .buffer_unordered(8)
                    .collect::<Vec<_>>()
                    .await;
                results
                    .iter()
                    .all(|r| matches!(r, Ok(r) if r.success() || r.conflict()))
            }
            None => {
                self.current = Some(docs);
                true
            }
        }
    }

    async fn record_failed_pack_url(&mut self, pack_url: &str) {
        self.current = None;
        self.failed.push(pack_url.to_string());
    }

    async fn set_latest_addeddate(&mut self, addeddate: Option<DateTime<Utc>>) {
        let date = addeddate.map(|d| d.to_rfc3339()).unwrap_or_default();
        if let Some(docs) = self.current.take() {
            let path = self
                .dir
                .join(format!("archive-urls-{date}.json").replace([':', '/'], "_"));
            match std::fs::write(&path, serde_json::to_string(&docs).unwrap_or_default()) {
                Ok(()) => tracing::info!("Wrote {} archive URLs to {}", docs.len(), path.display()),
                Err(e) => tracing::error!("writing {}: {e}", path.display()),
            }
        }
        if let Err(e) = std::fs::write(&self.lastpack, &date) {
            tracing::error!("writing {}: {e}", self.lastpack.display());
        }
        tracing::info!("Set last update date to {date}");
    }
}
