//! Inspects ArchiveBot's Redis state from the command line.
//!
//! Replaces the Ruby IRB console: `job IDENT` shows a job, `keys [PATTERN]`
//! lists keys.

use anyhow::Context;
use archivebot::Job;
use archivebot::job_status;
use archivebot::redis_util;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "archivebot-console",
    about = "Inspect ArchiveBot's Redis state"
)]
struct Opts {
    /// URL of Redis server
    #[arg(
        short,
        long,
        env = "REDIS_URL",
        default_value = "redis://localhost:6379/0"
    )]
    redis: String,

    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show a job's status and stored fields
    Job {
        ident: String,
        /// Print the job as JSON instead of a status summary
        #[arg(long)]
        json: bool,
    },
    /// List keys (all keys by default)
    Keys {
        #[arg(default_value = "*")]
        pattern: String,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let opts = Opts::parse();
    let redis = redis_util::connect(&opts.redis)
        .await
        .context("connecting to Redis")?;
    match opts.command {
        Cmd::Job { ident, json } => {
            let Some(job) = Job::from_ident(&ident, &redis).await? else {
                anyhow::bail!("no job {ident}");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&job.as_json())?);
            } else {
                for line in job_status::to_status(&job).await? {
                    println!("{line}");
                }
                let mut fields: Vec<_> = job.data.raw.iter().collect();
                fields.sort();
                for (k, v) in fields {
                    println!("  {k}: {v}");
                }
            }
        }
        Cmd::Keys { pattern } => {
            let mut con = redis.clone();
            let mut keys: Vec<String> = Vec::new();
            let mut iter: redis::AsyncIter<String> = redis::cmd("SCAN")
                .cursor_arg(0)
                .arg("MATCH")
                .arg(&pattern)
                .arg("COUNT")
                .arg(1000)
                .clone()
                .iter_async(&mut con)
                .await?;
            while let Some(k) = iter.next_item().await {
                keys.push(k?);
            }
            keys.sort();
            for k in keys {
                println!("{k}");
            }
        }
    }
    Ok(())
}
