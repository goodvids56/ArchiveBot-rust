//! IRC command parsing: every channel message goes through the bot's parser.
use archivebot_bot::commands::{Command, parse, url_pattern};
use md5::{Digest, Md5};

/// The checksum line bench/original/commands_bench.rb writes for a match.
fn render(c: &Command) -> String {
    let join = |name: &str, args: &[&str]| format!("{name} {}", args.join(" "));
    match c {
        Command::Archive {
            target,
            params,
            shallow,
            url_file,
        } => {
            let name = match (shallow, url_file) {
                (false, false) => "a",
                (false, true) => "af",
                (true, false) => "ao",
                (true, true) => "aof",
            };
            let mut args = vec![target.as_str()];
            args.extend(params.as_deref());
            join(name, &args)
        }
        Command::StatusSummary => join("status", &[]),
        Command::StatusIdent(i) => join("status_ident", &[i]),
        Command::StatusUrl(u) => join("status_url", &[u]),
        Command::Ignore { ident, pattern } => join("ig", &[ident, pattern]),
        Command::Unignore { ident, pattern } => join("unig", &[ident, pattern]),
        Command::IgnoreSets { ident, sets } => join("igset", &[ident, sets]),
        Command::Expire(i) => join("expire", &[i]),
        Command::SetDelay { ident, min, max } => join("delay", &[ident, min, max]),
        Command::SetConcurrency { ident, level } => join("con", &[ident, level]),
        Command::Yahoo(i) => join("yahoo", &[i]),
        Command::Abort(i) => join("abort", &[i]),
        Command::ToggleIgnores { ident, enabled } => {
            join("toggle", &[ident, if *enabled { "on" } else { "off" }])
        }
        Command::Pending => join("pending", &[]),
        Command::Stanbush(n) => join("stanbush", &[n]),
        Command::Explain { ident, note } => join("explain", &[ident, note]),
        Command::WhereIs(i) => join("whereis", &[i]),
    }
}

fn main() -> anyhow::Result<()> {
    let dir = archivebot_bench::input_dir();
    let text = std::fs::read_to_string(dir.join("irc.txt"))?;
    let messages: Vec<&str> = text.lines().collect();
    let schemes: Vec<String> = ["http", "https", "ftp"].map(String::from).into();
    let status_url = url_pattern(&schemes);
    archivebot_bench::report(messages.len(), &[], || {
        let mut h = Md5::new();
        let mut matched = 0;
        for m in &messages {
            for c in parse(m, &status_url) {
                matched += 1;
                h.update(render(&c));
                h.update(b"\n");
            }
        }
        format!("{matched}:{}", hex::encode(h.finalize()))
    });
    Ok(())
}
