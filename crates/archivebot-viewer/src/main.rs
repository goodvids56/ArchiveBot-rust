//! Runs ArchiveBot Viewer.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use archivebot_viewer::database::Database;
use archivebot_viewer::web::{AppState, router, templates};
use clap::Parser;
use tracing::{error, info};

#[derive(Parser)]
#[command(
    name = "archivebot-viewer",
    about = "Browse ArchiveBot's WARCs on the Internet Archive"
)]
struct Opts {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    #[arg(long, default_value_t = 8056)]
    port: u16,

    /// Directory for the database (default: ./data)
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Trust X-Forwarded-For and X-Real-IP (for running behind a proxy);
    /// only affects request logging
    #[arg(long)]
    xheaders: bool,

    #[arg(long)]
    debug: bool,

    /// URL prefix to serve under, e.g. /viewer/
    #[arg(long, default_value = "/")]
    prefix: String,
}

/// How often to check for new items.
const POPULATE_PERIOD: Duration = Duration::from_secs(3600 * 6);
/// Minimum time between refreshes from the Internet Archive.
const MIN_FETCH_INTERVAL: Duration = Duration::from_secs(3600 * 4);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let opts = Opts::parse();
    let level = if opts.debug { "debug" } else { "info" };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| level.into()),
        )
        .init();

    let data_dir = match opts.data_dir {
        Some(d) => d,
        None => std::env::current_dir()?.join("data"),
    };
    let db = Database::open(&data_dir.join("archivebot.db"))?;

    let mut prefix = opts.prefix.clone();
    if !prefix.starts_with('/') {
        prefix.insert(0, '/');
    }
    if !prefix.ends_with('/') {
        prefix.push('/');
    }

    {
        let db = db.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(POPULATE_PERIOD);
            loop {
                interval.tick().await;
                if let Err(e) = db.populate(MIN_FETCH_INTERVAL).await {
                    error!("Populate error: {e:#}");
                }
            }
        });
    }

    let app = router(AppState {
        db,
        templates: Arc::new(templates()),
        prefix,
    });
    let listener = tokio::net::TcpListener::bind((opts.host.as_str(), opts.port)).await?;
    info!("Listening on {} {}", opts.host, opts.port);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
