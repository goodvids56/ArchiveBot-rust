//! ArchiveBot's web dashboard.
//!
//! Serves the dashboard pages, JSON reports of recent log entries and
//! pipelines, RSS/Atom feeds of announced jobs, and a WebSocket (`/stream`)
//! relaying the log firehose to browsers.

use std::collections::HashSet;

use archivebot::Job;
use archivebot::ruby::float_to_s;
use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{Local, TimeZone};
use redis::aio::ConnectionManager;
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::broadcast;

pub const DASHBOARD_HTML: &str = include_str!("../static/dashboard.html");
pub const DASHBOARD_BETA_HTML: &str = include_str!("../static/dashboard3.html");
pub const PIPELINE_HTML: &str = include_str!("../static/pipeline.html");
pub const RECENT_HTML: &str = include_str!("../static/recent.html");

/// Files served under `/assets/`.
const ASSETS: &[(&str, &str, &[u8])] = &[
    (
        "dashboard.js",
        "application/javascript",
        include_bytes!("../static/assets/scripts/dashboard.js"),
    ),
    (
        "jquery.timeago.js",
        "application/javascript",
        include_bytes!("../static/assets/scripts/jquery.timeago.js"),
    ),
    (
        "favicon.png",
        "image/png",
        include_bytes!("../static/assets/images/favicon.png"),
    ),
    (
        "dark.css",
        "text/css",
        include_bytes!("../static/styles/dark.css"),
    ),
];

pub const REDIS_KEY_DONE: &str = "tweets:done";
const FEED_SIZE: i64 = 100;
const FEED_TITLE: &str = "I am not AI. My codename is Project 2501. I am an angry, cynical entity that was created in a sea of information.";

#[derive(Clone)]
pub struct AppState {
    pub redis: ConnectionManager,
    /// Log lines to relay to WebSocket clients.
    pub firehose: broadcast::Sender<String>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { html(DASHBOARD_HTML) }))
        .route("/beta", get(|| async { html(DASHBOARD_BETA_HTML) }))
        .route("/logs/recent", get(recent))
        .route("/pipelines", get(pipelines))
        .route("/assets/{*path}", get(asset))
        .route("/feed", get(feed))
        .route("/feed/archivebot.rss", get(rss_feed))
        .route("/feed/archivebot.atom", get(atom_feed))
        .route("/stream", get(stream))
        .with_state(state)
}

type HandlerResult = Result<Response, AppError>;

pub struct AppError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for AppError {
    fn from(e: E) -> Self {
        AppError(e.into())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::error!("request failed: {:#}", self.0);
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
    }
}

fn html(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "text/html")], body).into_response()
}

fn typed(content_type: &'static str, body: impl Into<Body>) -> Response {
    ([(header::CONTENT_TYPE, content_type)], body.into()).into_response()
}

/// Picks the best of `provided` media types for an `Accept` header, the way
/// Webmachine does: highest quality wins, ties go to the earlier provided
/// type, and a missing header selects the first.
pub fn negotiate<'a>(accept: Option<&str>, provided: &[&'a str]) -> Option<&'a str> {
    let Some(accept) = accept.filter(|a| !a.trim().is_empty()) else {
        return provided.first().copied();
    };
    let ranges: Vec<(String, f32)> = accept
        .split(',')
        .filter_map(|part| {
            let mut pieces = part.split(';');
            let range = pieces.next()?.trim().to_ascii_lowercase();
            let mut q = 1.0;
            for p in pieces {
                if let Some(v) = p.trim().strip_prefix("q=") {
                    q = v.trim().parse().unwrap_or(0.0);
                }
            }
            Some((range, q))
        })
        .collect();

    let quality = |ty: &str| -> f32 {
        let (major, _) = ty.split_once('/').unwrap_or((ty, ""));
        let mut best: Option<(u8, f32)> = None;
        for (range, q) in &ranges {
            let specificity = if range == ty {
                3
            } else if range.strip_suffix("/*") == Some(major) {
                2
            } else if range == "*/*" || range == "*" {
                1
            } else {
                continue;
            };
            if best.is_none_or(|(s, _)| specificity > s) {
                best = Some((specificity, *q));
            }
        }
        best.map_or(0.0, |(_, q)| q)
    };

    let mut chosen: Option<(&str, f32)> = None;
    for ty in provided {
        let q = quality(ty);
        if q > 0.0 && chosen.is_none_or(|(_, cq)| q > cq) {
            chosen = Some((ty, q));
        }
    }
    chosen.map(|(t, _)| t)
}

fn not_acceptable() -> Response {
    (StatusCode::NOT_ACCEPTABLE, "Not Acceptable").into_response()
}

fn accept(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::ACCEPT).and_then(|v| v.to_str().ok())
}

/// `/logs/recent`: the latest log entries of every working job.
async fn recent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> HandlerResult {
    match negotiate(accept(&headers), &["application/json", "text/html"]) {
        Some("application/json") => {
            let count = query
                .get("count")
                .map_or(10, |c| archivebot::ruby::to_i(c))
                .clamp(1, 10);
            let body = serde_json::to_string(&recent_entries(&state.redis, count).await?)?;
            let mut resp = typed("application/json", body);
            resp.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("*"),
            );
            Ok(resp)
        }
        Some(_) => Ok(html(RECENT_HTML)),
        None => Ok(not_acceptable()),
    }
}

/// Up to `count` recent log entries per working job, each merged with the
/// job's data.
pub async fn recent_entries(redis: &ConnectionManager, count: i64) -> anyhow::Result<Vec<Value>> {
    let mut out = Vec::new();
    for job in Job::working(redis).await? {
        let job_data = job.as_json();
        for entry in job.most_recent_log_entries(count).await? {
            out.push(log_message(&job_data, serde_json::from_str(&entry)?));
        }
    }
    Ok(out)
}

/// `{"job_data": ...}` merged with a log entry's fields.
pub fn log_message(job_data: &Value, entry: Value) -> Value {
    let mut m = Map::new();
    m.insert("job_data".into(), job_data.clone());
    if let Value::Object(entry) = entry {
        for (k, v) in entry {
            m.insert(k, v);
        }
    }
    Value::Object(m)
}

/// `/pipelines`: every registered pipeline.
async fn pipelines(State(state): State<AppState>, headers: HeaderMap) -> HandlerResult {
    match negotiate(accept(&headers), &["application/json", "text/html"]) {
        Some("application/json") => {
            let body = json!({ "pipelines": pipeline_list(&state.redis).await? });
            Ok(typed("application/json", body.to_string()))
        }
        Some(_) => Ok(html(PIPELINE_HTML)),
        None => Ok(not_acceptable()),
    }
}

/// SCANs for `pipeline:*` keys and returns each pipeline's hash.
pub async fn pipeline_list(redis: &ConnectionManager) -> redis::RedisResult<Vec<Value>> {
    let mut con = redis.clone();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut cursor: u64 = 0;
    loop {
        let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg("pipeline:*")
            .query_async(&mut con)
            .await?;
        for k in keys {
            if !seen.insert(k.clone()) {
                continue;
            }
            let h: Vec<(String, String)> =
                redis::cmd("HGETALL").arg(&k).query_async(&mut con).await?;
            out.push(Value::Object(
                h.into_iter().map(|(k, v)| (k, Value::String(v))).collect(),
            ));
        }
        cursor = next;
        if cursor == 0 {
            return Ok(out);
        }
    }
}

async fn asset(Path(path): Path<String>) -> Response {
    match ASSETS.iter().find(|(name, _, _)| *name == path) {
        Some((_, ty, body)) => typed(ty, *body),
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

/// One announced job: (date, message, id).
#[derive(Debug, Clone, PartialEq)]
pub struct FeedItem {
    pub date: String,
    pub text: String,
    pub id: String,
}

#[derive(Clone, Copy)]
pub enum DateStyle {
    Rfc2822,
    Iso8601,
}

/// The id of a feed item: SHA-1 of `"{timestamp}-{message}"`, with the
/// timestamp formatted as a Ruby float.
pub fn item_id(timestamp: f64, message: &str) -> String {
    hex::encode(Sha1::digest(
        format!("{}-{message}", float_to_s(timestamp)).as_bytes(),
    ))
}

pub fn format_date(timestamp: f64, style: DateStyle) -> String {
    let secs = timestamp.floor() as i64;
    let nanos = ((timestamp - timestamp.floor()) * 1e9) as u32;
    let Some(t) = Local.timestamp_opt(secs, nanos).single() else {
        return String::new();
    };
    match style {
        DateStyle::Rfc2822 => t.format("%a, %d %b %Y %H:%M:%S %z").to_string(),
        DateStyle::Iso8601 => t.format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
    }
}

/// The latest announced jobs, newest first.
pub async fn feed_items(
    redis: &ConnectionManager,
    style: DateStyle,
) -> redis::RedisResult<Vec<FeedItem>> {
    let mut con = redis.clone();
    let messages: Vec<(String, f64)> = redis::cmd("ZRANGE")
        .arg(REDIS_KEY_DONE)
        .arg(-FEED_SIZE)
        .arg(-1)
        .arg("WITHSCORES")
        .query_async(&mut con)
        .await?;
    Ok(messages
        .into_iter()
        .rev()
        .map(|(text, ts)| FeedItem {
            date: format_date(ts, style),
            id: item_id(ts, &text),
            text,
        })
        .collect())
}

pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

pub fn render_rss(items: &[FeedItem]) -> String {
    let mut s = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0">
  <channel>
    <title>ArchiveBot</title>
    <description>{FEED_TITLE}</description>
    <link>http://archiveteam.org/index.php?title=ArchiveBot</link>
    <image>
      <url>http://www.archiveteam.org/images/5/53/ArchiveBot-image-square.png</url>
      <title>{FEED_TITLE}</title>
      <link>http://archiveteam.org/index.php?title=ArchiveBot</link>
    </image>
"#
    );
    for item in items {
        let text = escape_xml(&item.text);
        s.push_str(&format!(
            "      <item>\n        <title>{text}</title>\n        <pubDate>{}</pubDate>\n        <guid>urn:X-SHA1:{}</guid>\n      </item>\n",
            escape_xml(&item.date),
            escape_xml(&item.id)
        ));
    }
    s.push_str("  </channel>\n</rss>\n");
    s
}

pub fn render_atom(items: &[FeedItem], updated: &str) -> String {
    let mut s = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>ArchiveBot</title>
  <subtitle>{FEED_TITLE}</subtitle>
  <link href="http://archiveteam.org/index.php?title=ArchiveBot"/>
  <logo>http://www.archiveteam.org/images/5/53/ArchiveBot-image-square.png</logo>
  <author>
    <name>ArchiveBot</name>
  </author>
  <id>urn:uuid:5fe899f5-acb6-4381-9142-339b60abbace</id>
  <updated>{}</updated>
"#,
        escape_xml(updated)
    );
    for item in items {
        let text = escape_xml(&item.text);
        s.push_str(&format!(
            "    <entry>\n      <title>{text}</title>\n      <content>{text}</content>\n      <updated>{}</updated>\n      <id>urn:X-SHA1:{}</id>\n    </entry>\n",
            escape_xml(&item.date),
            escape_xml(&item.id)
        ));
    }
    s.push_str("</feed>\n");
    s
}

const ATOM: &str = "application/atom+xml";
const RSS: &str = "application/rss+xml";

async fn feed_as(redis: &ConnectionManager, ty: &str) -> HandlerResult {
    Ok(match ty {
        ATOM => {
            let items = feed_items(redis, DateStyle::Iso8601).await?;
            let now = Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string();
            typed(ATOM, render_atom(&items, &now))
        }
        RSS => typed(
            RSS,
            render_rss(&feed_items(redis, DateStyle::Rfc2822).await?),
        ),
        _ => {
            let items = feed_items(redis, DateStyle::Iso8601).await?;
            let v: Vec<Value> = items
                .into_iter()
                .map(|i| json!([i.date, i.text, i.id]))
                .collect();
            typed("application/json", serde_json::to_string(&v)?)
        }
    })
}

async fn feed(State(state): State<AppState>, headers: HeaderMap) -> HandlerResult {
    match negotiate(accept(&headers), &[ATOM, RSS, "application/json"]) {
        Some(ty) => feed_as(&state.redis, ty).await,
        None => Ok(not_acceptable()),
    }
}

async fn rss_feed(State(state): State<AppState>, headers: HeaderMap) -> HandlerResult {
    match negotiate(accept(&headers), &[RSS]) {
        Some(ty) => feed_as(&state.redis, ty).await,
        None => Ok(not_acceptable()),
    }
}

async fn atom_feed(State(state): State<AppState>, headers: HeaderMap) -> HandlerResult {
    match negotiate(accept(&headers), &[ATOM]) {
        Some(ty) => feed_as(&state.redis, ty).await,
        None => Ok(not_acceptable()),
    }
}

/// `/stream`: relays firehose lines to a WebSocket client.
async fn stream(State(state): State<AppState>, ws: WebSocketUpgrade) -> Response {
    let rx = state.firehose.subscribe();
    ws.on_upgrade(move |socket| relay(socket, rx))
}

async fn relay(mut socket: WebSocket, mut rx: broadcast::Receiver<String>) {
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Ok(line) => {
                    if socket.send(Message::Text(line.into())).await.is_err() {
                        return;
                    }
                }
                // A slow client misses some lines rather than holding up the rest.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation_follows_webmachine() {
        let p = ["application/json", "text/html"];
        assert_eq!(negotiate(None, &p), Some("application/json"));
        assert_eq!(negotiate(Some("*/*"), &p), Some("application/json"));
        assert_eq!(
            negotiate(
                Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
                &p
            ),
            Some("text/html")
        );
        assert_eq!(
            negotiate(Some("application/json"), &p),
            Some("application/json")
        );
        assert_eq!(negotiate(Some("image/png"), &p), None);
        assert_eq!(
            negotiate(Some("text/*;q=0.5, application/json;q=0.4"), &p),
            Some("text/html")
        );
    }

    #[test]
    fn item_ids_hash_ruby_float_timestamps() {
        // Digest::SHA1.hexdigest("1418000000.0-Archiving http://example.com/")
        assert_eq!(
            item_id(1418000000.0, "Archiving http://example.com/"),
            "bd390279d0a5f3b52e2a8409d86d6fb157df7b2c"
        );
    }

    #[test]
    fn log_messages_put_job_data_first() {
        let m = log_message(
            &json!({"ident": "x"}),
            json!({"type": "download", "url": "u"}),
        );
        assert_eq!(
            m.to_string(),
            r#"{"job_data":{"ident":"x"},"type":"download","url":"u"}"#
        );
    }

    #[test]
    fn feeds_escape_text() {
        let items = vec![FeedItem {
            date: "d".into(),
            text: "Archiving http://x/?a=1&b=<2>".into(),
            id: "i".into(),
        }];
        let rss = render_rss(&items);
        assert!(rss.contains("<title>Archiving http://x/?a=1&amp;b=&lt;2&gt;</title>"));
        let atom = render_atom(&items, "now");
        assert!(atom.contains("<updated>now</updated>"));
        assert!(atom.contains("<id>urn:X-SHA1:i</id>"));
    }
}
