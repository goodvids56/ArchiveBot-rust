//! The steps an item goes through, in order:
//!
//! CheckIP → GetItemFromQueue → StartHeartbeat → SetFetchDepth →
//! PreparePaths → WriteInfo → DownloadUrlFile → WpullDownload →
//! RelabelIfAborted → WriteInfo → MoveFiles → SetWarcFileSizeInRedis →
//! RsyncUpload (at most two at once) → StopHeartbeat → MarkItemAsDone.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, bail};
use archivebot::control::Control;
use futures::StreamExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use crate::item::{Item, ItemData};
use crate::wpull_args::WpullArgs;

/// Delay before retrying after losing the control connection, or when no
/// job is available.
pub const RETRY_DELAY: Duration = Duration::from_secs(5);
/// Delay before re-running a failed external process.
pub const PROCESS_RETRY_DELAY: Duration = Duration::from_secs(30);
/// wpull exit codes that count as success (the crawl finished, possibly
/// with network, protocol or server errors along the way).
pub const WPULL_ACCEPTED_EXIT_CODES: &[i32] = &[0, 4, 5, 6, 7, 8];

/// Everything shared by the pipeline's workers.
pub struct Context {
    pub control: Arc<Control>,
    pub pipeline_id: String,
    pub nickname: String,
    pub ao_only: bool,
    /// Where items keep their files while being worked on.
    pub data_dir: PathBuf,
    /// The directory holding the wpull hooks; wpull runs there.
    pub pipeline_dir: PathBuf,
    pub wpull_args: WpullArgs,
    pub redis_url: String,
    pub rsync_url: String,
    pub upload_slots: Semaphore,
    /// Set when the pipeline should stop taking new jobs.
    pub stopping: AtomicBool,
    pub keep_data: bool,
    pub http: reqwest::Client,
}

pub enum Outcome {
    Done,
    /// The pipeline was asked to stop before a job was taken.
    Canceled,
}

impl Context {
    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Relaxed)
    }
}

/// Runs one item from start to finish.
pub async fn run_item(ctx: &Context) -> anyhow::Result<Outcome> {
    let item_id = crate::util::unique_id();
    let data = ItemData {
        data_dir: ctx.data_dir.join(&item_id).display().to_string(),
        item_id,
        ..Default::default()
    };
    std::fs::create_dir_all(&data.data_dir)
        .with_context(|| format!("creating {}", data.data_dir))?;
    let mut item = Item::new(data, ctx.control.clone());

    let mut heartbeat: Option<JoinHandle<()>> = None;
    let result = steps(ctx, &mut item, &mut heartbeat).await;
    if let Some(h) = heartbeat.take() {
        h.abort();
    }
    match &result {
        Ok(Outcome::Done) | Ok(Outcome::Canceled) => {
            if !ctx.keep_data {
                let _ = std::fs::remove_dir_all(&item.data.data_dir);
            }
        }
        Err(e) => {
            item.log(format!("Failed {}: {e:#}", item.data.description()))
                .await
        }
    }
    result
}

async fn steps(
    ctx: &Context,
    item: &mut Item,
    heartbeat: &mut Option<JoinHandle<()>>,
) -> anyhow::Result<Outcome> {
    check_ip(item).await?;
    if !get_item_from_queue(ctx, item).await {
        return Ok(Outcome::Canceled);
    }
    *heartbeat = Some(start_heartbeat(
        ctx.control.clone(),
        item.data.ident.clone().unwrap_or_default(),
    ));
    set_fetch_depth(&mut item.data);
    prepare_paths(&mut item.data)?;
    write_info(&mut item.data)?;
    download_url_file(ctx, item).await?;
    wpull_download(ctx, item).await?;
    relabel_if_aborted(ctx, item).await;
    write_info(&mut item.data)?;
    move_files(&mut item.data)?;
    set_warc_size(ctx, item).await;
    {
        let _slot = ctx.upload_slots.acquire().await?;
        rsync_upload(ctx, item).await?;
    }
    match heartbeat.take() {
        Some(h) => h.abort(),
        None => item.log("Warning: couldn't find a heartbeat to stop").await,
    }
    mark_done(ctx, item).await;
    Ok(Outcome::Done)
}

/// Fails if this host's DNS looks rewritten (as behind a proxy or captive
/// portal): six well-known names must resolve to six different addresses.
pub async fn check_ip(item: &Item) -> anyhow::Result<()> {
    item.log("Checking IP address.").await;
    const HOSTS: [&str; 6] = [
        "twitter.com",
        "facebook.com",
        "youtube.com",
        "microsoft.com",
        "icanhas.cheezburger.com",
        "archiveteam.org",
    ];
    let mut ips: HashSet<IpAddr> = HashSet::new();
    for host in HOSTS {
        let addr = tokio::net::lookup_host((host, 80))
            .await
            .with_context(|| format!("resolving {host}"))?
            .map(|a| a.ip())
            .find(IpAddr::is_ipv4)
            .with_context(|| format!("{host} has no IPv4 address"))?;
        ips.insert(addr);
    }
    if ips.len() != HOSTS.len() {
        item.log(format!("Got IP addresses: {ips:?}")).await;
        item.log("Are you behind a firewall/proxy? That is a big no-no!")
            .await;
        bail!("Are you behind a firewall/proxy? That is a big no-no!");
    }
    Ok(())
}

async fn connection_lost(item: &Item, task: &str) {
    item.log(format!(
        "Lost connection to ArchiveBot controller. Retrying {task} in {} seconds.",
        RETRY_DELAY.as_secs()
    ))
    .await;
    tokio::time::sleep(RETRY_DELAY).await;
}

/// Waits for a job.  Returns false if the pipeline is stopping.
async fn get_item_from_queue(ctx: &Context, item: &mut Item) -> bool {
    loop {
        if ctx.stopping() {
            return false;
        }
        match ctx
            .control
            .reserve_job(&ctx.pipeline_id, &ctx.nickname, ctx.ao_only)
            .await
        {
            Ok(Some((ident, job))) => {
                let get = |k: &str| job.get(k).cloned();
                let d = &mut item.data;
                d.fetch_depth = get("fetch_depth");
                d.ident = Some(ident.clone());
                d.log_key = get("log_key");
                d.pipeline_id = Some(ctx.pipeline_id.clone());
                d.queued_at = get("queued_at");
                d.slug = get("slug");
                d.started_by = get("started_by");
                d.started_in = get("started_in");
                d.url = get("url").unwrap_or_default();
                d.url_file = get("url_file");
                d.grabber = get("grabber");
                d.user_agent = get("user_agent");
                d.no_offsite_links = get("no_offsite_links");
                d.phantomjs_wait = get("phantomjs_wait");
                d.phantomjs_scroll = get("phantomjs_scroll");
                d.no_phantomjs_smart_scroll = get("no_phantomjs_smart_scroll");
                item.log(format!("Received item {ident}.")).await;
                return true;
            }
            Ok(None) => tokio::time::sleep(RETRY_DELAY).await,
            Err(_) => connection_lost(item, "GetItemFromQueue").await,
        }
    }
}

fn start_heartbeat(control: Arc<Control>, ident: String) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            control.heartbeat(&ident).await;
        }
    })
}

pub fn set_fetch_depth(d: &mut ItemData) {
    if d.fetch_depth.as_deref() == Some("shallow") {
        d.recursive = false;
    } else {
        d.recursive = true;
        d.depth = d.fetch_depth.clone();
    }
}

pub fn prepare_paths(d: &mut ItemData) -> anyhow::Result<()> {
    let ident = d.ident.clone().unwrap_or_default();
    let item_dir = format!("{}/{ident}", d.data_dir);
    let last_five: String = ident.chars().take(5).collect();
    if Path::new(&item_dir).is_dir() {
        std::fs::remove_dir_all(&item_dir)?;
    }
    std::fs::create_dir_all(&item_dir)?;

    d.warc_file_base = format!(
        "{}-{}-{last_five}",
        d.slug.as_deref().unwrap_or(""),
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    d.source_warc_file_prefix = format!("{item_dir}/{}", d.warc_file_base);
    d.source_info_file = format!("{item_dir}/{}.json", d.warc_file_base);
    d.cookie_jar = format!("{item_dir}/cookies.txt");
    d.item_dir = item_dir;
    d.set_target_paths();
    Ok(())
}

/// Writes the job info document next to the WARCs.
pub fn write_info(d: &mut ItemData) -> anyhow::Result<()> {
    d.info = d.info_doc();
    std::fs::write(&d.source_info_file, python_indented_json(&d.info))?;
    Ok(())
}

/// JSON as Python's `json.dumps(obj, indent=True)` writes it: one space of
/// indentation per level and `", "`-free separators at line ends.
pub fn python_indented_json(v: &serde_json::Value) -> String {
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
    serde::Serialize::serialize(v, &mut ser).expect("JSON values serialize");
    String::from_utf8(buf).expect("serde_json writes UTF-8")
}

async fn download_url_file(ctx: &Context, item: &mut Item) -> anyhow::Result<()> {
    if !crate::item::set(&item.data.url_file) {
        return Ok(());
    }
    item.data.source_url_file = Some(format!("{}-urls.txt", item.data.source_warc_file_prefix));
    item.data.target_url_file = Some(format!("{}-urls.txt", item.data.target_warc_file_prefix));
    let path = item.data.source_url_file.clone().unwrap_or_default();
    loop {
        let url = item.data.url_file.clone().unwrap_or_default();
        match fetch_to_file(&ctx.http, &url, Path::new(&path)).await {
            Ok(size) => {
                item.log(format!("Downloaded {size} bytes from {url}"))
                    .await;
                return Ok(());
            }
            Err(e) => {
                item.log(format!("Exception raised in DownloadUrlFile: {e:#}"))
                    .await;
                // The file's URL may have gone bad; pick up any replacement.
                item.log("Refreshing file URL from ArchiveBot").await;
                if let Some(ident) = &item.data.ident
                    && let Some(new_url) = ctx
                        .control
                        .get_url_file(ident)
                        .await
                        .filter(|u| !u.is_empty())
                {
                    item.data.url_file = Some(new_url);
                }
                tokio::time::sleep(RETRY_DELAY).await;
            }
        }
    }
}

/// Streams a URL into a file.  Like the original, the body is saved
/// whatever the response status.
async fn fetch_to_file(http: &reqwest::Client, url: &str, path: &Path) -> anyhow::Result<u64> {
    let resp = http.get(url).send().await?;
    let mut file = tokio::fs::File::create(path).await?;
    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        file.write_all(&chunk?).await?;
    }
    file.flush().await?;
    Ok(tokio::fs::metadata(path).await?.len())
}

async fn wpull_download(ctx: &Context, item: &mut Item) -> anyhow::Result<()> {
    let ident = item.data.ident.clone().unwrap_or_default();
    loop {
        match ctx.control.is_aborted(&ident).await {
            Ok(true) => {
                item.log(format!("{ident} aborted, not starting wpull"))
                    .await;
                return Ok(());
            }
            Ok(false) => break,
            Err(_) => connection_lost(item, "WpullDownload").await,
        }
    }

    let (args, notes) = ctx.wpull_args.realize(&item.data);
    for n in notes {
        item.log(n).await;
    }

    let mut env: Vec<(String, String)> = vec![
        ("ITEM_IDENT".into(), ident.clone()),
        (
            "LOG_KEY".into(),
            item.data.log_key.clone().unwrap_or_default(),
        ),
        ("REDIS_URL".into(), ctx.redis_url.clone()),
        ("PYTHONIOENCODING".into(), "utf8:replace".into()),
    ];
    for key in [
        "PATH",
        "HOME",
        "LANG",
        "LC_ALL",
        "VIRTUAL_ENV",
        "ARCHIVEBOT_SHARED_CONFIG",
    ] {
        if let Ok(v) = std::env::var(key) {
            env.push((key.into(), v));
        }
    }
    // Let the hooks find the archivebot_wpull extension next to them.
    let mut pythonpath = ctx.pipeline_dir.display().to_string();
    if let Ok(p) = std::env::var("PYTHONPATH") {
        pythonpath = format!("{pythonpath}:{p}");
    }
    env.push(("PYTHONPATH".into(), pythonpath));

    run_external(
        item,
        "WpullDownload",
        &args,
        &env,
        Some(&ctx.pipeline_dir),
        b"",
        WPULL_ACCEPTED_EXIT_CODES,
    )
    .await
}

/// Runs a process until it exits with an accepted code, retrying every 30
/// seconds, and logs its output.
async fn run_external(
    item: &Item,
    name: &str,
    args: &[String],
    env: &[(String, String)],
    cwd: Option<&Path>,
    stdin_data: &[u8],
    accept: &[i32],
) -> anyhow::Result<()> {
    let desc = item.data.description();
    item.log(format!("Starting {name} for {desc}")).await;
    loop {
        let mut cmd = tokio::process::Command::new(&args[0]);
        cmd.args(&args[1..])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)));
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let code = match cmd.spawn() {
            Ok(mut child) => {
                let mut stdin = child.stdin.take();
                let mut write_error = false;
                if let Some(s) = stdin.as_mut()
                    && let Err(e) = s.write_all(stdin_data).await
                {
                    item.log(format!("Error writing to process: {e}")).await;
                    write_error = true;
                }
                drop(stdin);
                let out = child.stdout.take();
                let err = child.stderr.take();
                tokio::join!(relay(item, out), relay(item, err));
                let status = child.wait().await?;
                if write_error {
                    -1
                } else {
                    status.code().unwrap_or(-1)
                }
            }
            Err(e) => {
                item.log(format!("Could not start {}: {e}", args[0])).await;
                -1
            }
        };
        if accept.contains(&code) {
            item.log(format!("Finished {name} for {desc}")).await;
            return Ok(());
        }
        item.log(format!(
            "Process {name} returned exit code {code} for {desc}"
        ))
        .await;
        item.log(format!(
            "Retrying {name} for {desc} after {} seconds...",
            PROCESS_RETRY_DELAY.as_secs()
        ))
        .await;
        tokio::time::sleep(PROCESS_RETRY_DELAY).await;
    }
}

async fn relay<R: AsyncRead + Unpin>(item: &Item, pipe: Option<R>) {
    let Some(mut pipe) = pipe else { return };
    let mut buf = vec![0u8; 4096];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                item.output(String::from_utf8_lossy(&buf[..n]).into_owned())
                    .await
            }
        }
    }
}

async fn relabel_if_aborted(ctx: &Context, item: &mut Item) {
    let ident = item.data.ident.clone().unwrap_or_default();
    loop {
        match ctx.control.is_aborted(&ident).await {
            Ok(aborted) => {
                if aborted {
                    item.data.aborted = true;
                    item.data.warc_file_base = format!("{}-aborted", item.data.warc_file_base);
                    item.data.set_target_paths();
                    item.log(format!(
                        "Adjusted target WARC path to {}",
                        item.data.target_warc_file_prefix
                    ))
                    .await;
                }
                return;
            }
            Err(_) => connection_lost(item, "RelabelIfAborted").await,
        }
    }
}

/// The item's WARCs, sorted by name.
pub fn source_warc_filenames(d: &ItemData) -> std::io::Result<Vec<String>> {
    let prefix = Path::new(&d.source_warc_file_prefix);
    let dir = prefix.parent().unwrap_or(Path::new("."));
    let stem = prefix
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut names: Vec<String> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&stem) && n.ends_with(".warc.gz"))
        .map(|n| dir.join(n).display().to_string())
        .collect();
    names.sort();
    Ok(names)
}

/// Moves the WARCs, info file and URL file to their final names in the data
/// directory, then removes the item directory.
pub fn move_files(d: &mut ItemData) -> anyhow::Result<()> {
    let mut targets = Vec::new();
    for source in source_warc_filenames(d)? {
        let rest = source
            .strip_prefix(&d.source_warc_file_prefix)
            .context("WARC outside the item directory")?;
        let target = format!("{}{rest}", d.target_warc_file_prefix);
        std::fs::rename(&source, &target)?;
        targets.push(target);
    }
    d.target_warc_files = targets.clone();
    d.all_target_files = targets;
    d.all_target_files.push(d.target_info_file.clone());
    if let (Some(src), Some(dst)) = (&d.source_url_file, &d.target_url_file) {
        d.all_target_files.push(dst.clone());
        std::fs::rename(src, dst)?;
    }
    std::fs::rename(&d.source_info_file, &d.target_info_file)?;
    std::fs::remove_dir_all(&d.item_dir)?;
    Ok(())
}

async fn set_warc_size(ctx: &Context, item: &Item) {
    let ident = item.data.ident.clone().unwrap_or_default();
    loop {
        match ctx
            .control
            .set_warc_size(&ident, &item.data.target_warc_files)
            .await
        {
            Ok(()) => return,
            Err(_) => connection_lost(item, "SetWarcFileSizeInRedis").await,
        }
    }
}

/// The rsync command line used for uploads.
pub fn rsync_args(source_path: &str, target: &str) -> Vec<String> {
    [
        "rsync",
        "-rltvz",
        "--compress-level=9",
        "--timeout=300",
        "--contimeout=300",
        "--progress",
        "--bwlimit",
        "0",
        "--partial",
        "--partial-dir",
        ".rsync-tmp",
        "--files-from=-",
        source_path,
        target,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Paths of `files` relative to `base`, one per line, for `--files-from`.
pub fn files_from(files: &[String], base: &str) -> String {
    files
        .iter()
        .map(|f| {
            let rel = Path::new(f)
                .strip_prefix(base)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| f.clone());
            format!("{rel}\n")
        })
        .collect()
}

async fn rsync_upload(ctx: &Context, item: &Item) -> anyhow::Result<()> {
    let args = rsync_args(&item.data.data_dir, &ctx.rsync_url);
    let stdin = files_from(&item.data.all_target_files, &item.data.data_dir);
    let env: Vec<(String, String)> = ["PATH", "HOME", "RSYNC_PASSWORD"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    run_external(
        item,
        "RsyncUpload",
        &args,
        &env,
        None,
        stdin.as_bytes(),
        &[0],
    )
    .await
}

async fn mark_done(ctx: &Context, item: &Item) {
    let ident = item.data.ident.clone().unwrap_or_default();
    let log_key = item.data.log_key.clone().unwrap_or_default();
    loop {
        match ctx
            .control
            .mark_done(&ident, &log_key, &item.data.info, crate::EXPIRE_TIME)
            .await
        {
            Ok(()) => return,
            Err(_) => connection_lost(item, "MarkItemAsDone").await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn info_json_is_indented_like_python() {
        // json.dumps({"a": True, "b": None, "c": "x"}, indent=True)
        assert_eq!(
            python_indented_json(&json!({"a": true, "b": null, "c": "x"})),
            "{\n \"a\": true,\n \"b\": null,\n \"c\": \"x\"\n}"
        );
    }

    #[test]
    fn shallow_jobs_are_not_recursive() {
        let mut d = ItemData {
            fetch_depth: Some("shallow".into()),
            ..Default::default()
        };
        set_fetch_depth(&mut d);
        assert!(!d.recursive);
        let mut d = ItemData {
            fetch_depth: Some("inf".into()),
            ..Default::default()
        };
        set_fetch_depth(&mut d);
        assert!(d.recursive);
        assert_eq!(d.depth.as_deref(), Some("inf"));
    }

    #[test]
    fn upload_file_list_is_relative() {
        let files = vec![
            "/data/1/a.warc.gz".to_string(),
            "/data/1/a.json".to_string(),
        ];
        assert_eq!(files_from(&files, "/data/1"), "a.warc.gz\na.json\n");
    }

    #[test]
    fn paths_are_prepared_and_files_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = ItemData {
            data_dir: tmp.path().display().to_string(),
            ident: Some("abcdefgh".into()),
            slug: Some("example.com-inf".into()),
            url: "http://example.com/".into(),
            fetch_depth: Some("inf".into()),
            ..Default::default()
        };
        prepare_paths(&mut d).unwrap();
        assert!(
            d.warc_file_base.starts_with("example.com-inf-")
                && d.warc_file_base.ends_with("-abcde")
        );
        write_info(&mut d).unwrap();
        for suffix in ["-00000.warc.gz", "-00001.warc.gz", "-meta.warc.gz"] {
            std::fs::write(format!("{}{suffix}", d.source_warc_file_prefix), b"x").unwrap();
        }
        d.aborted = true;
        d.warc_file_base = format!("{}-aborted", d.warc_file_base);
        d.set_target_paths();
        write_info(&mut d).unwrap();
        move_files(&mut d).unwrap();

        assert_eq!(d.target_warc_files.len(), 3);
        assert!(
            d.target_warc_files
                .iter()
                .all(|f| Path::new(f).exists() && f.contains("-aborted-"))
        );
        assert!(Path::new(&d.target_info_file).exists());
        assert!(!Path::new(&d.item_dir).exists());
        let info: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&d.target_info_file).unwrap()).unwrap();
        assert_eq!(info["aborted"], json!(true));
        assert_eq!(info["fetch_depth"], json!("inf"));
    }
}
