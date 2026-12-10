//! ArchiveBot's plumbing: small tools that react to job updates.
//!
//! Most tools read job idents, one per line, and act on each job.  The
//! idents normally come from `updates-listener`, which prints the idents
//! published on the updates channel; every such tool can also subscribe to
//! the channel itself (see [`for_each_update`]).

use std::io::Write;

use archivebot::ruby::{self, float_to_s};
use archivebot::unix_time;
use futures::StreamExt;
use redis::aio::ConnectionManager;
use serde_json::{Map, Value};

pub type R<T = ()> = anyhow::Result<T>;

/// Merges a job's hash (plus its ident) into a log entry as `job_data`.
pub fn aggregate(entry: Value, job: &[(String, String)], ident: &str) -> Value {
    let mut job_data: Map<String, Value> = job
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    job_data.insert("ident".into(), Value::String(ident.to_string()));
    let mut m = match entry {
        Value::Object(m) => m,
        other => {
            let mut m = Map::new();
            m.insert("entry".into(), other);
            m
        }
    };
    m.insert("job_data".into(), Value::Object(job_data));
    Value::Object(m)
}

/// Parses a log entry, which may hold several concatenated JSON documents.
pub fn parse_entries(s: &str) -> Vec<Value> {
    serde_json::Deserializer::from_str(s)
        .into_iter::<Value>()
        .filter_map(Result::ok)
        .collect()
}

async fn hgetall(
    con: &mut ConnectionManager,
    key: &str,
) -> redis::RedisResult<Vec<(String, String)>> {
    redis::cmd("HGETALL").arg(key).query_async(con).await
}

fn field<'a>(h: &'a [(String, String)], k: &str) -> Option<&'a str> {
    h.iter().find(|(f, _)| f == k).map(|(_, v)| v.as_str())
}

/// Entries of `log_key` scored after `start` (exclusive).
async fn entries_after(
    con: &mut ConnectionManager,
    log_key: &str,
    start: Option<&str>,
) -> redis::RedisResult<Vec<(String, f64)>> {
    let min = match start.filter(|s| !s.is_empty()) {
        Some(s) => format!("({}", float_to_s(ruby::to_f(s))),
        None => "-inf".to_string(),
    };
    redis::cmd("ZRANGEBYSCORE")
        .arg(log_key)
        .arg(min)
        .arg("+inf")
        .arg("WITHSCORES")
        .query_async(con)
        .await
}

/// `analyze-logs`: counts response codes and errors in new log entries.
pub async fn analyze(con: &mut ConnectionManager, ident: &str) -> R {
    let (log_key, start): (Option<String>, Option<String>) = redis::cmd("HMGET")
        .arg(ident)
        .arg("log_key")
        .arg("last_analyzed_log_entry")
        .query_async(con)
        .await?;
    let Some(log_key) = log_key else {
        return Ok(());
    };
    let resps = entries_after(con, &log_key, start.as_deref()).await?;
    let Some(&(_, most_recent)) = resps.last() else {
        return Ok(());
    };

    let mut counts = [0i64; 6];
    let mut errors = 0;
    for (resp, _) in &resps {
        for obj in parse_entries(resp) {
            if obj.get("type").and_then(Value::as_str) != Some("download") {
                continue;
            }
            if ruby::truthy(obj.get("is_error")) {
                errors += 1;
            }
            let code = ruby::value_to_i(obj.get("response_code"));
            let bucket = match code {
                100..=199 => 0,
                200..=299 => 1,
                300..=399 => 2,
                400..=499 => 3,
                500..=599 => 4,
                _ => 5,
            };
            counts[bucket] += 1;
        }
    }

    let mut pipe = redis::pipe();
    for (name, n) in ["r1xx", "r2xx", "r3xx", "r4xx", "r5xx", "runk"]
        .iter()
        .zip(counts)
    {
        pipe.cmd("HINCRBY").arg(ident).arg(*name).arg(n).ignore();
    }
    pipe.cmd("HINCRBY")
        .arg(ident)
        .arg("error_count")
        .arg(errors)
        .ignore();
    pipe.exec_async(con).await?;
    redis::cmd("HSET")
        .arg(ident)
        .arg("last_analyzed_log_entry")
        .arg(float_to_s(most_recent))
        .exec_async(con)
        .await?;
    Ok(())
}

/// `log-firehose`: writes not-yet-broadcast log entries, merged with job
/// data, as JSON lines.  Returns the lines.
pub async fn broadcast_lines(con: &mut ConnectionManager, ident: &str) -> R<Vec<String>> {
    let job = hgetall(con, ident).await?;
    let Some(log_key) = field(&job, "log_key") else {
        return Ok(Vec::new());
    };
    let entries = entries_after(con, log_key, field(&job, "last_broadcasted_log_entry")).await?;
    let Some(&(_, last)) = entries.last() else {
        return Ok(Vec::new());
    };
    let lines = entries
        .iter()
        .flat_map(|(e, _)| parse_entries(e))
        .map(|e| aggregate(e, &job, ident).to_string())
        .collect();
    redis::cmd("HSET")
        .arg(ident)
        .arg("last_broadcasted_log_entry")
        .arg(float_to_s(last))
        .arg("ts")
        .arg(float_to_s(unix_time()))
        .exec_async(con)
        .await?;
    Ok(lines)
}

/// `recent-logs`: the latest `max` log entries of a job, merged with job data.
pub async fn recent_lines(con: &mut ConnectionManager, ident: &str, max: i64) -> R<Vec<String>> {
    let job = hgetall(con, ident).await?;
    let Some(log_key) = field(&job, "log_key") else {
        return Ok(Vec::new());
    };
    let entries: Vec<String> = redis::cmd("ZRANGE")
        .arg(log_key)
        .arg(-max)
        .arg(-1)
        .query_async(con)
        .await?;
    Ok(entries
        .iter()
        .flat_map(|e| parse_entries(e))
        .map(|e| aggregate(e, &job, ident).to_string())
        .collect())
}

/// Log entries are trimmed once this many are outstanding.
pub const TRIM_THRESHOLD: f64 = 500.0;

/// `trim-logs`: removes log entries every consumer has processed and returns
/// them as `IDENT ENTRY` lines.  A finished job's whole log is trimmed.
pub async fn trim(con: &mut ConnectionManager, ident: &str) -> R<Vec<String>> {
    type Fields = [Option<String>; 5];
    let [log_key, finished_at, analyzed, broadcasted, trimmed]: Fields = redis::cmd("HMGET")
        .arg(ident)
        .arg("log_key")
        .arg("finished_at")
        .arg("last_analyzed_log_entry")
        .arg("last_broadcasted_log_entry")
        .arg("last_trimmed_log_entry")
        .query_async(con)
        .await?;
    let Some(log_key) = log_key else {
        return Ok(Vec::new());
    };
    let f = |s: Option<String>| ruby::opt_to_f(s.as_deref());
    let min_last = f(analyzed).min(f(broadcasted));
    let last_trimmed = f(trimmed);

    let upto = if finished_at.is_some() {
        "+inf".to_string()
    } else if min_last - last_trimmed >= TRIM_THRESHOLD {
        float_to_s(min_last)
    } else {
        return Ok(Vec::new());
    };

    let from = float_to_s(last_trimmed);
    let entries: Vec<String> = redis::cmd("ZRANGEBYSCORE")
        .arg(&log_key)
        .arg(&from)
        .arg(&upto)
        .query_async(con)
        .await?;
    redis::cmd("ZREMRANGEBYSCORE")
        .arg(&log_key)
        .arg(&from)
        .arg(&upto)
        .exec_async(con)
        .await?;
    redis::cmd("HSET")
        .arg(ident)
        .arg("last_trimmed_log_entry")
        .arg(&upto)
        .exec_async(con)
        .await?;
    Ok(entries
        .into_iter()
        .map(|l| format!("{ident} {l}"))
        .collect())
}

/// `set-watermarks`: rounds `items_queued` up to the next multiple of this.
pub const WATERMARK_INCREMENT: i64 = 100_000;

pub fn next_watermark(val: i64, increment: i64) -> i64 {
    (val as f64 / increment as f64).ceil() as i64 * increment
}

pub async fn set_watermark(con: &mut ConnectionManager, ident: &str) -> R {
    let (w, q): (Option<String>, Option<String>) = redis::cmd("HMGET")
        .arg(ident)
        .arg("next_watermark")
        .arg("items_queued")
        .query_async(con)
        .await?;
    let Some(q) = q else { return Ok(()) };
    let watermark = ruby::opt_to_i(w.as_deref());
    let queued = ruby::to_i(&q);
    if queued > watermark {
        redis::cmd("HSET")
            .arg(ident)
            .arg("next_watermark")
            .arg(next_watermark(queued, WATERMARK_INCREMENT))
            .exec_async(con)
            .await?;
    }
    Ok(())
}

/// `record-jobs`: stores finished, not yet recorded jobs in CouchDB.
pub async fn record(
    con: &mut ConnectionManager,
    db: &archivebot::couchdb::Couchdb,
    ident: &str,
) -> R {
    let (finished_at, recorded_at): (Option<String>, Option<String>) = redis::cmd("HMGET")
        .arg(ident)
        .arg("finished_at")
        .arg("recorded_at")
        .query_async(con)
        .await?;
    if finished_at.is_none() || recorded_at.is_some() {
        return Ok(());
    }
    let hash = hgetall(con, ident).await?;
    let mut doc: Map<String, Value> = hash
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    doc.insert("ident".into(), Value::String(ident.to_string()));
    doc.insert("type".into(), Value::String("job".into()));
    let doc_id = format!("{ident}:{}", field(&hash, "queued_at").unwrap_or(""));

    let resp = db.put(&doc_id, &Value::Object(doc)).await?;
    if resp.success() {
        redis::cmd("HSET")
            .arg(ident)
            .arg("recorded_at")
            .arg(unix_time() as i64)
            .exec_async(con)
            .await?;
    }
    eprintln!("PUT {}/{doc_id} {}", db.url(), resp.status.as_u16());
    Ok(())
}

/// `status-report`: working jobs with their pipelines' health data.
pub async fn status_report(con: &mut ConnectionManager) -> R<Value> {
    let idents: Vec<String> = redis::cmd("LRANGE")
        .arg("working")
        .arg(0)
        .arg(-1)
        .query_async(con)
        .await?;
    let mut out = Vec::new();
    let mut pipelines: std::collections::HashMap<String, Value> = Default::default();
    for ident in idents {
        let rec = hgetall(con, &ident).await?;
        if rec.is_empty() {
            continue;
        }
        let pipeline = match field(&rec, "pipeline_id") {
            Some(pid) => match pipelines.get(pid) {
                Some(p) => p.clone(),
                None => {
                    let h = hgetall(con, pid).await?;
                    let p =
                        Value::Object(h.into_iter().map(|(k, v)| (k, Value::String(v))).collect());
                    pipelines.insert(pid.to_string(), p.clone());
                    p
                }
            },
            None => Value::Object(Map::new()),
        };
        let mut m = Map::new();
        m.insert("ident".into(), Value::String(ident.clone()));
        m.insert(
            "ts".into(),
            field(&rec, "ts").map_or(Value::Null, |s| Value::String(s.into())),
        );
        m.insert("pipeline".into(), pipeline);
        m.insert(
            "queued_at".into(),
            field(&rec, "queued_at").map_or(Value::Null, |s| Value::String(s.into())),
        );
        out.push(Value::Object(m));
    }
    Ok(Value::Array(out))
}

/// `reverse-pending`: reverses the pending queue atomically.  Returns false
/// if the queue changed while it was being reversed.
pub fn reverse_pending(redis_url: &str) -> R<bool> {
    // WATCH needs a dedicated connection.
    let mut con = redis::Client::open(redis_url)?.get_connection()?;
    redis::cmd("WATCH").arg("pending").exec(&mut con)?;
    let all: Vec<String> = redis::cmd("LRANGE")
        .arg("pending")
        .arg(0)
        .arg(-1)
        .query(&mut con)?;
    if all.is_empty() {
        redis::cmd("UNWATCH").exec(&mut con)?;
        return Ok(true);
    }
    let mut pipe = redis::pipe();
    pipe.atomic();
    pipe.cmd("DEL").arg("pending-new").ignore();
    for ident in &all {
        pipe.cmd("LPUSH").arg("pending-new").arg(ident).ignore();
    }
    pipe.cmd("DEL")
        .arg("pending")
        .ignore()
        .cmd("RENAME")
        .arg("pending-new")
        .arg("pending")
        .ignore();
    // EXEC returns nil if the watched key changed.
    let res: Option<()> = pipe.query(&mut con)?;
    Ok(res.is_some())
}

/// Calls `f` with each job ident: read from standard input, or, with
/// `listen`, received on the updates `channel`.
pub async fn for_each_update<F>(redis_url: &str, listen: Option<&str>, mut f: F) -> R
where
    F: AsyncFnMut(String) -> R,
{
    match listen {
        None => {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
            while let Some(line) = lines.next_line().await? {
                f(line.trim_end().to_string()).await?;
            }
        }
        Some(channel) => {
            let client = redis::Client::open(redis_url)?;
            let mut pubsub = client.get_async_pubsub().await?;
            pubsub.subscribe(channel).await?;
            let mut messages = pubsub.on_message();
            while let Some(msg) = messages.next().await {
                let ident: String = msg.get_payload()?;
                f(ident).await?;
            }
        }
    }
    Ok(())
}

/// Writes lines to standard output and flushes.  Returns false once the
/// reader has gone away.
pub fn emit(lines: &[String]) -> bool {
    let mut out = std::io::stdout().lock();
    for l in lines {
        if writeln!(out, "{l}").is_err() {
            return false;
        }
    }
    out.flush().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn watermarks_round_up() {
        assert_eq!(next_watermark(1, 100_000), 100_000);
        assert_eq!(next_watermark(100_000, 100_000), 100_000);
        assert_eq!(next_watermark(100_001, 100_000), 200_000);
    }

    #[test]
    fn aggregation_appends_job_data_with_ident() {
        let job = vec![("url".to_string(), "http://x/".to_string())];
        let v = aggregate(json!({"type": "download", "job_data": 1}), &job, "abc");
        assert_eq!(
            v.to_string(),
            r#"{"type":"download","job_data":{"url":"http://x/","ident":"abc"}}"#
        );
    }

    #[test]
    fn concatenated_json_is_split() {
        assert_eq!(
            parse_entries(r#"{"a":1}{"b":2}"#),
            vec![json!({"a":1}), json!({"b":2})]
        );
    }
}
