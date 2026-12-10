//! Runs ArchiveBot end to end: starts the bot, firehose, dashboard,
//! pipeline, cogs and test site (via the `test/run_*.sh` scripts), asks the
//! bot over IRC to archive the test site, and checks that the job finishes
//! and its WARCs are uploaded.
//!
//! Needs an IRC server on 127.0.0.1:6667, Redis, CouchDB and rsync, as set
//! up by the CI workflow.  Exits with 42 on failure.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process};
use std::time::{Duration, Instant};

use futures::StreamExt;
use irc::client::prelude::*;
use rand::Rng;

const CHANNEL: &str = "#atbot-test";
const BOT_NICK: &str = "atbot";
const TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Default)]
struct Flags {
    queued: bool,
    finished: bool,
    ident: Option<String>,
}

struct Procs(Vec<(String, Child)>);

impl Procs {
    fn spawn(&mut self, script: &Path) -> anyhow::Result<()> {
        let child = Process::new(script).process_group(0).spawn()?;
        self.0.push((script.display().to_string(), child));
        Ok(())
    }

    fn check_alive(&mut self) -> anyhow::Result<()> {
        for (name, child) in &mut self.0 {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("{name} exited: {status}");
            }
        }
        Ok(())
    }
}

impl Drop for Procs {
    fn drop(&mut self) {
        for sig in [libc_sig::TERM, libc_sig::KILL] {
            for (name, child) in &self.0 {
                println!("Signal {sig} to {name}");
                let _ = Process::new("kill")
                    .arg(format!("-{sig}"))
                    .arg(format!("-{}", child.id()))
                    .status();
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

mod libc_sig {
    pub const TERM: &str = "TERM";
    pub const KILL: &str = "KILL";
}

fn glob_count(dir: &str, short_ident: &str, suffix: &str) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.contains(short_ident) && n.ends_with(suffix)
                })
                .count()
        })
        .unwrap_or(0)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().skip(1).any(|a| a == "-h" || a == "--help") {
        println!("Runs ArchiveBot end to end against an IRC server on 127.0.0.1:6667\n");
        println!("Usage: archivebot-integration-runner [TEST_DIR]\n");
        println!("TEST_DIR holds the run_*.sh scripts (default: test). Exits with 42 on failure.");
        return Ok(());
    }
    let test_dir: PathBuf = std::env::args_os()
        .nth(1)
        .map(Into::into)
        .unwrap_or_else(|| "test".into());

    let config = Config {
        nickname: Some("obsessive".into()),
        alt_nicks: (0..10).map(|i| format!("obsessive{i}")).collect(),
        server: Some("127.0.0.1".into()),
        port: Some(6667),
        use_tls: Some(false),
        channels: vec![CHANNEL.into()],
        ..Config::default()
    };
    let mut client = Client::from_config(config).await?;
    client.identify()?;
    let mut stream = client.stream()?;

    println!("Wait to avoid reconnect flooding");
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(m) = stream.next().await {
            m?;
        }
        anyhow::Ok(())
    })
    .await;

    let mut procs = Procs(Vec::new());
    for script in [
        "run_bot.sh",
        "run_firehose.sh",
        "run_dashboard.sh",
        "run_pipeline.sh",
        "run_cogs.sh",
        "run_test_server.sh",
    ] {
        procs.spawn(&test_dir.join(script))?;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    procs.check_alive()?;

    let ident_re = regex::Regex::new(r"!status ([a-z0-9]+)")?;
    let mut flags = Flags::default();
    let start = Instant::now();
    while start.elapsed() < TIMEOUT && !(flags.queued && flags.finished && flags.ident.is_some()) {
        let Ok(Some(message)) =
            tokio::time::timeout(Duration::from_millis(200), stream.next()).await
        else {
            continue;
        };
        let message = message?;
        let nick = message.source_nickname().unwrap_or("").to_string();
        match &message.command {
            Command::JOIN(chan, _, _) if nick == BOT_NICK => {
                let n: u32 = rand::rng().random_range(0..=1000);
                client.send_privmsg(chan, format!("!ao http://localhost:8866?{n}"))?;
            }
            Command::PRIVMSG(target, text) if target.starts_with('#') => {
                println!("<{nick}> {text}");
                if text.contains("Queued") {
                    flags.queued = true;
                } else if text.contains("finished") {
                    flags.finished = true;
                } else if let Some(c) = ident_re.captures(text) {
                    flags.ident = Some(c[1].to_string());
                }
            }
            _ => {}
        }
    }

    let short: String = flags
        .ident
        .clone()
        .unwrap_or_default()
        .chars()
        .take(5)
        .collect();
    let warcs = if short.is_empty() {
        0
    } else {
        glob_count("/tmp/warc", &short, ".gz")
    };
    let uploaded = if short.is_empty() {
        0
    } else {
        glob_count("/tmp/rsync", &short, ".json")
    };

    println!("---FIN---");
    println!("{flags:?} warc_dir={warcs} rsync_dir={uploaded}");
    if !(flags.queued && flags.finished && flags.ident.is_some() && warcs > 0 && uploaded > 0) {
        println!("FAIL!");
        drop(procs);
        std::process::exit(42);
    }
    procs.check_alive()?;
    Ok(())
}
