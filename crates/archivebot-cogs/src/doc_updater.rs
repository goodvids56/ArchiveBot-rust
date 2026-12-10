//! Keeps CouchDB documents in sync with a directory of JSON files.
//!
//! `db/ignore_patterns/NAME.json` becomes document `ignore_patterns:NAME`,
//! and `db/user_agents/NAME.json` becomes `user_agents:NAME`.  Added or
//! modified files are PUT (over the current revision); removed files are
//! deleted.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use archivebot::couchdb::Couchdb;
use notify::{RecursiveMode, Watcher};
use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{error, info};

/// Events arriving within this window are handled together, so a burst of
/// writes to one file causes one update.
const SETTLE: Duration = Duration::from_millis(500);

pub struct DocUpdater {
    pub dir: PathBuf,
    /// Document id prefix, e.g. `ignore_patterns`.
    pub prefix: String,
    pub db: Couchdb,
}

/// The document id for a file: `PREFIX:BASENAME-WITHOUT-EXTENSION`.
pub fn id_from_path(prefix: &str, path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    format!("{prefix}:{stem}")
}

fn is_json(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "json")
}

impl DocUpdater {
    pub fn new(dir: PathBuf, prefix: impl Into<String>, db: Couchdb) -> Self {
        DocUpdater {
            dir,
            prefix: prefix.into(),
            db,
        }
    }

    /// Uploads every document in the directory.
    pub async fn sync_all(&self) -> anyhow::Result<()> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .with_context(|| format!("reading {}", self.dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| is_json(p))
            .collect();
        paths.sort();
        for path in paths {
            self.add(&path).await?;
        }
        Ok(())
    }

    /// Watches the directory until the process exits.
    pub async fn watch(&self) -> anyhow::Result<()> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
                Ok(event) => {
                    for path in event.paths {
                        let _ = tx.send(path);
                    }
                }
                Err(e) => error!("file watch error: {e}"),
            })?;
        watcher.watch(&self.dir, RecursiveMode::NonRecursive)?;
        info!(
            "watching {} for {} documents",
            self.dir.display(),
            self.prefix
        );

        while let Some(first) = rx.recv().await {
            let mut pending = BTreeSet::from([first]);
            let deadline = tokio::time::Instant::now() + SETTLE;
            while let Ok(Some(p)) = tokio::time::timeout_at(deadline, rx.recv()).await {
                pending.insert(p);
            }
            for path in pending.into_iter().filter(|p| is_json(p)) {
                let result = if path.exists() {
                    self.add(&path).await
                } else {
                    self.delete(&path).await
                };
                if let Err(e) = result {
                    error!("updating {}: {e:#}", path.display());
                }
            }
        }
        Ok(())
    }

    pub async fn add(&self, path: &Path) -> anyhow::Result<()> {
        let id = id_from_path(&self.prefix, path);
        let text = tokio::fs::read_to_string(path).await?;
        let mut doc: Value =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let (_, rev) = self.db.head_rev(&id).await?;
        if let (Some(rev), Some(obj)) = (rev, doc.as_object_mut()) {
            obj.insert("_rev".into(), Value::String(rev));
        }
        let resp = self.db.put(&id, &doc).await?;
        info!("PUT {}/{id} {}", self.db.url(), resp.status.as_u16());
        Ok(())
    }

    pub async fn delete(&self, path: &Path) -> anyhow::Result<()> {
        let id = id_from_path(&self.prefix, path);
        let (status, rev) = self.db.head_rev(&id).await?;
        self.db.delete(&id, rev.as_deref()).await?;
        info!("DELETE {}/{id} {}", self.db.url(), status.as_u16());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_come_from_file_names() {
        assert_eq!(
            id_from_path(
                "ignore_patterns",
                Path::new("/x/db/ignore_patterns/global.json")
            ),
            "ignore_patterns:global"
        );
        assert_eq!(
            id_from_path("user_agents", Path::new("db/user_agents/firefox.json")),
            "user_agents:firefox"
        );
    }
}
