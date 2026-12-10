//! Shared ArchiveBot library.
//!
//! Everything that more than one component needs lives here: the job model
//! stored in Redis, the control protocol spoken between pipelines and the
//! control node, the CouchDB client, and the ignore-pattern engine.

pub mod archive_url;
pub mod archive_url_generators;
pub mod control;
pub mod couchdb;
pub mod finish_messages;
pub mod ignoracle;
pub mod job;
pub mod job_status;
pub mod pipeline_info;
pub mod pyregex;
pub mod redis_util;
pub mod ruby;
pub mod ruby_uri;
pub mod settings;
pub mod shared_config;
pub mod summary;

pub use job::Job;
pub use shared_config::SharedConfig;

/// Seconds since the UNIX epoch.
pub fn unix_time() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
