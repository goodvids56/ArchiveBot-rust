//! ArchiveBot's pipeline.
//!
//! A pipeline repeatedly takes a job from the control node, runs wpull on
//! it, and uploads the resulting WARCs.  This replaces the original seesaw
//! pipeline script.

pub mod item;
pub mod monitoring;
pub mod preflight;
pub mod sysinfo;
pub mod tasks;
pub mod util;
pub mod wpull_args;

/// The pipeline version, reported to the control node and sent in the
/// default user agent.
pub const VERSION: &str = "20261210.01";
pub const PHANTOMJS_VERSION: &str = "1.9.8";
/// Seconds between archive requests for the same URL.
pub const EXPIRE_TIME: i64 = 60 * 60 * 48;

pub fn default_user_agent(wpull_version: &str) -> String {
    format!(
        "ArchiveTeam ArchiveBot/{VERSION} (wpull {wpull_version}) and not Mozilla/5.0 \
         (Windows NT 6.1; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) \
         Chrome/39.0.2171.95 Safari/537.36"
    )
}
