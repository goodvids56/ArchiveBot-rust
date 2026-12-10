//! ArchiveBot's IRC bot.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use archivebot::couchdb::{Couchdb, Credentials};
use archivebot::finish_messages::generate_messages;
use archivebot::redis_util;
use archivebot::ruby_uri::RubyUri;
use archivebot_bot::brain::{Brain, MessageContext, Outgoing};
use archivebot_bot::commands;
use clap::Parser;
use fancy_regex::Regex;
use futures::StreamExt;
use irc::client::data::AccessLevel;
use irc::client::prelude::*;
use redis::aio::ConnectionManager;
use tracing::{error, info, warn};

#[derive(Parser, Debug)]
#[command(name = "archivebot", about = "ArchiveBot's IRC interface")]
struct Opts {
    /// IRC server, expressed as a URI (irc://SERVER:PORT or ircs://SERVER:PORT for TLS)
    #[arg(short, long)]
    server: String,

    /// Nick to use
    #[arg(short, long, default_value = "ArchiveBot")]
    nick: String,

    /// Comma-separated list of channels
    #[arg(short, long)]
    channels: String,

    /// Comma-separated list of acceptable URI schemes
    #[arg(long, default_value = "http,https,ftp")]
    schemes: String,

    /// URL of Redis server
    #[arg(
        short,
        long,
        env = "REDIS_URL",
        default_value = "redis://localhost:6379/0"
    )]
    redis: String,

    /// IRC server password
    #[arg(short, long)]
    password: Option<String>,

    /// URL of CouchDB database
    #[arg(
        short,
        long,
        env = "COUCHDB_URL",
        default_value = "http://localhost:5984/archivebot"
    )]
    db: String,

    /// Credentials for CouchDB database (USERNAME:PASSWORD)
    #[arg(long)]
    db_credentials: Option<String>,
}

/// How often finish notifications are announced.
const FINISH_CYCLE: Duration = Duration::from_secs(30);

/// Longest message body sent in one PRIVMSG, in bytes.  IRC lines are capped
/// at 512 bytes including the prefix the server adds, so leave room for it.
const MAX_MESSAGE_BYTES: usize = 400;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let opts = Opts::parse();

    let schemes: Vec<String> = split_list(&opts.schemes);
    let channels: Vec<String> = split_list(&opts.channels);
    let server = RubyUri::parse(&opts.server)
        .ok()
        .context("--server is not a valid URI")?;
    let Some(host) = server.host.clone().filter(|h| !h.is_empty()) else {
        bail!("--server must be irc://HOST:PORT or ircs://HOST:PORT");
    };
    let use_tls = server.scheme.as_deref() == Some("ircs");
    let port = server.port.map(|p| p as u16).unwrap_or(6667);

    let redis = redis_util::connect(&opts.redis)
        .await
        .context("connecting to Redis")?;
    let couchdb = Couchdb::new(
        &opts.db,
        opts.db_credentials.as_deref().map(Credentials::parse),
    )?;
    let status_url = commands::url_pattern(&schemes);
    let brain = Arc::new(Brain::new(schemes, redis.clone(), couchdb));

    let config = Config {
        nickname: Some(opts.nick.clone()),
        alt_nicks: vec![format!("{}_", opts.nick), format!("{}__", opts.nick)],
        username: Some(opts.nick.clone()),
        realname: Some(opts.nick.clone()),
        server: Some(host),
        port: Some(port),
        password: opts.password.clone(),
        use_tls: Some(use_tls),
        channels,
        burst_window_length: Some(8),
        max_messages_in_burst: Some(6),
        version: Some(format!("ArchiveBot {}", env!("CARGO_PKG_VERSION"))),
        ..Config::default()
    };

    let status_url = Arc::new(status_url);
    let mut backoff = Duration::from_secs(5);
    loop {
        match run(&config, brain.clone(), status_url.clone(), redis.clone()).await {
            Ok(()) => {
                warn!("disconnected from IRC");
                backoff = Duration::from_secs(5);
            }
            Err(e) => error!("IRC connection failed: {e:#}"),
        }
        info!("reconnecting in {} seconds", backoff.as_secs());
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(300));
    }
}

fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Runs one IRC session until the connection drops.
async fn run(
    config: &Config,
    brain: Arc<Brain>,
    status_url: Arc<Regex>,
    redis: ConnectionManager,
) -> anyhow::Result<()> {
    let mut client = Client::from_config(config.clone()).await?;
    client.identify()?;
    let mut stream = client.stream()?;
    let client = Arc::new(client);
    info!("connected to {}", config.server.as_deref().unwrap_or(""));

    let notifier = tokio::spawn(finish_notifier(client.clone(), redis));

    let result = async {
        while let Some(message) = stream.next().await.transpose()? {
            let Command::PRIVMSG(target, text) = &message.command else {
                continue;
            };
            let Some(nick) = message.source_nickname() else {
                continue;
            };
            let channel = target
                .starts_with(['#', '&', '+', '!'])
                .then(|| target.clone());
            let (opped, voiced) = match &channel {
                Some(chan) => access(&client, chan, nick),
                None => (false, false),
            };
            let ctx = MessageContext {
                nick: nick.to_string(),
                channel,
                opped,
                voiced,
            };
            let cmds = commands::parse(text, &status_url);
            if cmds.is_empty() {
                continue;
            }
            let (brain, client) = (brain.clone(), client.clone());
            tokio::spawn(async move {
                for cmd in cmds {
                    let (replies, result) = brain.handle(&ctx, cmd).await;
                    for out in replies.0 {
                        send(&client, &ctx, out);
                    }
                    if let Err(e) = result {
                        error!("error handling command from {}: {e:#}", ctx.nick);
                    }
                }
            });
        }
        anyhow::Ok(())
    }
    .await;

    notifier.abort();
    result
}

/// Whether `nick` is opped and whether they are voiced in `chan`.
fn access(client: &Client, chan: &str, nick: &str) -> (bool, bool) {
    let Some(users) = client.list_users(chan) else {
        return (false, false);
    };
    let Some(user) = users
        .iter()
        .find(|u| u.get_nickname().eq_ignore_ascii_case(nick))
    else {
        return (false, false);
    };
    let levels = user.access_levels();
    let opped = levels.iter().any(|l| {
        matches!(
            l,
            AccessLevel::Owner | AccessLevel::Admin | AccessLevel::Oper
        )
    });
    let voiced = levels.iter().any(|l| matches!(l, AccessLevel::Voice));
    (opped, voiced)
}

fn send(client: &Client, ctx: &MessageContext, out: Outgoing) {
    let (target, text) = match (out, &ctx.channel) {
        (Outgoing::Reply(t), Some(chan)) => (chan.clone(), format!("{}: {t}", ctx.nick)),
        (Outgoing::Reply(t), None) | (Outgoing::Privmsg(t), _) => (ctx.nick.clone(), t),
        (Outgoing::Channel(t), Some(chan)) => (chan.clone(), t),
        (Outgoing::Channel(t), None) => (ctx.nick.clone(), t),
    };
    say(client, &target, &text);
}

/// Sends a message, stripping control characters and splitting it into
/// lines that fit within IRC's limits.
fn say(client: &Client, target: &str, text: &str) {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    for line in split_message(&clean, MAX_MESSAGE_BYTES) {
        if let Err(e) = client.send_privmsg(target, line) {
            error!("failed to send to {target}: {e}");
        }
    }
}

/// Splits `text` into pieces of at most `max` bytes, preferring to break at
/// spaces.
fn split_message(text: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while rest.len() > max {
        let mut cut = max;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if let Some(space) = rest[..cut].rfind(' ').filter(|&i| i > max / 2) {
            cut = space;
        }
        out.push(&rest[..cut]);
        rest = rest[cut..].trim_start_matches(' ');
    }
    if !rest.is_empty() || out.is_empty() {
        out.push(rest);
    }
    out
}

/// Every [`FINISH_CYCLE`], announces jobs that finished or were aborted.
async fn finish_notifier(client: Arc<Client>, mut redis: ConnectionManager) {
    let mut interval = tokio::time::interval(FINISH_CYCLE);
    interval.tick().await;
    loop {
        interval.tick().await;
        let mut infos = Vec::new();
        loop {
            let data: Option<String> = match redis::cmd("LPOP")
                .arg("finish_notifications")
                .query_async(&mut redis)
                .await
            {
                Ok(d) => d,
                Err(e) => {
                    error!("reading finish notifications: {e}");
                    None
                }
            };
            let Some(data) = data else { break };
            match serde_json::from_str(&data) {
                Ok(v) => infos.push(v),
                Err(e) => warn!("ignoring malformed finish notification: {e}"),
            }
        }
        for (channel, msgs) in generate_messages(&infos) {
            let Some(channel) = channel else { continue };
            for msg in msgs {
                say(&client, &channel, &msg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::split_message;

    #[test]
    fn short_messages_are_not_split() {
        assert_eq!(split_message("hello", 10), vec!["hello"]);
        assert_eq!(split_message("", 10), vec![""]);
    }

    #[test]
    fn long_messages_split_at_spaces() {
        assert_eq!(
            split_message("aaaa bbbb cccc", 9),
            vec!["aaaa bbbb", "cccc"]
        );
    }

    #[test]
    fn splits_respect_char_boundaries() {
        let parts = split_message("ééééé", 3);
        assert!(parts.iter().all(|p| p.len() <= 3));
        assert_eq!(parts.concat(), "ééééé");
    }
}
