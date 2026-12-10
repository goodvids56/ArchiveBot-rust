//! Human-readable job status, as printed by `!status`.

use crate::job::Job;
use crate::ruby::{float_to_s, round2};

/// Formats a TTL in seconds as `Hh Mm Ss`, using Ruby's floored division.
pub fn formatted_ttl(ttl: i64) -> String {
    let hr = ttl.div_euclid(3600);
    let min = ttl.rem_euclid(3600) / 60;
    let sec = ttl.rem_euclid(3600) % 60;
    format!("{hr}h {min}m {sec}s")
}

/// Status lines for a job.  `ttl` is the job's Redis TTL.
pub fn status_lines(job: &Job, ttl: i64) -> Vec<String> {
    let d = &job.data;
    let mut rep = vec![format!("Job {} ({}):", job.ident(), job.url())];

    if let Some(by) = &d.started_by {
        match &d.note {
            Some(note) => rep.push(format!("Started by {by}; reason: {note}.")),
            None => rep.push(format!("Started by {by}.")),
        }
    }

    if d.is_aborted() {
        rep.push("Job aborted.".into());
    } else if d.is_finished() {
        rep.push("Job completed.".into());
    } else if d.is_pending() {
        rep.push("In queue.".into());
    } else if d.is_in_progress() {
        let mb = d.bytes_downloaded as f64 / (1000.0 * 1000.0);
        rep.push(format!(
            "In progress.  Downloaded {} MB, {} errors encountered, {} items queued.",
            float_to_s(round2(mb)),
            d.error_count,
            d.items_queued - d.items_downloaded
        ));
        rep.push(format!(
            "{} workers, delay: [{}, {}] ms.",
            d.concurrency,
            float_to_s(d.delay_min),
            float_to_s(d.delay_max)
        ));
        rep.push("See the ArchiveBot dashboard for more information.".into());
    }

    if ttl != -1 {
        rep.push(format!(
            "Eligible for rearchival in {}.",
            formatted_ttl(ttl)
        ));
    }

    rep
}

/// Fetches the TTL and returns the job's status lines.
pub async fn to_status(job: &Job) -> redis::RedisResult<Vec<String>> {
    let ttl = job.ttl().await?;
    Ok(status_lines(job, ttl))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_formatting() {
        assert_eq!(formatted_ttl(3661), "1h 1m 1s");
        assert_eq!(formatted_ttl(172800), "48h 0m 0s");
        // Ruby floors negative division.
        assert_eq!(formatted_ttl(-2), "-1h 59m 58s");
    }
}
