//! Runs ArchiveBot's dashboard.
//!
//! Log lines read from standard input (normally piped from
//! `archivebot-firehose-client`) are relayed to WebSocket clients on
//! `/stream`.

use anyhow::Context;
use archivebot::redis_util;
use archivebot::ruby_uri::RubyUri;
use archivebot_dashboard::{AppState, router};
use clap::Parser;
use tokio::io::AsyncBufReadExt;
use tokio::sync::broadcast;
use tracing::info;

#[derive(Parser)]
#[command(name = "archivebot-dashboard", about = "ArchiveBot's web dashboard")]
struct Opts {
    /// URL to bind to
    #[arg(short, long, default_value = "http://localhost:4567")]
    url: String,

    /// URL of Redis server
    #[arg(
        short,
        long,
        env = "REDIS_URL",
        default_value = "redis://localhost:6379/0"
    )]
    redis: String,
}

/// Lines buffered per WebSocket client before it starts missing some.
const STREAM_BUFFER: usize = 4096;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let opts = Opts::parse();

    let bind = RubyUri::parse(&opts.url)
        .ok()
        .context("--url is not a valid URL")?;
    let host = bind.host.clone().unwrap_or_else(|| "localhost".into());
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = bind.port.unwrap_or(80) as u16;

    let redis = redis_util::connect(&opts.redis)
        .await
        .context("connecting to Redis")?;
    let (firehose, _) = broadcast::channel(STREAM_BUFFER);

    let tx = firehose.clone();
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            // No receivers is fine: nobody is watching.
            let _ = tx.send(line);
        }
        info!("standard input closed; no more log lines will be relayed");
    });

    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .with_context(|| format!("binding {host}:{port}"))?;
    info!("dashboard listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router(AppState { redis, firehose })).await?;
    Ok(())
}
