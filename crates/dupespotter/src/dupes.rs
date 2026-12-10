//! Databases of page digests seen so far in a crawl.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use redb::{Database, TableDefinition};

/// Maps a page digest to the first URL it was seen at.
pub trait DupesDb: Send + Sync {
    fn get_old_url(&self, digest: &[u8]) -> Option<String>;
    fn set_old_url(&self, digest: &[u8], url: &str);
}

#[derive(Default)]
pub struct DupesInMemory {
    digests: Mutex<HashMap<Vec<u8>, String>>,
}

impl DupesInMemory {
    pub fn new() -> Self {
        Self::default()
    }
}

impl DupesDb for DupesInMemory {
    fn get_old_url(&self, digest: &[u8]) -> Option<String> {
        self.digests.lock().unwrap().get(digest).cloned()
    }

    fn set_old_url(&self, digest: &[u8], url: &str) {
        self.digests
            .lock()
            .unwrap()
            .insert(digest.to_vec(), url.to_string());
    }
}

const TABLE: TableDefinition<&[u8], &str> = TableDefinition::new("dupes");

/// An on-disk digest database, for crawls too large to track in memory.
/// `path` is a directory; the database lives in `path/dupes.redb`.
pub struct DupesOnDisk {
    db: Database,
}

impl DupesOnDisk {
    pub fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let dir = path.as_ref();
        std::fs::create_dir_all(dir)?;
        let db = Database::create(dir.join("dupes.redb"))?;
        let txn = db.begin_write()?;
        txn.open_table(TABLE)?;
        txn.commit()?;
        Ok(DupesOnDisk { db })
    }
}

impl DupesDb for DupesOnDisk {
    fn get_old_url(&self, digest: &[u8]) -> Option<String> {
        let txn = self.db.begin_read().ok()?;
        let table = txn.open_table(TABLE).ok()?;
        table.get(digest).ok()?.map(|v| v.value().to_string())
    }

    fn set_old_url(&self, digest: &[u8], url: &str) {
        let result = (|| -> anyhow::Result<()> {
            let mut txn = self.db.begin_write()?;
            // Losing the last few entries in a crash is harmless.
            txn.set_durability(redb::Durability::None);
            txn.open_table(TABLE)?.insert(digest, url)?;
            txn.commit()?;
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!("dupes db write failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(db: &dyn DupesDb) {
        assert_eq!(db.get_old_url(b"abc"), None);
        db.set_old_url(b"abc", "http://x/1");
        assert_eq!(db.get_old_url(b"abc").as_deref(), Some("http://x/1"));
    }

    #[test]
    fn in_memory() {
        exercise(&DupesInMemory::new());
    }

    #[test]
    fn on_disk() {
        let dir = std::env::temp_dir().join(format!("dupes-test-{}", std::process::id()));
        exercise(&DupesOnDisk::open(&dir).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
