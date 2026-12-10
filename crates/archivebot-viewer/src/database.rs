//! The viewer's SQLite database.
//!
//! The schema and value formats match the original SQLAlchemy models, so an
//! existing `archivebot.db` keeps working.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use tracing::{error, info};

use crate::api::Api;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ia_items (
    id VARCHAR NOT NULL,
    public_date DATETIME NOT NULL,
    image_count INTEGER,
    refresh_date DATETIME,
    PRIMARY KEY (id)
);
CREATE TABLE IF NOT EXISTS jobs (
    id VARCHAR NOT NULL,
    domain VARCHAR NOT NULL,
    url VARCHAR,
    aborts INTEGER,
    warcs INTEGER,
    jsons INTEGER,
    size INTEGER,
    PRIMARY KEY (id)
);
CREATE TABLE IF NOT EXISTS files (
    ia_item_id VARCHAR NOT NULL,
    filename VARCHAR NOT NULL,
    size INTEGER NOT NULL,
    job_id VARCHAR,
    PRIMARY KEY (ia_item_id, filename),
    FOREIGN KEY(ia_item_id) REFERENCES ia_items (id),
    FOREIGN KEY(job_id) REFERENCES jobs (id)
);
CREATE INDEX IF NOT EXISTS ix_files_ia_item_id ON files (ia_item_id);
CREATE INDEX IF NOT EXISTS ix_files_job_id ON files (job_id);
CREATE TABLE IF NOT EXISTS jsons (
    id VARCHAR NOT NULL,
    job_id VARCHAR NOT NULL,
    url VARCHAR NOT NULL,
    started_by VARCHAR,
    PRIMARY KEY (id),
    FOREIGN KEY(job_id) REFERENCES jobs (id)
);
CREATE TABLE IF NOT EXISTS daily_stats (
    date DATE NOT NULL,
    size INTEGER,
    PRIMARY KEY (date)
);
"#;

/// SQLAlchemy's SQLite DATETIME format.
const DATETIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.6f";

pub fn format_datetime(t: NaiveDateTime) -> String {
    t.format(DATETIME_FORMAT).to_string()
}

pub fn parse_datetime(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.naive_local());
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(t) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(t);
        }
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
}

/// What a job's file name says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilenameInfo {
    pub domain: String,
    pub depth: String,
    pub date: String,
    pub time: String,
    pub ident: Option<String>,
    pub aborted: bool,
    pub extension: String,
}

static JOB_FILENAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([\w. -]+)-(inf|shallow)-(\d{8})-(\d{6})-?(\w{5})?-?(aborted)?.*\.(json|warc\.gz)",
    )
    .unwrap()
});

pub fn parse_filename(filename: &str) -> Option<FilenameInfo> {
    let c = JOB_FILENAME_RE.captures(filename)?;
    let g = |i: usize| c.get(i).map(|m| m.as_str().to_string());
    Some(FilenameInfo {
        domain: g(1)?,
        depth: g(2)?,
        date: g(3)?,
        time: g(4)?,
        ident: g(5),
        aborted: c.get(6).is_some(),
        extension: g(7)?,
    })
}

/// Turns a search query into a domain fragment: lowercased, without scheme,
/// `www.` or path, and stripped of unusual characters.
pub fn normalize_query(query: &str) -> String {
    static STRIP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"ftp://|https?://|www\.|[^/\w.-]").unwrap());
    let q = query.to_lowercase();
    let q = STRIP.replace_all(&q, "");
    q.split('/').next().unwrap_or("").to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SearchResult {
    pub result_type: &'static str,
    pub job_id: String,
    pub domain: String,
    pub url: Option<String>,
}

pub struct Database {
    conn: Mutex<Connection>,
    api: Api,
    fetch_sentinel: PathBuf,
    populating: AtomicBool,
}

type R<T> = anyhow::Result<T>;

impl Database {
    pub fn open(path: &Path) -> R<Arc<Self>> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=OFF;")?;
        conn.execute_batch(SCHEMA)?;
        let mut sentinel = path.as_os_str().to_owned();
        sentinel.push(".fetch");
        Ok(Arc::new(Database {
            conn: Mutex::new(conn),
            api: Api::new()?,
            fetch_sentinel: sentinel.into(),
            populating: AtomicBool::new(false),
        }))
    }

    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> R<T> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(f(&mut conn)?)
    }

    fn touch_sentinel(&self) {
        if let Err(e) = std::fs::File::create(&self.fetch_sentinel) {
            error!("writing {}: {e}", self.fetch_sentinel.display());
        }
    }

    /// Refreshes the database from the Internet Archive, unless that was
    /// done less than `min_fetch_interval` ago or is already under way.
    pub async fn populate(self: &Arc<Self>, min_fetch_interval: Duration) -> R<()> {
        let last_update = std::fs::metadata(&self.fetch_sentinel)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let fresh = SystemTime::now()
            .duration_since(last_update)
            .map(|d| d < min_fetch_interval)
            .unwrap_or(true);
        if fresh || self.populating.swap(true, Ordering::SeqCst) {
            info!("Not populating database.");
            return Ok(());
        }
        info!("Populating database.");
        self.touch_sentinel();
        let result = async {
            self.populate_ia_items().await?;
            self.populate_files().await?;
            self.blocking(Database::populate_jobs).await?;
            self.blocking(Database::populate_daily_stats).await?;
            self.populate_json_files().await
        }
        .await;
        info!("Populate done.");
        self.touch_sentinel();
        self.populating.store(false, Ordering::SeqCst);
        result
    }

    async fn blocking(self: &Arc<Self>, f: fn(&Database) -> R<()>) -> R<()> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || f(&db)).await?
    }

    pub async fn populate_ia_items(&self) -> R<()> {
        let items = self.api.get_item_list().await?;
        self.with(|conn| {
            let tx = conn.transaction()?;
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO ia_items (id, public_date, image_count) VALUES (?1, ?2, ?3)
                     ON CONFLICT(id) DO UPDATE SET public_date = excluded.public_date, image_count = excluded.image_count",
                )?;
                for (id, date, images) in &items {
                    let Some(date) = parse_datetime(date) else { continue };
                    stmt.execute(params![id, format_datetime(date), images])?;
                }
            }
            tx.commit()
        })
    }

    pub async fn populate_files(&self) -> R<()> {
        let ago = format_datetime((Utc::now() - chrono::Duration::days(3)).naive_utc());
        let ids: Vec<String> = self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id FROM ia_items WHERE refresh_date IS NULL OR public_date > ?1",
            )?;
            stmt.query_map([&ago], |r| r.get(0))?.collect()
        })?;
        for identifier in ids {
            info!("Populating item {identifier}.");
            let files = self.api.get_item_files(&identifier).await?;
            let now = format_datetime(Utc::now().naive_utc());
            self.with(|conn| {
                let tx = conn.transaction()?;
                {
                    let mut stmt = tx.prepare("INSERT OR IGNORE INTO files (ia_item_id, filename, size) VALUES (?1, ?2, ?3)")?;
                    for (name, size) in &files {
                        stmt.execute(params![identifier, name, size])?;
                    }
                }
                tx.execute("UPDATE ia_items SET refresh_date = ?1 WHERE id = ?2", params![now, identifier])?;
                tx.commit()
            })?;
        }
        Ok(())
    }

    /// Groups files without a job into jobs, using their names.
    pub fn populate_jobs(&self) -> R<()> {
        self.with(|conn| {
            let tx = conn.transaction()?;
            let rows: Vec<(String, String, i64)> = {
                let mut stmt = tx.prepare("SELECT ia_item_id, filename, size FROM files WHERE job_id IS NULL")?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?
            };
            for (ia_item_id, filename, size) in rows {
                let Some(info) = parse_filename(&filename) else { continue };
                let job_ident = info.ident.clone().unwrap_or_else(|| format!("{}{}", info.date, info.time));
                tx.execute(
                    "INSERT OR IGNORE INTO jobs (id, domain, aborts, warcs, jsons, size) VALUES (?1, ?2, 0, 0, 0, 0)",
                    params![job_ident, info.domain],
                )?;
                if info.aborted {
                    tx.execute("UPDATE jobs SET aborts = aborts + 1 WHERE id = ?1", [&job_ident])?;
                }
                match info.extension.as_str() {
                    "warc.gz" => {
                        tx.execute("UPDATE jobs SET warcs = warcs + 1, size = size + ?2 WHERE id = ?1", params![job_ident, size])?;
                    }
                    "json" => {
                        tx.execute("UPDATE jobs SET jsons = jsons + 1 WHERE id = ?1", [&job_ident])?;
                    }
                    _ => {}
                }
                tx.execute(
                    "UPDATE files SET job_id = ?1 WHERE ia_item_id = ?2 AND filename = ?3",
                    params![job_ident, ia_item_id, filename],
                )?;
            }
            tx.commit()
        })
    }

    /// Rebuilds the bytes-per-day statistics.
    pub fn populate_daily_stats(&self) -> R<()> {
        self.with(|conn| {
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM daily_stats", [])?;
            tx.execute(
                "INSERT INTO daily_stats (date, size)
                 SELECT substr(i.public_date, 1, 10), SUM(COALESCE(f.size, 0))
                 FROM ia_items i LEFT JOIN files f ON f.ia_item_id = i.id AND f.job_id IS NOT NULL
                 GROUP BY substr(i.public_date, 1, 10)",
                [],
            )?;
            tx.commit()
        })
    }

    /// Reads job metadata (URL, who started it) from the jobs' JSON files.
    pub async fn populate_json_files(&self) -> R<()> {
        let rows: Vec<(String, String, String)> = self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT f.ia_item_id, f.filename, f.job_id FROM files f
                 WHERE f.filename LIKE '%.json' AND f.job_id IS NOT NULL",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect()
        })?;
        for (identifier, filename, job_id) in rows {
            let json_id = filename.replace(".json", "");
            let known: bool = self.with(|conn| {
                conn.query_row("SELECT 1 FROM jsons WHERE id = ?1", [&json_id], |_| Ok(()))
                    .optional()
                    .map(|r| r.is_some())
            })?;
            if known {
                continue;
            }
            let body = self.api.download_item_file(&identifier, &filename).await?;
            let doc: Value = match serde_json::from_str(&String::from_utf8_lossy(&body)) {
                Ok(d) => d,
                Err(e) => {
                    error!("JSON error in {identifier}/{filename}: {e}");
                    continue;
                }
            };
            let Some(url) = doc.get("url").and_then(Value::as_str).map(str::to_string) else {
                error!("{identifier}/{filename} has no URL");
                continue;
            };
            let started_by = doc
                .get("started_by")
                .and_then(Value::as_str)
                .map(str::to_string);
            self.with(|conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "INSERT INTO jsons (id, job_id, url, started_by) VALUES (?1, ?2, ?3, ?4)",
                    params![json_id, job_id, url, started_by],
                )?;
                tx.execute(
                    "UPDATE jobs SET url = ?1 WHERE id = ?2",
                    params![url, job_id],
                )?;
                tx.commit()
            })?;
        }
        Ok(())
    }

    pub fn get_all_item_names(&self) -> R<Vec<String>> {
        self.with(|c| {
            c.prepare("SELECT id FROM ia_items ORDER BY id")?
                .query_map([], |r| r.get(0))?
                .collect()
        })
    }

    /// (filename, size, job id), sorted.
    pub fn get_item_files(&self, identifier: &str) -> R<Vec<(String, i64, Option<String>)>> {
        self.with(|c| {
            c.prepare("SELECT filename, size, job_id FROM files WHERE ia_item_id = ?1 ORDER BY filename, size, job_id")?
                .query_map([identifier], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect()
        })
    }

    /// (id, domain, url) of jobs whose id starts with `prefix`, sorted.
    pub fn get_all_jobs_starting_with(
        &self,
        prefix: &str,
    ) -> R<Vec<(String, String, Option<String>)>> {
        self.with(|c| {
            c.prepare("SELECT id, domain, url FROM jobs WHERE id LIKE ?1 || '%' ORDER BY id")?
                .query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect()
        })
    }

    /// (item id, filename, size), sorted.
    pub fn get_job_files(&self, job_id: &str) -> R<Vec<(String, String, i64)>> {
        self.with(|c| {
            c.prepare("SELECT ia_item_id, filename, size FROM files WHERE job_id = ?1 ORDER BY ia_item_id, filename, size")?
                .query_map([job_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect()
        })
    }

    pub fn get_job_url(&self, job_id: &str) -> R<Option<String>> {
        self.with(|c| {
            c.query_row("SELECT url FROM jobs WHERE id = ?1", [job_id], |r| r.get(0))
                .optional()
                .map(Option::flatten)
        })
    }

    pub fn get_all_domains_starting_with(&self, prefix: &str) -> R<Vec<String>> {
        self.with(|c| {
            c.prepare("SELECT domain FROM jobs WHERE domain LIKE ?1 || '%' GROUP BY domain ORDER BY domain")?
                .query_map([prefix], |r| r.get(0))?
                .collect()
        })
    }

    /// (job id, url), sorted.
    pub fn get_jobs_by_domain(&self, domain: &str) -> R<Vec<(String, Option<String>)>> {
        self.with(|c| {
            c.prepare("SELECT id, url FROM jobs WHERE domain = ?1 ORDER BY id")?
                .query_map([domain], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
    }

    /// (date, bytes), by date.
    pub fn get_daily_stats(&self) -> R<Vec<(NaiveDate, i64)>> {
        let rows: Vec<(String, i64)> = self.with(|c| {
            c.prepare("SELECT date, COALESCE(size, 0) FROM daily_stats ORDER BY date")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|(d, s)| Some((NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok()?, s)))
            .collect())
    }

    /// Jobs whose domain contains the query, then the job whose id is the
    /// query's first five characters.
    pub fn search(&self, query: &str) -> R<Vec<SearchResult>> {
        let q = normalize_query(query);
        let ident: String = q.chars().take(5).collect();
        self.with(|c| {
            let mut out = Vec::new();
            let mut stmt = c.prepare("SELECT id, domain, url FROM jobs WHERE domain LIKE '%' || ?1 || '%' GROUP BY domain")?;
            for row in stmt.query_map([&q], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))? {
                let (job_id, domain, url) = row?;
                out.push(SearchResult { result_type: "domain", job_id, domain, url });
            }
            let mut stmt = c.prepare("SELECT id, domain, url FROM jobs WHERE id = ?1")?;
            for row in stmt.query_map([&ident], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))? {
                let (job_id, domain, url) = row?;
                out.push(SearchResult { result_type: "job", job_id, domain, url });
            }
            Ok(out)
        })
    }

    pub fn get_no_json_jobs(&self) -> R<Vec<(String, String)>> {
        self.with(|c| {
            c.prepare("SELECT id, domain FROM jobs WHERE jsons = 0")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
    }

    pub fn get_no_warc_jobs(&self) -> R<Vec<(String, String)>> {
        self.with(|c| {
            c.prepare("SELECT id, domain FROM jobs WHERE warcs = 0")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
    }

    /// (nick, bytes): total size of jobs by the first four letters of who
    /// started them, largest first.
    pub fn get_cost_leaderboard(&self) -> R<Vec<(Option<String>, i64)>> {
        self.with(|c| {
            c.prepare(
                "SELECT lower(substr(jsons.started_by, 1, 4)) AS nick, sum(jobs.size) AS sum_size
                 FROM jobs, jsons WHERE jobs.id = jsons.job_id
                 GROUP BY nick ORDER BY sum_size DESC",
            )?
            .query_map([], |r| {
                Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0)))
            })?
            .collect()
        })
    }

    #[doc(hidden)]
    pub fn execute_for_tests(&self, sql: &str) -> R<()> {
        self.with(|c| c.execute_batch(sql))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames_parse_like_python() {
        let i =
            parse_filename("example.com-inf-20150101-123456-abcde-aborted-00000.warc.gz").unwrap();
        assert_eq!(i.domain, "example.com");
        assert_eq!(i.depth, "inf");
        assert_eq!(i.ident.as_deref(), Some("abcde"));
        assert!(i.aborted);
        assert_eq!(i.extension, "warc.gz");

        let i = parse_filename("example.com-shallow-20150101-123456.json").unwrap();
        assert_eq!(i.ident, None);
        assert!(!i.aborted);
        assert_eq!(i.extension, "json");

        assert_eq!(parse_filename("random.txt"), None);
    }

    #[test]
    fn queries_are_normalized() {
        assert_eq!(
            normalize_query("HTTPS://www.Example.com/path?x"),
            "example.com"
        );
        assert_eq!(normalize_query("ftp://ftp.x.org"), "ftp.x.org");
    }

    #[test]
    fn datetimes_use_sqlalchemys_format() {
        let t = parse_datetime("2014-05-01T12:34:56Z").unwrap();
        assert_eq!(format_datetime(t), "2014-05-01 12:34:56.000000");
        assert_eq!(parse_datetime("2014-05-01 12:34:56.000000"), Some(t));
    }

    #[test]
    fn jobs_and_stats_are_derived_from_files() {
        let dir = std::env::temp_dir().join(format!("abviewer-test-{}", std::process::id()));
        let db = Database::open(&dir.join("archivebot.db")).unwrap();
        db.execute_for_tests(
            "INSERT INTO ia_items (id, public_date) VALUES ('item1', '2015-01-02 03:04:05.000000');
             INSERT INTO files (ia_item_id, filename, size) VALUES
               ('item1', 'example.com-inf-20150101-123456-abcde-00000.warc.gz', 100),
               ('item1', 'example.com-inf-20150101-123456-abcde-meta.warc.gz', 10),
               ('item1', 'example.com-inf-20150101-123456-abcde.json', 1),
               ('item1', 'other.org-shallow-20150101-000000-aborted.warc.gz', 5),
               ('item1', 'noident.net-inf-20150102-010203.json', 1),
               ('item1', 'README.txt', 7);
             INSERT INTO jsons (id, job_id, url, started_by) VALUES ('x', 'abcde', 'http://example.com/', 'SomeOne');",
        )
        .unwrap();
        db.populate_jobs().unwrap();
        db.populate_daily_stats().unwrap();

        // As in the original, an aborted job without an ident in its file
        // names gets "abort" as its ident (the regex is greedy).
        let jobs = db.get_all_jobs_starting_with("a").unwrap();
        assert_eq!(
            jobs,
            vec![
                ("abcde".to_string(), "example.com".to_string(), None),
                ("abort".to_string(), "other.org".to_string(), None)
            ]
        );
        assert_eq!(
            db.get_all_jobs_starting_with("2").unwrap()[0].0,
            "20150102010203"
        );
        assert_eq!(db.get_job_files("abcde").unwrap().len(), 3);
        assert_eq!(
            db.get_daily_stats().unwrap(),
            vec![(NaiveDate::from_ymd_opt(2015, 1, 2).unwrap(), 117)]
        );
        assert_eq!(
            db.get_no_json_jobs().unwrap(),
            vec![("abort".to_string(), "other.org".to_string())]
        );
        assert_eq!(
            db.get_cost_leaderboard().unwrap(),
            vec![(Some("some".to_string()), 110)]
        );
        let found = db.search("http://www.example.com/foo").unwrap();
        assert_eq!(found[0].result_type, "domain");
        assert_eq!(found[0].domain, "example.com");
        let found = db.search("abcde").unwrap();
        assert_eq!(found.last().unwrap().result_type, "job");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
