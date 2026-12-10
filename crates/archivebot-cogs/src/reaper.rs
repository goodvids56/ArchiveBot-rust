//! Watches jobs for signs of heart failure.
//!
//! For each working job, every two seconds the reaper:
//!
//! 1. copies the job's `heartbeat` into `last_acknowledged_heartbeat` (LAH) if
//!    no heartbeat has been acknowledged yet;
//! 2. otherwise compares the heartbeat with the LAH.  If it moved, the job is
//!    alive: the LAH is updated and the death timer reset.  If not, the death
//!    timer is incremented, and once it reaches [`THRESHOLD`] the job is
//!    reported as needing to be reaped.

use std::time::Duration;

use archivebot::Job;
use archivebot::ruby::opt_to_i;
use redis::aio::ConnectionManager;
use tracing::{error, warn};

pub const HB: &str = "heartbeat";
pub const LAH: &str = "last_acknowledged_heartbeat";
pub const DEATH_TIMER: &str = "death_timer";
/// Cycles without a heartbeat before a job counts as dead.
pub const THRESHOLD: i64 = 3600;
pub const CYCLE: Duration = Duration::from_secs(2);

pub async fn run(redis: ConnectionManager) {
    let mut interval = tokio::time::interval(CYCLE);
    loop {
        interval.tick().await;
        if let Err(e) = check(&redis).await {
            error!("reaper check failed: {e}");
        }
    }
}

pub async fn check(redis: &ConnectionManager) -> redis::RedisResult<()> {
    for ident in Job::working_job_idents(redis).await? {
        check_one(redis, &ident).await?;
    }
    Ok(())
}

/// What a check concluded about a job.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The job has no heartbeat.
    Undead,
    /// The first heartbeat was acknowledged.
    Acknowledged,
    Alive,
    /// No heartbeat since the last check; carries the death timer.
    Limbo(i64),
}

pub async fn check_one(redis: &ConnectionManager, ident: &str) -> redis::RedisResult<Verdict> {
    let mut con = redis.clone();
    let (old, new): (Option<String>, Option<String>) = redis::cmd("HMGET")
        .arg(ident)
        .arg(LAH)
        .arg(HB)
        .query_async(&mut con)
        .await?;

    // We can't reap the undead.
    let Some(new) = new else {
        return Ok(Verdict::Undead);
    };

    let Some(old) = old else {
        let () = redis::cmd("HSET")
            .arg(ident)
            .arg(LAH)
            .arg(&new)
            .query_async(&mut con)
            .await?;
        return Ok(Verdict::Acknowledged);
    };

    if opt_to_i(Some(&new)) <= opt_to_i(Some(&old)) {
        let count: i64 = redis::cmd("HINCRBY")
            .arg(ident)
            .arg(DEATH_TIMER)
            .arg(1)
            .query_async(&mut con)
            .await?;
        if count >= THRESHOLD {
            warn!("Job {ident} has failed {count} checks and needs to be reaped");
        }
        Ok(Verdict::Limbo(count))
    } else {
        let () = redis::cmd("HSET")
            .arg(ident)
            .arg(LAH)
            .arg(&new)
            .arg(DEATH_TIMER)
            .arg(0)
            .query_async(&mut con)
            .await?;
        Ok(Verdict::Alive)
    }
}
