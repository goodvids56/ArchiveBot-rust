//! Parses `!archive` options, with the syntax and error messages of the
//! Trollop parser the Ruby bot used.

use std::collections::HashSet;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobOptions {
    pub phantomjs: bool,
    pub phantomjs_scroll: Option<i64>,
    pub phantomjs_wait: Option<f64>,
    pub no_phantomjs_smart_scroll: bool,
    pub no_offsite_links: bool,
    pub ignore_sets: Option<Vec<String>>,
    pub pipeline: Option<String>,
    pub user_agent_alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownOptionError(pub String);

impl std::fmt::Display for UnknownOptionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UnknownOptionError {}

#[derive(Clone, Copy)]
enum Kind {
    Flag,
    Integer,
    Float,
    Str,
}

const OPTIONS: &[(&str, Kind)] = &[
    ("phantomjs", Kind::Flag),
    ("phantomjs-scroll", Kind::Integer),
    ("phantomjs-wait", Kind::Float),
    ("no-phantomjs-smart-scroll", Kind::Flag),
    ("no-offsite-links", Kind::Flag),
    ("ignore-sets", Kind::Str),
    ("pipeline", Kind::Str),
    ("user-agent-alias", Kind::Str),
];

fn is_integer(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit() || c == b'_')
}

fn is_float(s: &str) -> bool {
    // Trollop: /^-?((\d+(\.\d+)?)|(\.\d+))([eE][-+]?[\d]+)?$/
    let s = s.strip_prefix('-').unwrap_or(s);
    let (mantissa, exp) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit());
    let mantissa_ok = match mantissa.split_once('.') {
        Some((a, b)) => (a.is_empty() || digits(a)) && digits(b),
        None => digits(mantissa),
    };
    let exp_ok = exp.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)));
    mantissa_ok && exp_ok
}

/// Parses an options string such as `--ignore-sets=blogs,forums --phantomjs`.
/// Words that are not options are ignored, as Trollop did.
pub fn parse(params: Option<&str>) -> Result<JobOptions, UnknownOptionError> {
    let words: Vec<&str> = params.unwrap_or("").split_whitespace().collect();
    let mut opts = JobOptions::default();
    let mut seen = HashSet::new();
    let mut i = 0;

    while i < words.len() {
        let word = words[i];
        i += 1;
        if word == "--" {
            break;
        }
        let Some(body) = word.strip_prefix("--") else {
            if word.starts_with('-') && word.len() > 1 {
                return Err(UnknownOptionError(format!("unknown argument '{word}'")));
            }
            continue;
        };
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (body, None),
        };
        let Some(&(name, kind)) = OPTIONS.iter().find(|(n, _)| *n == name) else {
            return Err(UnknownOptionError(format!("unknown argument '--{name}'")));
        };
        if !seen.insert(name) {
            return Err(UnknownOptionError(format!(
                "option '--{name}' specified multiple times"
            )));
        }

        let value = match kind {
            Kind::Flag => None,
            _ => match inline {
                Some(v) => Some(v.to_string()),
                None if i < words.len() && !words[i].starts_with('-') => {
                    i += 1;
                    Some(words[i - 1].to_string())
                }
                None => {
                    return Err(UnknownOptionError(format!(
                        "option '--{name}' needs a parameter"
                    )));
                }
            },
        };

        match (name, kind, value) {
            ("phantomjs", ..) => opts.phantomjs = true,
            ("no-phantomjs-smart-scroll", ..) => opts.no_phantomjs_smart_scroll = true,
            ("no-offsite-links", ..) => opts.no_offsite_links = true,
            ("phantomjs-scroll", _, Some(v)) => {
                if !is_integer(&v) {
                    return Err(UnknownOptionError(format!(
                        "option '--{name}' needs an integer"
                    )));
                }
                opts.phantomjs_scroll = Some(v.replace('_', "").parse().unwrap_or(i64::MAX));
            }
            ("phantomjs-wait", _, Some(v)) => {
                if !is_float(&v) {
                    return Err(UnknownOptionError(format!(
                        "option '--{name}' needs a floating-point number"
                    )));
                }
                opts.phantomjs_wait = Some(v.parse().unwrap_or(0.0));
            }
            ("ignore-sets", _, Some(v)) => {
                opts.ignore_sets = Some(v.split(',').map(str::to_string).collect())
            }
            ("pipeline", _, Some(v)) => opts.pipeline = Some(v),
            ("user-agent-alias", _, Some(v)) => opts.user_agent_alias = Some(v),
            _ => unreachable!(),
        }
    }

    Ok(opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> JobOptions {
        parse(Some(s)).unwrap()
    }

    #[test]
    fn recognizes_options() {
        assert!(p("--phantomjs").phantomjs);
        assert_eq!(p("--phantomjs-scroll=10").phantomjs_scroll, Some(10));
        assert_eq!(p("--phantomjs-wait=4.25").phantomjs_wait, Some(4.25));
        assert!(p("--no-phantomjs-smart-scroll").no_phantomjs_smart_scroll);
        assert!(p("--no-offsite-links").no_offsite_links);
        assert_eq!(
            p("--ignore-sets=A,B").ignore_sets,
            Some(vec!["A".to_string(), "B".to_string()])
        );
        assert_eq!(p("--pipeline=ID").pipeline.as_deref(), Some("ID"));
        assert_eq!(
            p("--user-agent-alias=firefox").user_agent_alias.as_deref(),
            Some("firefox")
        );
    }

    #[test]
    fn space_separated_values() {
        assert_eq!(
            p("--pipeline ID --phantomjs").pipeline.as_deref(),
            Some("ID")
        );
        assert_eq!(
            p("--ignore-sets blogs,forums").ignore_sets.unwrap().len(),
            2
        );
    }

    #[test]
    fn empty_and_leftovers() {
        assert_eq!(parse(None).unwrap(), JobOptions::default());
        assert_eq!(p("  stray  words  "), JobOptions::default());
    }

    #[test]
    fn unknown_options_are_errors_naming_the_option() {
        let e = parse(Some("--foo=bar")).unwrap_err();
        assert!(e.0.contains("--foo"), "{e}");
    }

    #[test]
    fn bad_values() {
        assert!(
            parse(Some("--phantomjs-scroll=ten"))
                .unwrap_err()
                .0
                .contains("integer")
        );
        assert!(
            parse(Some("--phantomjs-wait=x"))
                .unwrap_err()
                .0
                .contains("floating-point")
        );
        assert!(
            parse(Some("--pipeline"))
                .unwrap_err()
                .0
                .contains("needs a parameter")
        );
        assert!(
            parse(Some("--pipeline=a --pipeline=b"))
                .unwrap_err()
                .0
                .contains("multiple times")
        );
    }
}
