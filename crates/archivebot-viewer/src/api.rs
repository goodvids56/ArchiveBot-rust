//! The Internet Archive's search and metadata APIs.

use anyhow::Context;
use serde_json::Value;
use tracing::info;

pub const SEARCH_URL: &str = "https://archive.org/advancedsearch.php";
pub const ITEM_URL: &str = "https://archive.org/details/";
pub const DOWNLOAD_URL: &str = "https://archive.org/download/";

#[derive(Clone)]
pub struct Api {
    client: reqwest::Client,
}

/// An item in the archivebot collection: (identifier, public date, image count).
pub type ItemListing = (String, String, Option<i64>);

impl Api {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Api {
            client: reqwest::Client::builder()
                .user_agent("ArchiveBot Viewer")
                .build()?,
        })
    }

    async fn get_json(&self, url: &str, query: &[(&str, &str)]) -> anyhow::Result<Value> {
        let req = self.client.get(url).query(query).build()?;
        info!("Fetch {}", req.url());
        let resp = self.client.execute(req).await?.error_for_status()?;
        let bytes = resp.bytes().await?;
        serde_json::from_str(&String::from_utf8_lossy(&bytes)).context("parsing JSON")
    }

    pub async fn get_item_list(&self) -> anyhow::Result<Vec<ItemListing>> {
        let mut items = Vec::new();
        for page in 1.. {
            let page = page.to_string();
            let doc = self
                .get_json(
                    SEARCH_URL,
                    &[
                        ("q", "collection:archivebot"),
                        ("fl[]", "identifier,publicdate,imagecount"),
                        ("sort[]", "addeddate asc"),
                        ("output", "json"),
                        ("rows", "100"),
                        ("page", &page),
                    ],
                )
                .await?;
            let results = doc["response"]["docs"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if results.is_empty() {
                break;
            }
            for r in results {
                let id = r["identifier"].as_str().unwrap_or_default().to_string();
                let date = r["publicdate"].as_str().unwrap_or_default().to_string();
                let images = match &r["imagecount"] {
                    Value::Number(n) => n.as_i64(),
                    Value::String(s) if !s.is_empty() => s.parse().ok(),
                    _ => None,
                };
                items.push((id, date, images));
            }
        }
        Ok(items)
    }

    /// The files of an item: (name, size).
    pub async fn get_item_files(&self, identifier: &str) -> anyhow::Result<Vec<(String, i64)>> {
        let doc = self
            .get_json(&format!("{ITEM_URL}{identifier}"), &[("output", "json")])
            .await?;
        let mut files = Vec::new();
        if let Some(map) = doc["files"].as_object() {
            for (name, info) in map {
                let size = match &info["size"] {
                    Value::String(s) => s.parse().unwrap_or(0),
                    Value::Number(n) => n.as_i64().unwrap_or(0),
                    _ => 0,
                };
                files.push((name.trim_start_matches('/').to_string(), size));
            }
        }
        Ok(files)
    }

    pub async fn download_item_file(
        &self,
        identifier: &str,
        filename: &str,
    ) -> anyhow::Result<Vec<u8>> {
        let url = format!("{DOWNLOAD_URL}{identifier}/{filename}");
        info!("Fetch {url}");
        Ok(self
            .client
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?
            .to_vec())
    }
}
