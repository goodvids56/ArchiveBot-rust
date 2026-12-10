//! Generates archive URL records from ArchiveBot "GO! packs" on the Internet
//! Archive.
//!
//! [`find_packs`] searches IA for packs added after a threshold,
//! [`expand_pack`] lists each pack's files, and [`archive_urls`] pairs every
//! `NAME.warc.gz` with its `NAME.json` job description to build
//! [`ArchiveUrl`] records.

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, Utc};
use futures::stream::{self, StreamExt};
use indexmap::IndexMap;
use reqwest::{Client, StatusCode};
use serde_json::Value;

use crate::archive_url::ArchiveUrl;

/// Parses the date formats a threshold may be given in.
pub fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&Utc));
    }
    for fmt in ["%Y-%m-%d %H:%M:%S %z", "%Y-%m-%d %H:%M:%S %Z"] {
        if let Ok(t) = DateTime::parse_from_str(s, fmt) {
            return Some(t.with_timezone(&Utc));
        }
    }
    let stripped = s.trim_end_matches(" UTC");
    if let Ok(t) = NaiveDateTime::parse_from_str(stripped, "%Y-%m-%d %H:%M:%S") {
        return Some(t.and_utc());
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .map(|d| d.and_hms_opt(0, 0, 0).unwrap().and_utc())
}

/// The advanced-search URL for packs added strictly after `threshold`.
pub fn search_url(threshold: Option<&str>, limit: usize) -> String {
    let mut query = vec![
        "title:(archivebot go pack)".to_string(),
        "collection:(archivebot)".to_string(),
    ];
    if let Some(t) = threshold {
        match parse_time(t) {
            // IA's search has no exclusive ranges, so add one second.
            Some(t) => query.push(format!(
                "addeddate:[{} TO null]",
                (t + TimeDelta::seconds(1)).format("%Y-%m-%dT%H:%M:%SZ")
            )),
            None => tracing::error!("{t} could not be parsed as a time; skipping threshold"),
        }
    }
    let q: String = url_form(&query.join(" AND "));
    format!(
        "https://archive.org/advancedsearch.php?q={q}&output=json&rows={limit}&fl[]=identifier&sort[]=addeddate+asc"
    )
}

/// `application/x-www-form-urlencoded` encoding, as Rack's `build_query` does it.
fn url_form(s: &str) -> String {
    const FORM: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'*')
        .remove(b'-')
        .remove(b'.')
        .remove(b'_');
    percent_encoding::utf8_percent_encode(s, FORM)
        .to_string()
        .replace("%20", "+")
}

/// Pack URLs in ascending addeddate order.
pub async fn find_packs(
    client: &Client,
    threshold: Option<&str>,
    limit: usize,
) -> anyhow::Result<Vec<String>> {
    let url = search_url(threshold, limit);
    let resp = client.get(&url).send().await?;
    tracing::info!("GET {url}: {}", resp.status().as_u16());
    if !resp.status().is_success() {
        anyhow::bail!(
            "Expected 2xx from IA advanced search, got {} instead",
            resp.status().as_u16()
        );
    }
    let json: Value = resp.json().await?;
    Ok(json["response"]["docs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["identifier"].as_str())
        .map(|id| format!("https://archive.org/details/{id}?output=json"))
        .collect())
}

/// The latest `addeddate` of a pack (IA dates are UTC).
pub fn latest_addeddate(json: &Value) -> Option<DateTime<Utc>> {
    json["metadata"]["addeddate"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|d| NaiveDateTime::parse_from_str(d, "%Y-%m-%d %H:%M:%S").ok())
        .map(|d| d.and_utc())
        .max()
}

/// Download URLs of every file in a pack.  The download redirector is used
/// so links survive IA moving data between servers.
pub fn urls_in_json(json: &Value) -> Vec<String> {
    let identifier = json["metadata"]["identifier"]
        .get(0)
        .and_then(Value::as_str)
        .unwrap_or("");
    json["files"]
        .as_object()
        .map(|files| {
            files
                .keys()
                .map(|k| format!("https://archive.org/download/{identifier}{k}"))
                .collect()
        })
        .unwrap_or_default()
}

/// One expanded pack.
#[derive(Debug, Clone)]
pub struct ExpandedPack {
    pub pack_url: String,
    pub status: Option<StatusCode>,
    pub ok: bool,
    pub addeddate: Option<DateTime<Utc>>,
    pub urls: Vec<String>,
}

/// Expands packs into their file URLs, four at a time, preserving order.
pub async fn expand_packs(client: &Client, pack_urls: Vec<String>) -> Vec<ExpandedPack> {
    stream::iter(pack_urls)
        .map(|pu| async move { expand_pack(client, pu).await })
        .buffered(4)
        .collect()
        .await
}

pub async fn expand_pack(client: &Client, pack_url: String) -> ExpandedPack {
    let failed = |status| ExpandedPack {
        pack_url: pack_url.clone(),
        status,
        ok: false,
        addeddate: None,
        urls: vec![],
    };
    let resp = match client.get(&pack_url).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("GET {pack_url}: {e}");
            return failed(None);
        }
    };
    let status = resp.status();
    if !status.is_success() {
        return failed(Some(status));
    }
    match resp.json::<Value>().await {
        Ok(json) => ExpandedPack {
            pack_url: pack_url.clone(),
            status: Some(status),
            ok: true,
            addeddate: latest_addeddate(&json),
            urls: urls_in_json(&json),
        },
        Err(_) => failed(Some(status)),
    }
}

#[derive(Debug, Default, Clone)]
struct UrlSet {
    warc_url: Option<String>,
    json_url: Option<String>,
}

/// Pairs `BASENAME.warc.gz` with `BASENAME.json`, dropping incomplete pairs.
fn pair_urls(urls: &[String]) -> (Vec<(String, String)>, usize) {
    let mut mapping: IndexMap<String, UrlSet> = IndexMap::new();
    for url in urls {
        let path = url.strip_prefix('/').unwrap_or(url);
        if let Some(bn) = path.strip_suffix(".warc.gz") {
            mapping.entry(bn.to_string()).or_default().warc_url = Some(url.clone());
        } else if let Some(bn) = path.strip_suffix(".json") {
            mapping.entry(bn.to_string()).or_default().json_url = Some(url.clone());
        }
    }
    let total = mapping.len();
    let complete: Vec<_> = mapping
        .into_values()
        .filter_map(|s| Some((s.warc_url?, s.json_url?)))
        .collect();
    let discarded = total - complete.len();
    (complete, discarded)
}

/// Builds archive URL records for a pack's files.  Returns the records and
/// whether any fetch failed.
pub async fn archive_urls(client: &Client, urls: &[String]) -> (Vec<ArchiveUrl>, bool) {
    let (pairs, discarded) = pair_urls(urls);
    if discarded > 0 {
        tracing::warn!("Discarded {discarded} incomplete URL pairs");
    }

    let results: Vec<_> = stream::iter(pairs)
        .map(|(warc_url, json_url)| async move {
            let json = client.get(&json_url).send().await;
            let head = client.head(&warc_url).send().await;
            (warc_url, json_url, json, head)
        })
        .buffered(8)
        .collect()
        .await;

    let mut erroneous = false;
    let mut out = Vec::new();
    for (warc_url, json_url, json, head) in results {
        let (Ok(json), Ok(head)) = (json, head) else {
            erroneous = true;
            continue;
        };
        if !json.status().is_success() || !head.status().is_success() {
            erroneous = true;
            continue;
        }
        let warc_size = head
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let doc: Value = match json.json().await {
            Ok(d) => d,
            Err(_) => {
                tracing::error!("{json_url} contains invalid JSON");
                continue;
            }
        };
        let record = ArchiveUrl {
            url: doc.get("url").cloned(),
            queued_at: doc.get("queued_at").cloned(),
            archive_url: Some(warc_url.clone()),
            ident: doc.get("ident").cloned(),
            file_size: warc_size.map(Value::String),
        };
        if record.is_valid() {
            out.push(record);
        } else {
            tracing::error!("ArchiveUrl for {warc_url} is invalid; skipping import");
        }
    }
    (out, erroneous)
}

/// Where [`run_check`] stores its results.
#[allow(async_fn_in_trait)]
pub trait Recorder {
    async fn record_archive_urls(&mut self, urls: &[ArchiveUrl]) -> bool;
    async fn record_failed_pack_url(&mut self, pack_url: &str);
    async fn set_latest_addeddate(&mut self, addeddate: Option<DateTime<Utc>>);
}

/// Processes every pack added after `latest_addeddate`.
pub async fn run_check(
    client: &Client,
    latest_addeddate: Option<&str>,
    recorder: &mut impl Recorder,
) -> anyhow::Result<()> {
    let packs = find_packs(client, latest_addeddate, 1000).await?;
    for pack in expand_packs(client, packs).await {
        tracing::info!("Processing {} ({} URLs)", pack.pack_url, pack.urls.len());
        if pack.ok {
            let (urls, mut errored) = archive_urls(client, &pack.urls).await;
            errored |= !recorder.record_archive_urls(&urls).await;
            if errored {
                tracing::error!("{} did not completely process", pack.pack_url);
                recorder.record_failed_pack_url(&pack.pack_url).await;
            } else {
                tracing::info!(
                    "Successfully processed {} (addeddate: {:?})",
                    pack.pack_url,
                    pack.addeddate
                );
                recorder.set_latest_addeddate(pack.addeddate).await;
            }
        } else {
            tracing::error!(
                "Fetch {} failed with response code {}",
                pack.pack_url,
                pack.status
                    .map(|s| s.as_u16().to_string())
                    .unwrap_or_else(|| "(none)".into())
            );
            recorder.record_failed_pack_url(&pack.pack_url).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn search_url_adds_one_second() {
        let u = search_url(Some("2013-11-24 15:43:19 UTC"), 1000);
        assert!(
            u.contains("addeddate%3A%5B2013-11-24T15%3A43%3A20Z+TO+null%5D"),
            "{u}"
        );
        assert!(u.ends_with("&rows=1000&fl[]=identifier&sort[]=addeddate+asc"));
    }

    #[test]
    fn pairs_warcs_with_json() {
        let urls: Vec<String> = ["a/x.warc.gz", "a/x.json", "a/y.warc.gz", "a/z.txt"]
            .map(String::from)
            .to_vec();
        let (pairs, discarded) = pair_urls(&urls);
        assert_eq!(
            pairs,
            vec![("a/x.warc.gz".to_string(), "a/x.json".to_string())]
        );
        assert_eq!(discarded, 1);
    }

    #[test]
    fn pack_metadata() {
        let j = json!({
            "metadata": {"identifier": ["archivebot_go_001"], "addeddate": ["2013-11-24 15:43:19", "2014-01-01 00:00:00"]},
            "files": {"/a.warc.gz": {}, "/a.json": {}}
        });
        assert_eq!(
            latest_addeddate(&j).unwrap().to_rfc3339(),
            "2014-01-01T00:00:00+00:00"
        );
        assert_eq!(
            urls_in_json(&j),
            vec![
                "https://archive.org/download/archivebot_go_001/a.warc.gz",
                "https://archive.org/download/archivebot_go_001/a.json",
            ]
        );
    }
}
