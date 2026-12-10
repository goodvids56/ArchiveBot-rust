//! Starts ArchiveBot's cogs: the reaper, the Twitter announcer and the
//! CouchDB document updaters.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use archivebot::SharedConfig;
use archivebot::couchdb::{Couchdb, Credentials};
use archivebot::redis_util;
use archivebot_cogs::doc_updater::DocUpdater;
use archivebot_cogs::twitter::{Tweeter, TwitterConfig};
use archivebot_cogs::{broadcaster, reaper};
use clap::Parser;
use tracing::{error, info};

#[derive(Parser)]
#[command(name = "archivebot-cogs", about = "ArchiveBot's background services")]
struct Opts {
    /// URL of Redis server
    #[arg(long, env = "REDIS_URL", default_value = "redis://localhost:6379/0")]
    redis: String,

    /// URL of CouchDB history database
    #[arg(
        long,
        env = "COUCHDB_URL",
        default_value = "http://localhost:5984/archivebot"
    )]
    db: String,

    /// Credentials for history database (USERNAME:PASSWORD)
    #[arg(long)]
    db_credentials: Option<String>,

    /// Accepted for compatibility; unused.
    #[arg(long, env = "LOGDB_URL", hide = true)]
    log_db: Option<String>,

    /// Accepted for compatibility; unused.
    #[arg(long, hide = true)]
    log_db_credentials: Option<String>,

    /// File containing Twitter keys (see config/twitter_conf.example.json)
    #[arg(long)]
    twitter_config: Option<PathBuf>,

    /// Directory holding the `ignore_patterns` and `user_agents` directories
    #[arg(long, default_value = "db")]
    db_dir: PathBuf,

    /// Upload every ignore set and user agent at startup, not just changes
    #[arg(long)]
    sync: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let opts = Opts::parse();

    let redis = redis_util::connect(&opts.redis)
        .await
        .context("connecting to Redis")?;
    let credentials = opts.db_credentials.as_deref().map(Credentials::parse);

    let tweeter = match &opts.twitter_config {
        Some(path) => Some(Arc::new(
            Tweeter::connect(redis.clone(), TwitterConfig::load(path)?).await?,
        )),
        None => None,
    };

    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(reaper::run(redis.clone()));
    if let Some(t) = &tweeter {
        let t = t.clone();
        tasks.spawn(async move { t.run().await });
    }

    for (sub, prefix) in [
        ("ignore_patterns", "ignore_patterns"),
        ("user_agents", "user_agents"),
    ] {
        let updater = DocUpdater::new(
            opts.db_dir.join(sub),
            prefix,
            Couchdb::new(&opts.db, credentials.clone())?,
        );
        let sync = opts.sync;
        tasks.spawn(async move {
            if sync && let Err(e) = updater.sync_all().await {
                error!("initial {prefix} sync failed: {e:#}");
            }
            if let Err(e) = updater.watch().await {
                error!("{prefix} updater stopped: {e:#}");
            }
        });
    }

    // Started last, after everything it feeds.
    tasks.spawn(broadcaster::run(
        opts.redis.clone(),
        SharedConfig::get().log_channel().to_string(),
        redis.clone(),
        tweeter,
    ));

    info!("ArchiveBot cogs set in motion; use ^C to stop");
    tokio::signal::ctrl_c().await?;
    tasks.abort_all();
    Ok(())
}
