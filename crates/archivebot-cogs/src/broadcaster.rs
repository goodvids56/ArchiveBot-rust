//! Listens for job updates and forwards them to the Twitter announcer.

use std::sync::Arc;
use std::time::Duration;

use archivebot::Job;
use futures::StreamExt;
use redis::aio::ConnectionManager;
use tracing::{error, info, warn};

use crate::twitter::Tweeter;

/// Subscribes to `channel` (the log channel, on which updated job idents are
/// published) and hands each updated job to the tweeter.  Reconnects forever.
pub async fn run(
    redis_url: String,
    channel: String,
    redis: ConnectionManager,
    tweeter: Option<Arc<Tweeter>>,
) {
    loop {
        if let Err(e) = listen(&redis_url, &channel, &redis, tweeter.as_deref()).await {
            warn!("broadcaster disconnected ({e}); reconnecting in 5 seconds");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn listen(
    redis_url: &str,
    channel: &str,
    redis: &ConnectionManager,
    tweeter: Option<&Tweeter>,
) -> redis::RedisResult<()> {
    let client = redis::Client::open(redis_url)?;
    let mut pubsub = client.get_async_pubsub().await?;
    pubsub.subscribe(channel).await?;
    info!("broadcaster subscribed to {channel}");
    let mut messages = pubsub.on_message();
    while let Some(msg) = messages.next().await {
        let ident: String = match msg.get_payload() {
            Ok(i) => i,
            Err(e) => {
                warn!("ignoring undecodable update: {e}");
                continue;
            }
        };
        let Some(tweeter) = tweeter else { continue };
        match Job::from_ident(&ident, redis).await {
            Ok(Some(job)) => {
                if let Err(e) = tweeter.process(&job).await {
                    error!("queueing tweet for {ident}: {e}");
                }
            }
            Ok(None) => {}
            Err(e) => error!("loading job {ident}: {e}"),
        }
    }
    Err(redis::RedisError::from((
        redis::ErrorKind::Io,
        "subscription ended",
    )))
}
