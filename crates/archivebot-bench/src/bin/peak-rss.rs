//! Runs a command and writes its peak resident set size (KiB) to OUTFILE.
//!
//! ```text
//! peak-rss OUTFILE COMMAND [ARGS...]
//! ```
//!
//! Linux carries a parent's high-water mark into a child it forks, so a
//! harness that measures its children directly sees its own size as a floor.
//! This launcher is small, so the floor it passes on is about a megabyte.
use std::os::unix::process::ExitStatusExt;
use std::process::Command;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let out = args
        .next()
        .expect("usage: peak-rss OUTFILE COMMAND [ARGS...]");
    let program = args
        .next()
        .expect("usage: peak-rss OUTFILE COMMAND [ARGS...]");
    let child = Command::new(program).args(args).spawn()?;
    let pid = child.id() as libc::pid_t;
    let mut status = 0;
    // SAFETY: rusage is plain data; wait4 fills it in.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: pid is our own child, which nothing else waits for.
    if unsafe { libc::wait4(pid, &mut status, 0, &mut usage) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    std::mem::forget(child);
    std::fs::write(out, usage.ru_maxrss.to_string())?;
    let status = std::process::ExitStatus::from_raw(status);
    std::process::exit(status.code().unwrap_or(1));
}
