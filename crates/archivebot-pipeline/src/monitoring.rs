//! Reports the pipeline's health to the control node every second.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use archivebot::control::Control;
use archivebot::ruby::float_to_s;

use crate::sysinfo;

pub struct PipelineIdentity {
    pub pid: u32,
    pub hostname: String,
    pub fqdn: String,
    pub id: String,
}

impl PipelineIdentity {
    pub fn current() -> Self {
        let pid = std::process::id();
        let hostname = sysinfo::hostname();
        let fqdn = sysinfo::fqdn();
        let id = crate::util::pipeline_id(&hostname, &fqdn, pid);
        PipelineIdentity {
            pid,
            hostname,
            fqdn,
            id,
        }
    }
}

/// Builds one report.
pub fn report(
    identity: &PipelineIdentity,
    data_dir: &std::path::Path,
    version: &str,
    nickname: &str,
    runtime: &str,
) -> Vec<(&'static str, String)> {
    let (mem_usage, mem_available) = sysinfo::memory().unwrap_or((0.0, 0));
    let (disk_usage, disk_available) = sysinfo::disk(data_dir).unwrap_or((0.0, 0));
    let load = sysinfo::load_average();
    vec![
        ("id", identity.id.clone()),
        ("hostname", identity.hostname.clone()),
        ("nickname", nickname.to_string()),
        ("fqdn", identity.fqdn.clone()),
        ("pid", identity.pid.to_string()),
        ("version", version.to_string()),
        ("mem_usage", float_to_s(mem_usage)),
        ("mem_available", mem_available.to_string()),
        ("disk_usage", float_to_s(disk_usage)),
        ("disk_available", disk_available.to_string()),
        ("load_average_1m", float_to_s(load[0])),
        ("load_average_5m", float_to_s(load[1])),
        ("load_average_15m", float_to_s(load[2])),
        ("ts", (archivebot::unix_time() as i64).to_string()),
        // Historically the Python version; now describes the wpull runtime.
        ("python", runtime.to_string()),
    ]
}

pub async fn run(
    control: Arc<Control>,
    identity: Arc<PipelineIdentity>,
    data_dir: PathBuf,
    nickname: String,
    runtime: String,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    loop {
        interval.tick().await;
        let r = report(&identity, &data_dir, crate::VERSION, &nickname, &runtime);
        let fields: Vec<(&str, String)> = r.into_iter().collect();
        control.pipeline_report(&identity.id, &fields).await;
    }
}
