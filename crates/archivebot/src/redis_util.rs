//! Redis connection helpers.

use redis::aio::ConnectionManager;

/// The default Redis URL: `$REDIS_URL`, or a local server.
pub fn default_url() -> String {
    std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://localhost:6379/0".to_string())
}

/// Opens an auto-reconnecting, cloneable Redis connection.
pub async fn connect(url: &str) -> redis::RedisResult<ConnectionManager> {
    let client = redis::Client::open(url)?;
    client.get_connection_manager().await
}
