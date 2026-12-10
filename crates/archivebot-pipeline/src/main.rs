//! Runs an ArchiveBot pipeline.
//!
//! ```text
//! archivebot-pipeline [--concurrent N] NICKNAME
//! ```
//!
//! Needs `REDIS_URL`, `RSYNC_URL` and `FINISHED_WARCS_DIR`.  Create a file
//! named `STOP` in the pipeline directory, or press ^C, to finish the
//! current jobs and exit; press ^C twice to exit at once.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use archivebot::SharedConfig;
use archivebot::control::Control;
use archivebot_pipeline::monitoring::{self, PipelineIdentity};
use archivebot_pipeline::tasks::{self, Context, Outcome};
use archivebot_pipeline::util::find_executable;
use archivebot_pipeline::wpull_args::WpullArgs;
use archivebot_pipeline::{PHANTOMJS_VERSION, default_user_agent};
use clap::Parser;
use tokio::sync::Semaphore;

#[derive(Parser)]
#[command(
    name = "archivebot-pipeline",
    about = "Runs ArchiveBot jobs with wpull",
    version
)]
struct Opts {
    /// Your nickname, shown on the dashboard
    nickname: String,

    /// Number of jobs to run at once
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=20))]
    concurrent: u32,

    /// Directory holding wpull_hooks.py, wpull_plugin.py and the wpull
    /// wrapper; wpull runs there
    #[arg(long, default_value = "pipeline")]
    pipeline_dir: PathBuf,

    /// Where jobs keep their files while running (default: PIPELINE_DIR/data)
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// File whose existence makes the pipeline stop taking jobs
    #[arg(long, default_value = "STOP")]
    stop_file: PathBuf,

    /// Keep item directories after jobs finish
    #[arg(long)]
    keep_data: bool,

    /// Skip the wpull preflight check
    #[arg(long)]
    skip_preflight: bool,

    /// Accepted for compatibility with seesaw's runner; there is no web
    /// interface.
    #[arg(long, hide = true)]
    disable_web_server: bool,
}

fn env(name: &str) -> anyhow::Result<String> {
    std::env::var(name).with_context(|| format!("{name} not set."))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let opts = Opts::parse();

    let pipeline_dir = std::fs::canonicalize(&opts.pipeline_dir).with_context(|| {
        format!(
            "pipeline directory {} not found",
            opts.pipeline_dir.display()
        )
    })?;
    let data_dir = opts
        .data_dir
        .clone()
        .unwrap_or_else(|| pipeline_dir.join("data"));
    std::fs::create_dir_all(&data_dir)?;
    let stop_file = if opts.stop_file.is_absolute() {
        opts.stop_file.clone()
    } else {
        pipeline_dir.join(&opts.stop_file)
    };

    let wpull_candidate = pipeline_dir.join("wpull").display().to_string();
    let wpull_exe = find_executable(
        "Wpull",
        None,
        &[wpull_candidate.as_str(), "wpull"],
        "--version",
    )
    .context("No usable Wpull found.")?;
    let phantomjs_candidates = [
        "phantomjs".to_string(),
        pipeline_dir.join("phantomjs").display().to_string(),
        pipeline_dir.join("../phantomjs").display().to_string(),
    ];
    let candidates: Vec<&str> = phantomjs_candidates.iter().map(String::as_str).collect();
    let phantomjs = find_executable("PhantomJS", Some(PHANTOMJS_VERSION), &candidates, "-v")
        .with_context(|| format!("PhantomJS {PHANTOMJS_VERSION} was not found."))?;

    let rsync_url = env("RSYNC_URL")?;
    let redis_url = env("REDIS_URL")?;
    let finished_warcs_dir = env("FINISHED_WARCS_DIR")?;
    ensure!(
        std::env::var_os("TMUX").is_some()
            || std::env::var_os("STY").is_some()
            || std::env::var("NO_SCREEN").as_deref() == Ok("1"),
        "Refusing to start outside of screen or tmux, set NO_SCREEN=1 to override"
    );
    if ["ignorednick", "YOURNICKHERE"].contains(&opts.nickname.as_str()) {
        bail!("please use a real nickname");
    }
    let ao_only = std::env::var("AO_ONLY").is_ok_and(|v| !v.is_empty());

    let wpull_version = String::from_utf8_lossy(
        &std::process::Command::new(&wpull_exe)
            .arg("--version")
            .output()
            .context("running wpull --version")?
            .stdout,
    )
    .trim()
    .to_string();
    let runtime = python_version(&wpull_exe);

    let shared = SharedConfig::get();
    let control = Arc::new(
        Control::connect(&redis_url, shared.log_channel(), shared.pipeline_channel()).await?,
    );
    let identity = Arc::new(PipelineIdentity::current());

    let wpull_args = WpullArgs {
        default_user_agent: default_user_agent(&wpull_version),
        wpull_exe,
        phantomjs_exe: phantomjs,
        finished_warcs_dir,
        plugin_script: pipeline_dir.join("wpull_plugin.py").display().to_string(),
    };

    tokio::spawn(monitoring::run(
        control.clone(),
        identity.clone(),
        data_dir.clone(),
        opts.nickname.clone(),
        runtime,
    ));

    if !opts.skip_preflight {
        archivebot_pipeline::preflight::check_wpull_args(&wpull_args, &pipeline_dir).await?;
    }

    println!("{}", "*".repeat(60));
    println!("Pipeline ID: {}", identity.id);
    if ao_only {
        println!("!ao-only mode enabled");
    }
    println!("{}", "*".repeat(60));
    println!();

    let ctx = Arc::new(Context {
        control: control.clone(),
        pipeline_id: identity.id.clone(),
        nickname: opts.nickname.clone(),
        ao_only,
        data_dir,
        pipeline_dir,
        wpull_args,
        redis_url,
        rsync_url,
        upload_slots: Semaphore::new(2),
        stopping: false.into(),
        keep_data: opts.keep_data,
        http: reqwest::Client::builder()
            .user_agent(format!("ArchiveBot/{}", archivebot_pipeline::VERSION))
            .build()?,
    });

    // Stop requests: ^C/SIGTERM once to drain, twice to quit; or a STOP file.
    {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            let mut stops = 0;
            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {},
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {
                        if !stop_file.exists() || ctx.stopping() { continue; }
                        println!("{} exists; finishing current jobs, then stopping.", stop_file.display());
                        ctx.stopping.store(true, Ordering::Relaxed);
                        continue;
                    },
                }
                stops += 1;
                if stops == 1 {
                    println!("Stopping after current jobs finish.  Press ^C again to quit now.");
                    ctx.stopping.store(true, Ordering::Relaxed);
                } else {
                    println!("Quitting.");
                    ctx.control.unregister_pipeline(&ctx.pipeline_id).await;
                    std::process::exit(1);
                }
            }
        });
    }

    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..opts.concurrent {
        let ctx = ctx.clone();
        workers.spawn(async move {
            while !ctx.stopping() {
                match tasks::run_item(&ctx).await {
                    Ok(Outcome::Done) => {}
                    Ok(Outcome::Canceled) => break,
                    // The failure is in the item's log; pause before the next item.
                    Err(_) => tokio::time::sleep(tasks::RETRY_DELAY).await,
                }
            }
        });
    }
    while workers.join_next().await.is_some() {}

    control.unregister_pipeline(&identity.id).await;
    println!("Pipeline stopped.");
    Ok(())
}

/// The Python version wpull runs on, for pipeline reports.
fn python_version(wpull_exe: &str) -> String {
    // The wrapper script's interpreter, if it has a shebang line.
    let interpreter = std::fs::read_to_string(wpull_exe)
        .ok()
        .and_then(|s| {
            s.lines()
                .next()
                .and_then(|l| l.strip_prefix("#!"))
                .map(str::to_string)
        })
        .unwrap_or_else(|| "/usr/bin/env python3".into());
    let mut parts = interpreter.split_whitespace();
    let Some(prog) = parts.next() else {
        return "(unknown)".into();
    };
    std::process::Command::new(prog)
        .args(parts)
        .args(["-c", "import sys; print(sys.version)"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "(unknown)".into())
}
