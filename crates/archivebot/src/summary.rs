//! The `!status` summary line.

use redis::aio::ConnectionManager;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub pending: i64,
    pub working: i64,
    pub completed: String,
    pub aborted: String,
    pub failed: String,
}

impl Summary {
    pub async fn run(redis: &ConnectionManager) -> redis::RedisResult<Self> {
        let mut con = redis.clone();
        let (pending, working, completed, aborted, failed): (
            i64,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = redis::pipe()
            .cmd("LLEN")
            .arg("pending")
            .cmd("LLEN")
            .arg("working")
            .cmd("GET")
            .arg("jobs_completed")
            .cmd("GET")
            .arg("jobs_aborted")
            .cmd("GET")
            .arg("jobs_failed")
            .query_async(&mut con)
            .await?;
        let or0 = |v: Option<String>| v.unwrap_or_else(|| "0".to_string());
        Ok(Summary {
            pending,
            working,
            completed: or0(completed),
            aborted: or0(aborted),
            failed: or0(failed),
        })
    }
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Job status: {} completed, {} aborted, {} failed, {} in progress, {} pending",
            self.completed, self.aborted, self.failed, self.working, self.pending
        )
    }
}
