//! Uploads finished WARCs with rsync, removing each file once uploaded.
//!
//! ```text
//! RSYNC_URL=rsync://host/module/ archivebot-uploader [DIRECTORY]
//! ```
//!
//! DIRECTORY defaults to `FINISHED_WARCS_DIR`.  Several uploaders may share a
//! directory: each claims a file by moving it into `_uploading/` first.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};

const WAIT: Duration = Duration::from_secs(10);

fn should_upload(basename: &str) -> bool {
    assert!(!basename.contains('/'), "{basename}");
    !basename.starts_with('.')
        && (basename.ends_with(".warc.gz")
            || basename.ends_with(".json")
            || basename.ends_with(".txt"))
}

const USAGE: &str = "\
Uploads finished WARCs with rsync, removing each file once uploaded

Usage: archivebot-uploader [DIRECTORY]

DIRECTORY defaults to $FINISHED_WARCS_DIR.

Environment:
  RSYNC_URL       rsync destination, e.g. rsync://host/module/ (required)
  RSYNC_PASSWORD  passed through to rsync
";

fn main() -> anyhow::Result<()> {
    if std::env::args().skip(1).any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return Ok(());
    }
    let directory: PathBuf = match std::env::args_os().nth(1) {
        Some(d) => d.into(),
        None => std::env::var_os("FINISHED_WARCS_DIR")
            .context("No directory specified (set FINISHED_WARCS_DIR or specify directory on command line)")?
            .into(),
    };
    let url = std::env::var("RSYNC_URL").context("RSYNC_URL not set")?;
    if url.contains("/localhost") || url.contains("/127.") {
        bail!(
            "Won't let you upload to localhost because I remove files after uploading them, \
             and you might be uploading to the same directory"
        );
    }

    println!("CHECK THE UPLOAD TARGET: {url:?}");
    println!();
    println!("Upload target must reliably store data");
    println!("Each local file will removed after upload");
    println!("Hit CTRL-C immediately if upload target is incorrect");
    println!();

    let uploading_dir = directory.join("_uploading");
    let _ = std::fs::create_dir(&uploading_dir);

    loop {
        println!("Waiting {} seconds", WAIT.as_secs());
        std::thread::sleep(WAIT);
        upload_one(&directory, &uploading_dir, &url)?;
    }
}

fn upload_one(directory: &Path, uploading_dir: &Path, url: &str) -> anyhow::Result<()> {
    let mut names: Vec<String> = std::fs::read_dir(directory)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| should_upload(n))
        .collect();
    names.sort();
    let Some(basename) = names.first() else {
        println!("Nothing to upload");
        return Ok(());
    };
    let fname_d = directory.join(basename);
    let fname_u = uploading_dir.join(basename);
    if fname_u.exists() {
        println!("{fname_u:?} already exists - another uploader probably grabbed it");
        return Ok(());
    }
    if std::fs::rename(&fname_d, &fname_u).is_err() {
        println!("Could not rename {fname_d:?} - another uploader probably grabbed it");
        return Ok(());
    }
    println!("Uploading {fname_u:?}");
    let status = std::process::Command::new("rsync")
        .args(["-av", "--timeout=300", "--contimeout=300", "--progress"])
        .arg(&fname_u)
        .arg(url)
        .status()?;
    if status.success() {
        println!("Removing {fname_u:?}");
        std::fs::remove_file(&fname_u)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::should_upload;

    #[test]
    fn uploads_warcs_and_metadata_only() {
        assert!(should_upload("a.warc.gz"));
        assert!(should_upload("a.json"));
        assert!(should_upload("a-urls.txt"));
        assert!(!should_upload(".a.warc.gz"));
        assert!(!should_upload("a.warc"));
        assert!(!should_upload("_uploading"));
    }
}
