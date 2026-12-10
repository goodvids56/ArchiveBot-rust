//! Checks that wpull runs before taking any jobs.

use std::io::Write;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, bail};

use crate::item::ItemData;
use crate::wpull_args::{HOOKS_SCRIPT, WpullArgs};

/// Runs wpull against an invalid domain with PhantomJS enabled and expects
/// it to exit with code 4 (network failure) within 60 seconds.
pub async fn check_wpull_args(
    wpull_args: &WpullArgs,
    pipeline_dir: &std::path::Path,
) -> anyhow::Result<()> {
    print!("Doing preflight check ");
    std::io::stdout().flush()?;

    let temp_dir = tempdir()?;
    let dir = temp_dir.path.display().to_string();
    let item = ItemData {
        url: "http://archiveteam-invalid.com/".into(),
        grabber: Some("phantomjs".into()),
        item_dir: dir.clone(),
        cookie_jar: format!("{dir}/cookies.txt"),
        warc_file_base: "preflight.invalid".into(),
        ident: Some("preflight".into()),
        phantomjs_scroll: Some("10".into()),
        phantomjs_wait: Some("1".into()),
        ..Default::default()
    };
    let (mut args, _) = wpull_args.realize(&item);

    // Keep junk out of Redis, and junk WARCs out of the upload directory.
    remove_pair(&mut args, "--python-script", HOOKS_SCRIPT);
    remove_pair(&mut args, "--warc-move", &wpull_args.finished_warcs_dir);

    if !std::path::Path::new(&wpull_args.finished_warcs_dir).is_dir() {
        bail!(
            "FINISHED_WARCS_DIR {} is not a directory",
            wpull_args.finished_warcs_dir
        );
    }

    let log_path = temp_dir.path.join("preflight.log");
    let log = std::fs::File::create(&log_path)?;
    let mut child = tokio::process::Command::new(&args[0])
        .args(&args[1..])
        .current_dir(pipeline_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", args[0]))?;

    let mut status = None;
    for _ in 0..60 {
        if let Ok(s) = tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
            status = Some(s?);
        }
        print!(".");
        std::io::stdout().flush()?;
        if status.is_some() {
            break;
        }
    }
    let Some(status) = status else {
        let _ = child.kill().await;
        bail!("Preflight check timed out.");
    };

    if status.code() != Some(4) {
        println!(
            "{}",
            String::from_utf8_lossy(&std::fs::read(&log_path).unwrap_or_default())
        );
        bail!(
            "Preflight check returned {}",
            status.code().map_or("a signal".into(), |c| c.to_string())
        );
    }
    println!(" OK");
    println!();
    Ok(())
}

fn remove_pair(args: &mut Vec<String>, flag: &str, value: &str) {
    if let Some(i) = args.iter().position(|a| a == flag) {
        args.remove(i);
    }
    if let Some(i) = args.iter().position(|a| a == value) {
        args.remove(i);
    }
}

/// A temporary directory removed on drop.
struct TempDir {
    path: std::path::PathBuf,
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn tempdir() -> std::io::Result<TempDir> {
    let path =
        std::env::temp_dir().join(format!("archivebot-preflight-{}", crate::util::unique_id()));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir { path })
}
