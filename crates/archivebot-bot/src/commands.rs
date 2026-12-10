//! Recognizes bot commands in channel messages.
//!
//! The patterns are the original Ruby ones.  As with Cinch, every pattern is
//! tried and every matching command runs, in the order listed.

use std::sync::LazyLock;

use fancy_regex::Regex;

pub const AC: &str = r"([^\s]+)(?:\s+(.+))?";
pub const IDENT: &str = r"[0-9a-z]+";
pub const DELAY_SPEC: &str = r"[\d]{1,7}";

/// Substitutes the shared fragments into a pattern template.
fn expand(template: &str) -> String {
    template
        .replace("{AC}", AC)
        .replace("{IDENT}", IDENT)
        .replace("{DELAY_SPEC}", DELAY_SPEC)
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("command pattern")
}

macro_rules! pattern {
    ($name:ident, $fmt:expr) => {
        pub static $name: LazyLock<Regex> = LazyLock::new(|| re(&expand($fmt)));
    };
}

pattern!(
    ARCHIVE,
    r"\A(?:!a|!archive|!firstworldproblems)(?!\s+<)\s+{AC}\s*\z"
);
pattern!(
    ARCHIVE_FILE,
    r"\A(?:!a|!archive|!firstworldproblems)\s+<\s+{AC}\s*\z"
);
pattern!(ARCHIVEONLY, r"\A(?:!ao|!archiveonly)(?!\s+<)\s+{AC}\s*\z");
pattern!(ARCHIVEONLY_FILE, r"\A(?:!ao|!archiveonly)\s+<\s+{AC}\s*\z");
pattern!(
    SET_DELAY,
    r"\A!d(?:elay)?\s+({IDENT})\s+({DELAY_SPEC})\s+({DELAY_SPEC})\s*\z"
);
pattern!(
    SET_CONCURRENCY,
    r"\A!con(?:currency)?\s+({IDENT})\s+(\d{1,2})\s*\z"
);
pattern!(IGNORE, r"\A!ig(?:nore)?\s+({IDENT})\s+([^\s]+)\s*\z");
pattern!(UNIGNORE, r"\A!unig(?:nore)?\s+({IDENT})\s+([^\s]+)\s*\z");
pattern!(WHEREIS, r"\A!w(?:hereis)?\s+({IDENT})\s*\z");
pattern!(STATUS_SUMMARY, r"\A!status\z");
pattern!(STATUS_IDENT, r"\A!status ({IDENT})\z");
pattern!(IGNORE_SET, r"\A!ig(?:nore)?set ({IDENT}) (.+)");
pattern!(EXPIRE, r"\A!expire ({IDENT})\z");
pattern!(YAHOO, r"\A!yahoo ({IDENT})\z");
pattern!(ABORT, r"\A!abort ({IDENT})\z");
pattern!(
    IGNORE_REPORTS,
    r"\A(?:!igrep|!ignorereports) ({IDENT}) (on|off)\z"
);
pattern!(IGOFF, r"\A!igoff ({IDENT})\z");
pattern!(IGON, r"\A!igon ({IDENT})\z");
pattern!(PENDING, r"\A!pending\z");
pattern!(STANBUSH, r"\A!stanbush (.+)\z");
pattern!(EXPLAIN, r"\A!ex(?:plain)? ({IDENT}) (.+)\z");

/// A recognized command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Archive {
        target: String,
        params: Option<String>,
        shallow: bool,
        url_file: bool,
    },
    StatusSummary,
    StatusIdent(String),
    StatusUrl(String),
    Ignore {
        ident: String,
        pattern: String,
    },
    Unignore {
        ident: String,
        pattern: String,
    },
    IgnoreSets {
        ident: String,
        sets: String,
    },
    Expire(String),
    SetDelay {
        ident: String,
        min: String,
        max: String,
    },
    SetConcurrency {
        ident: String,
        level: String,
    },
    Yahoo(String),
    Abort(String),
    ToggleIgnores {
        ident: String,
        enabled: bool,
    },
    Pending,
    Stanbush(String),
    Explain {
        ident: String,
        note: String,
    },
    WhereIs(String),
}

fn caps(re: &Regex, text: &str) -> Option<Vec<Option<String>>> {
    let c = re.captures(text).ok()??;
    Some(
        (1..c.len())
            .map(|i| c.get(i).map(|m| m.as_str().to_string()))
            .collect(),
    )
}

fn one(re: &Regex, text: &str) -> Option<String> {
    caps(re, text)?.into_iter().next().flatten()
}

fn two(re: &Regex, text: &str) -> Option<(String, String)> {
    let mut c = caps(re, text)?.into_iter();
    Some((c.next()??, c.next()??))
}

/// Builds the `!status URL` pattern for the accepted schemes.
pub fn url_pattern(schemes: &[String]) -> Regex {
    let alts: Vec<String> = schemes
        .iter()
        .map(|s| fancy_regex::escape(s).into_owned())
        .collect();
    re(&format!(r"\A!status ((?:{})://.+)\z", alts.join("|")))
}

/// Every command in `text`, in handler order.
pub fn parse(text: &str, status_url: &Regex) -> Vec<Command> {
    let mut out = Vec::new();
    // Every pattern is anchored at a leading "!", so ordinary chatter can
    // skip the regexes entirely.
    if !text.starts_with('!') {
        return out;
    }
    let archive = |re: &Regex, shallow, url_file| {
        caps(re, text).map(|c| {
            let mut c = c.into_iter();
            Command::Archive {
                target: c.next().flatten().unwrap_or_default(),
                params: c.next().flatten(),
                shallow,
                url_file,
            }
        })
    };
    out.extend(archive(&ARCHIVE, false, false));
    out.extend(archive(&ARCHIVE_FILE, false, true));
    out.extend(archive(&ARCHIVEONLY, true, false));
    out.extend(archive(&ARCHIVEONLY_FILE, true, true));
    if STATUS_SUMMARY.is_match(text).unwrap_or(false) {
        out.push(Command::StatusSummary);
    }
    out.extend(one(&STATUS_IDENT, text).map(Command::StatusIdent));
    out.extend(one(status_url, text).map(Command::StatusUrl));
    out.extend(two(&IGNORE, text).map(|(ident, pattern)| Command::Ignore { ident, pattern }));
    out.extend(two(&UNIGNORE, text).map(|(ident, pattern)| Command::Unignore { ident, pattern }));
    out.extend(two(&IGNORE_SET, text).map(|(ident, sets)| Command::IgnoreSets { ident, sets }));
    out.extend(one(&EXPIRE, text).map(Command::Expire));
    if let Some(c) = caps(&SET_DELAY, text) {
        let mut c = c.into_iter().flatten();
        if let (Some(ident), Some(min), Some(max)) = (c.next(), c.next(), c.next()) {
            out.push(Command::SetDelay { ident, min, max });
        }
    }
    out.extend(
        two(&SET_CONCURRENCY, text).map(|(ident, level)| Command::SetConcurrency { ident, level }),
    );
    out.extend(one(&YAHOO, text).map(Command::Yahoo));
    out.extend(one(&ABORT, text).map(Command::Abort));
    out.extend(
        two(&IGNORE_REPORTS, text).map(|(ident, mode)| Command::ToggleIgnores {
            ident,
            enabled: mode == "on",
        }),
    );
    out.extend(one(&IGOFF, text).map(|ident| Command::ToggleIgnores {
        ident,
        enabled: false,
    }));
    out.extend(one(&IGON, text).map(|ident| Command::ToggleIgnores {
        ident,
        enabled: true,
    }));
    if PENDING.is_match(text).unwrap_or(false) {
        out.push(Command::Pending);
    }
    out.extend(one(&STANBUSH, text).map(Command::Stanbush));
    out.extend(two(&EXPLAIN, text).map(|(ident, note)| Command::Explain { ident, note }));
    out.extend(one(&WHEREIS, text).map(Command::WhereIs));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(re: &Regex, text: &str) -> Option<Vec<Option<String>>> {
        caps(re, text)
    }

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn archive_command() {
        assert_eq!(
            m(&ARCHIVE, "!archive     http://www.example.com/     ").unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(&ARCHIVE, "!archive http://www.example.com/").unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(&ARCHIVE, "!firstworldproblems http://www.example.com/").unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(&ARCHIVE, "!a http://www.example.com/").unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(&ARCHIVE, "!a http://www.example.com/--ignores=blogs").unwrap()[0],
            s("http://www.example.com/--ignores=blogs")
        );
        assert_eq!(
            m(&ARCHIVE, "!a http://www.example.com/ --ignores=blogs").unwrap(),
            vec![s("http://www.example.com/"), s("--ignores=blogs")]
        );
        assert_eq!(
            m(
                &ARCHIVE,
                "!a http://www.example.com/ --ignores=blogs --someother=param"
            )
            .unwrap(),
            vec![
                s("http://www.example.com/"),
                s("--ignores=blogs --someother=param")
            ]
        );
        assert!(m(&ARCHIVE, "!a < http://www.example.com/urls.txt").is_none());
    }

    #[test]
    fn archiveonly_command() {
        assert_eq!(
            m(
                &ARCHIVEONLY,
                "!archiveonly     http://www.example.com/     "
            )
            .unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(&ARCHIVEONLY, "!archiveonly http://www.example.com/").unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(&ARCHIVEONLY, "!ao http://www.example.com/").unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(&ARCHIVEONLY, "!ao http://www.example.com/--ignores=blogs").unwrap()[0],
            s("http://www.example.com/--ignores=blogs")
        );
        assert_eq!(
            m(&ARCHIVEONLY, "!ao http://www.example.com/ --ignores=blogs").unwrap(),
            vec![s("http://www.example.com/"), s("--ignores=blogs")]
        );
        assert_eq!(
            m(
                &ARCHIVEONLY,
                "!ao http://www.example.com/ --ignores=blogs --someother=param"
            )
            .unwrap(),
            vec![
                s("http://www.example.com/"),
                s("--ignores=blogs --someother=param")
            ]
        );
        assert!(m(&ARCHIVEONLY, "!ao < http://www.example.com/urls.txt").is_none());
        assert!(
            m(
                &ARCHIVEONLY,
                "!archiveonly < http://www.example.com/urls.txt"
            )
            .is_none()
        );
    }

    #[test]
    fn archive_file_commands() {
        assert_eq!(
            m(&ARCHIVE_FILE, "!a <     http://www.example.com/     ").unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(&ARCHIVE_FILE, "!a < http://www.example.com/urls.txt").unwrap()[0],
            s("http://www.example.com/urls.txt")
        );
        assert_eq!(
            m(&ARCHIVEONLY_FILE, "!ao <     http://www.example.com/     ").unwrap()[0],
            s("http://www.example.com/")
        );
        assert_eq!(
            m(
                &ARCHIVEONLY_FILE,
                "!archiveonly < http://www.example.com/urls.txt"
            )
            .unwrap()[0],
            s("http://www.example.com/urls.txt")
        );
        assert_eq!(
            m(&ARCHIVEONLY_FILE, "!ao < http://www.example.com/urls.txt").unwrap()[0],
            s("http://www.example.com/urls.txt")
        );
    }

    #[test]
    fn ignore_commands() {
        assert_eq!(
            m(&IGNORE, "!ig       foobar     barbaz    ").unwrap(),
            vec![s("foobar"), s("barbaz")]
        );
        assert_eq!(
            m(&UNIGNORE, "!unig       foobar     barbaz    ").unwrap(),
            vec![s("foobar"), s("barbaz")]
        );
    }

    #[test]
    fn set_delay_command() {
        for cmd in ["!delay", "!d"] {
            assert_eq!(
                m(
                    &SET_DELAY,
                    &format!("{cmd} f4pg9usx4j96ki3zczwlczu51 500 750")
                )
                .unwrap(),
                vec![s("f4pg9usx4j96ki3zczwlczu51"), s("500"), s("750")]
            );
            assert!(
                m(
                    &SET_DELAY,
                    &format!("{cmd} f4pg9usx4j96ki3zczwlczu51 500.5 751.5")
                )
                .is_none()
            );
            assert!(
                m(
                    &SET_DELAY,
                    &format!("{cmd} f4pg9usx4j96ki3zczwlczu51 500.5 -751.5")
                )
                .is_none()
            );
            assert!(
                m(
                    &SET_DELAY,
                    &format!("{cmd} f4pg9usx4j96ki3zczwlczu51 0 10000000")
                )
                .is_none()
            );
        }
    }

    #[test]
    fn set_concurrency_command() {
        assert_eq!(
            m(&SET_CONCURRENCY, "!concurrency f4pg9usx4j96ki3zczwlczu51 8").unwrap(),
            vec![s("f4pg9usx4j96ki3zczwlczu51"), s("8")]
        );
        assert_eq!(
            m(&SET_CONCURRENCY, "!con f4pg9usx4j96ki3zczwlczu51 8").unwrap(),
            vec![s("f4pg9usx4j96ki3zczwlczu51"), s("8")]
        );
        assert!(
            m(
                &SET_CONCURRENCY,
                "!con f4pg9usx4j96ki3zczwlczu51 9000 300000"
            )
            .is_none()
        );
    }

    #[test]
    fn whereis_command() {
        assert_eq!(
            m(&WHEREIS, "!whereis f4pg9usx4j96ki3zczwlczu51").unwrap()[0],
            s("f4pg9usx4j96ki3zczwlczu51")
        );
        assert_eq!(
            m(&WHEREIS, "!w f4pg9usx4j96ki3zczwlczu51").unwrap()[0],
            s("f4pg9usx4j96ki3zczwlczu51")
        );
    }

    #[test]
    fn dispatch() {
        let url = url_pattern(&["http".into(), "https".into(), "ftp".into()]);
        assert_eq!(parse("!status", &url), vec![Command::StatusSummary]);
        assert_eq!(
            parse("!status abc123", &url),
            vec![Command::StatusIdent("abc123".into())]
        );
        assert_eq!(
            parse("!status http://x.com/", &url),
            vec![Command::StatusUrl("http://x.com/".into())]
        );
        assert_eq!(
            parse("!igset abc blogs, forums", &url),
            vec![Command::IgnoreSets {
                ident: "abc".into(),
                sets: "blogs, forums".into()
            }]
        );
        assert_eq!(
            parse("!igoff abc", &url),
            vec![Command::ToggleIgnores {
                ident: "abc".into(),
                enabled: false
            }]
        );
        assert_eq!(
            parse("!igrep abc on", &url),
            vec![Command::ToggleIgnores {
                ident: "abc".into(),
                enabled: true
            }]
        );
        assert_eq!(
            parse("!ex abc shutting down", &url),
            vec![Command::Explain {
                ident: "abc".into(),
                note: "shutting down".into()
            }]
        );
        assert_eq!(
            parse("!ao < http://x/urls.txt --pipeline=p", &url),
            vec![Command::Archive {
                target: "http://x/urls.txt".into(),
                params: Some("--pipeline=p".into()),
                shallow: true,
                url_file: true
            }]
        );
        assert!(parse("hello !a http://x", &url).is_empty());
    }
}
