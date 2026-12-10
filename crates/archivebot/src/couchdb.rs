//! A small CouchDB client covering what ArchiveBot uses: document PUT, HEAD
//! and DELETE, and view queries.
//!
//! View query parameters are JSON-encoded the way CouchDB expects; a `keys`
//! parameter is sent as a POST body.

use anyhow::{Context, Result, bail};
use indexmap::IndexMap;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::{Map, Value, json};

use crate::ruby::value_to_i;

#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl Credentials {
    /// Parses `USERNAME:PASSWORD`.
    pub fn parse(s: &str) -> Self {
        let (u, p) = s.split_once(':').unwrap_or((s, ""));
        Credentials {
            username: u.to_string(),
            password: p.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Couchdb {
    base: String,
    credentials: Option<Credentials>,
    client: Client,
}

/// A parsed view response.
#[derive(Debug, Clone, Default)]
pub struct ViewResponse {
    pub rows: Vec<Value>,
}

impl ViewResponse {
    pub fn docs(&self) -> Vec<Value> {
        self.rows
            .iter()
            .filter_map(|r| r.get("doc").cloned())
            .filter(|d| !d.is_null())
            .collect()
    }
}

/// Result of a document write.
#[derive(Debug, Clone)]
pub struct WriteResponse {
    pub status: StatusCode,
    pub body: Value,
}

impl WriteResponse {
    pub fn success(&self) -> bool {
        self.status.is_success()
    }

    pub fn conflict(&self) -> bool {
        self.status == StatusCode::CONFLICT
    }
}

/// Characters escaped in a document ID path segment.
const ID_ESCAPES: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b':')
    .remove(b'@')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';')
    .remove(b'=');

fn escape_id(id: &str) -> String {
    // Design documents keep their slash; everything else is escaped.
    match id.strip_prefix("_design/") {
        Some(rest) => format!("_design/{}", utf8_percent_encode(rest, ID_ESCAPES)),
        None => utf8_percent_encode(id, ID_ESCAPES).to_string(),
    }
}

impl Couchdb {
    /// `url` is the database URL, e.g. `http://localhost:5984/archivebot`.
    /// Credentials embedded in the URL are used if none are given.
    pub fn new(url: &str, credentials: Option<Credentials>) -> Result<Self> {
        let parsed =
            reqwest::Url::parse(url).with_context(|| format!("invalid CouchDB URL {url}"))?;
        let credentials = credentials.or_else(|| {
            (!parsed.username().is_empty()).then(|| Credentials {
                username: percent_encoding::percent_decode_str(parsed.username())
                    .decode_utf8_lossy()
                    .into_owned(),
                password: percent_encoding::percent_decode_str(parsed.password().unwrap_or(""))
                    .decode_utf8_lossy()
                    .into_owned(),
            })
        });
        let mut clean = parsed.clone();
        let _ = clean.set_username("");
        let _ = clean.set_password(None);
        let base = clean.as_str().trim_end_matches('/').to_string();
        Ok(Couchdb {
            base,
            credentials,
            client: Client::new(),
        })
    }

    pub fn url(&self) -> &str {
        &self.base
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let req = self
            .client
            .request(method, format!("{}/{}", self.base, path));
        match &self.credentials {
            Some(c) => req.basic_auth(&c.username, Some(&c.password)),
            None => req,
        }
    }

    /// PUTs a document.  Failures are reported in the response, not as errors.
    pub async fn put(&self, id: &str, doc: &Value) -> Result<WriteResponse> {
        let resp = self
            .request(Method::PUT, &escape_id(id))
            .json(doc)
            .send()
            .await?;
        let status = resp.status();
        let body = resp.json().await.unwrap_or(Value::Null);
        Ok(WriteResponse { status, body })
    }

    /// PUTs a document, failing on any non-success status.
    pub async fn put_strict(&self, id: &str, doc: &Value) -> Result<WriteResponse> {
        let r = self.put(id, doc).await?;
        if !r.success() {
            bail!("PUT {id} failed with {}: {}", r.status, r.body);
        }
        Ok(r)
    }

    /// Returns the current revision of a document, if it exists.
    pub async fn head_rev(&self, id: &str) -> Result<(StatusCode, Option<String>)> {
        let resp = self.request(Method::HEAD, &escape_id(id)).send().await?;
        let status = resp.status();
        let rev = status
            .is_success()
            .then(|| {
                resp.headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v.replace('"', ""))
            })
            .flatten();
        Ok((status, rev))
    }

    pub async fn delete(&self, id: &str, rev: Option<&str>) -> Result<WriteResponse> {
        let mut req = self.request(Method::DELETE, &escape_id(id));
        if let Some(rev) = rev {
            req = req.query(&[("rev", rev)]);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body = resp.json().await.unwrap_or(Value::Null);
        Ok(WriteResponse { status, body })
    }

    /// Queries `design/view` (e.g. `jobs/history`).
    pub async fn view(&self, view: &str, params: &[(&str, Value)]) -> Result<ViewResponse> {
        let (design, name) = view.split_once('/').context("view must be DESIGN/VIEW")?;
        let path = format!("_design/{design}/_view/{name}");
        let mut query = Vec::new();
        let mut keys = None;
        for (k, v) in params {
            match (*k, v) {
                ("keys", v) => keys = Some(v.clone()),
                ("key" | "startkey" | "endkey" | "start_key" | "end_key", v) => {
                    query.push((k.to_string(), v.to_string()))
                }
                (_, Value::String(s)) => query.push((k.to_string(), s.clone())),
                (_, v) => query.push((k.to_string(), v.to_string())),
            }
        }
        let req = match keys {
            Some(keys) => self
                .request(Method::POST, &path)
                .query(&query)
                .json(&json!({ "keys": keys })),
            None => self.request(Method::GET, &path).query(&query),
        };
        let resp = req.send().await?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            bail!("view {view} failed with {status}: {body}");
        }
        let rows = body
            .get("rows")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(ViewResponse { rows })
    }

    /// Job and archive-URL records for a URL, newest first, grouped by
    /// (url, queue time).  Each group is the job document with an
    /// `archive_urls` array of the matching archive URL documents.
    pub async fn history(&self, url: &str) -> Result<Vec<Value>> {
        let resp = self
            .view(
                "jobs/history",
                &[
                    ("descending", json!(true)),
                    ("include_docs", json!(true)),
                    ("key", json!(url)),
                ],
            )
            .await?;
        Ok(group_history(resp.docs()))
    }

    pub async fn latest_job_record(&self, url: &str) -> Result<Option<Value>> {
        Ok(self.history(url).await?.into_iter().next())
    }

    /// Number of recorded attempts on URLs that have `url` as a prefix.
    pub async fn attempts_on_children(&self, url: &str) -> Result<i64> {
        let resp = self
            .view(
                "jobs/by_url_and_queue_time",
                &[
                    ("reduce", json!(true)),
                    ("startkey", json!([url, 0])),
                    ("endkey", json!([format!("{url}\u{FFFF}"), "a"])),
                ],
            )
            .await?;
        Ok(resp
            .rows
            .first()
            .and_then(|r| r.get("value"))
            .and_then(|v| v.get(0))
            .map(|v| value_to_i(Some(v)))
            .unwrap_or(0))
    }

    /// Resolves ignore set names to (set name, pattern) pairs.
    pub async fn resolve_ignore_sets(&self, names: &[String]) -> Result<Vec<(String, String)>> {
        let resp = self
            .view("ignore_patterns/by_name", &[("keys", json!(names))])
            .await?;
        Ok(resp
            .rows
            .iter()
            .filter_map(|r| {
                Some((
                    r.get("key")?.as_str()?.to_string(),
                    r.get("value")?.as_str()?.to_string(),
                ))
            })
            .collect())
    }

    pub async fn archive_urls(&self, ident: &str) -> Result<Vec<Value>> {
        let resp = self
            .view("archive_urls/by_ident", &[("key", json!(ident))])
            .await?;
        Ok(resp
            .rows
            .iter()
            .filter_map(|r| r.get("value").cloned())
            .collect())
    }

    pub async fn user_agent_for_alias(&self, alias: &str) -> Result<Option<String>> {
        let resp = self
            .view("user_agents/by_alias", &[("key", json!(alias))])
            .await?;
        Ok(resp
            .rows
            .iter()
            .find_map(|r| r.get("value")?.as_str().map(str::to_string)))
    }

    /// Records a job document under `IDENT:QUEUED_AT`.  Conflicts mean the
    /// record already exists and are ignored.
    pub async fn record_job(&self, ident: &str, queued_at: i64, doc: &Value) -> Result<()> {
        let r = self.put(&format!("{ident}:{queued_at}"), doc).await?;
        if !r.success() && !r.conflict() {
            bail!("recording job {ident} failed with {}: {}", r.status, r.body);
        }
        Ok(())
    }
}

/// The "outer join" of job and archive URL documents performed by
/// [`Couchdb::history`].
pub fn group_history(docs: Vec<Value>) -> Vec<Value> {
    let mut grouped: IndexMap<(String, i64), Vec<Value>> = IndexMap::new();
    for d in docs {
        let key = (
            d.get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            value_to_i(d.get("queued_at")),
        );
        grouped.entry(key).or_default().push(d);
    }
    grouped
        .into_values()
        .map(|group| {
            let mut h = Map::new();
            h.insert("archive_urls".into(), Value::Array(Vec::new()));
            for d in group {
                if d.get("type").and_then(Value::as_str) == Some("archive_url") {
                    if let Some(Value::Array(a)) = h.get_mut("archive_urls") {
                        a.push(d);
                    }
                } else if let Value::Object(o) = d {
                    h.extend(o);
                }
            }
            Value::Object(h)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_groups_jobs_with_archive_urls() {
        let docs = vec![
            json!({"type": "job", "url": "http://a/", "queued_at": "200", "finished_at": "300"}),
            json!({"type": "archive_url", "url": "http://a/", "queued_at": 200, "archive_url": "x.warc.gz"}),
            json!({"type": "job", "url": "http://a/", "queued_at": "100", "aborted": "true"}),
        ];
        let h = group_history(docs);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0]["finished_at"], "300");
        assert_eq!(h[0]["archive_urls"][0]["archive_url"], "x.warc.gz");
        assert_eq!(h[1]["aborted"], "true");
        assert_eq!(h[1]["archive_urls"], json!([]));
    }

    #[test]
    fn credentials_from_url() {
        let db = Couchdb::new("http://user:p%40ss@localhost:5984/archivebot", None).unwrap();
        assert_eq!(db.url(), "http://localhost:5984/archivebot");
        let c = db.credentials.unwrap();
        assert_eq!((c.username.as_str(), c.password.as_str()), ("user", "p@ss"));
    }

    #[test]
    fn ids_are_escaped() {
        assert_eq!(escape_id("ignore_patterns:blogs"), "ignore_patterns:blogs");
        assert_eq!(escape_id("a/b?c#d e"), "a%2Fb%3Fc%23d%20e");
        assert_eq!(escape_id("_design/jobs"), "_design/jobs");
    }
}
