//! Tests URLs against a job's ignore patterns.
//!
//! Patterns are Python-syntax regular expressions (see [`crate::pyregex`])
//! searched anywhere in the URL.  Two placeholders are expanded before
//! matching: `{primary_url}` and `{primary_netloc}` become the regex-escaped
//! top-level URL of the item being fetched and its network location.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use fancy_regex::Regex;

use crate::pyregex;

const PRIMARY_URL: &str = "{primary_url}";
const PRIMARY_NETLOC: &str = "{primary_netloc}";
const CACHE_LIMIT: usize = 4096;

#[derive(Debug)]
enum Compiled {
    /// No placeholders: compiled once (`None` if invalid).
    Static(Option<Regex>),
    /// Has placeholders: compiled per expansion, via the cache.
    Parameterized,
}

#[derive(Debug)]
struct Pattern {
    source: String,
    compiled: Compiled,
}

#[derive(Debug, Default)]
pub struct Ignoracle {
    patterns: Vec<Pattern>,
    cache: Mutex<HashMap<String, Option<Arc<Regex>>>>,
}

fn report_invalid(pattern: &str, err: &fancy_regex::Error) {
    eprintln!("Pattern {pattern} is invalid (error: {err}).  Ignored.");
}

impl Ignoracle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the pattern list.
    pub fn set_patterns<I, S>(&mut self, strings: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.cache.lock().unwrap().clear();
        self.patterns = strings
            .into_iter()
            .map(|s| {
                let source = s.into();
                let compiled = if source.contains(PRIMARY_URL) || source.contains(PRIMARY_NETLOC) {
                    Compiled::Parameterized
                } else {
                    Compiled::Static(match pyregex::compile(&source) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            report_invalid(&source, &e);
                            None
                        }
                    })
                };
                Pattern { source, compiled }
            })
            .collect();
    }

    pub fn patterns(&self) -> impl Iterator<Item = &str> {
        self.patterns.iter().map(|p| p.source.as_str())
    }

    pub fn len(&self) -> usize {
        self.patterns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    fn expanded(&self, source: &str, pu: &str, ph: &str) -> Option<Arc<Regex>> {
        let expanded = source.replace(PRIMARY_URL, pu).replace(PRIMARY_NETLOC, ph);
        let mut cache = self.cache.lock().unwrap();
        if let Some(hit) = cache.get(&expanded) {
            return hit.clone();
        }
        let compiled = match pyregex::compile(&expanded) {
            Ok(r) => Some(Arc::new(r)),
            Err(e) => {
                report_invalid(source, &e);
                None
            }
        };
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(expanded, compiled.clone());
        compiled
    }

    /// Returns the first pattern that matches `url`, if any.
    pub fn ignores(
        &self,
        url: &str,
        primary_url: Option<&str>,
        primary_netloc: Option<&str>,
    ) -> Option<&str> {
        let pu = fancy_regex::escape(primary_url.unwrap_or(""));
        let ph = fancy_regex::escape(primary_netloc.unwrap_or(""));
        for p in &self.patterns {
            let matched = match &p.compiled {
                Compiled::Static(Some(r)) => r.is_match(url).unwrap_or(false),
                Compiled::Static(None) => false,
                Compiled::Parameterized => self
                    .expanded(&p.source, &pu, &ph)
                    .is_some_and(|r| r.is_match(url).unwrap_or(false)),
            };
            if matched {
                return Some(&p.source);
            }
        }
        None
    }
}

/// The network location of a URL as Python's `urlsplit(url).netloc`
/// computes it: everything between `//` and the next `/`, `?` or `#`.
pub fn netloc(url: &str) -> &str {
    let rest = match url.find(':') {
        Some(i)
            if i > 0
                && url[..i]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c)) =>
        {
            &url[i + 1..]
        }
        _ => url,
    };
    match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            &after[..end]
        }
        None => "",
    }
}

/// The `{primary_url}` and `{primary_netloc}` of a URL being fetched.
///
/// The primary URL is the item's own URL at level 0 and its `top_url`
/// otherwise.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrimaryParams {
    pub primary_url: Option<String>,
    pub primary_netloc: Option<String>,
}

pub fn parameterize_record_info(
    level: Option<i64>,
    url: Option<&str>,
    top_url: Option<&str>,
) -> PrimaryParams {
    let primary_url = if level == Some(0) { url } else { top_url };
    let primary_url = primary_url.filter(|u| !u.is_empty());
    PrimaryParams {
        primary_netloc: primary_url.map(|u| netloc(u).to_string()),
        primary_url: primary_url.map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1: &str = r"www\.example\.com/foo\.css\?";
    const P2: &str = r"bar/.+/baz";

    fn oracle(patterns: &[&str]) -> Ignoracle {
        let mut o = Ignoracle::new();
        o.set_patterns(patterns.iter().copied());
        o
    }

    #[test]
    fn returns_responsible_pattern() {
        let o = oracle(&[P1, P2]);
        assert_eq!(
            o.ignores("http://www.example.com/foo.css?body=1", None, None),
            Some(P1)
        );
        assert_eq!(
            o.ignores("http://www.example.com/bar/abc/def/baz", None, None),
            Some(P2)
        );
    }

    #[test]
    fn skips_invalid_patterns() {
        let o = oracle(&["???", P2]);
        assert_eq!(
            o.ignores("http://www.example.com/bar/abc/def/baz", None, None),
            Some(P2)
        );
    }

    #[test]
    fn supports_netloc_parameterization() {
        let p = r"{primary_netloc}/foo\.css\?";
        let o = oracle(&[p]);
        assert_eq!(
            o.ignores(
                "http://www.example.com/foo.css?body=1",
                None,
                Some("www.example.com")
            ),
            Some(p)
        );
    }

    #[test]
    fn permits_empty_brace_pairs() {
        let p = r"{primary_netloc}{}/foo\.css\?{}";
        let o = oracle(&[p]);
        assert_eq!(
            o.ignores(
                "http://www.example.com{}/foo.css?{}body=1",
                None,
                Some("www.example.com")
            ),
            Some(p)
        );
    }

    #[test]
    fn permits_empty_brace_pairs_and_regex_repetitions() {
        let p = r"{primary_netloc}{1}/foo\.css\?{}";
        let o = oracle(&[p]);
        assert_eq!(
            o.ignores(
                "http://www.example.com/foo.css?{}body=1",
                None,
                Some("www.example.com")
            ),
            Some(p)
        );
    }

    #[test]
    fn parameterization_skips_regex_ranges() {
        let p = r"/(.*)/(\1/){3,}";
        let o = oracle(&[p]);
        assert_eq!(
            o.ignores("http://www.example.com/foo/foo/foo/foo/foo", None, None),
            Some(p)
        );
    }

    #[test]
    fn pattern_with_unknown_parameter_does_not_match() {
        let wrong = r"/(.*)/(\1/){boom}";
        let right = r"/(.*)/(\1/){3,}";
        let o = oracle(&[wrong, right]);
        assert_eq!(
            o.ignores("http://www.example.com/foo/foo/foo/foo/foo", None, None),
            Some(right)
        );
    }

    #[test]
    fn supports_url_parameterization() {
        let p = r"{primary_url}foo\.css\?";
        let o = oracle(&[p]);
        assert_eq!(
            o.ignores(
                "http://www.example.com/foo.css?body=1",
                Some("http://www.example.com/"),
                None
            ),
            Some(p)
        );
    }

    #[test]
    fn escapes_url() {
        let p = r"{primary_url}foo\.css\?";
        let o = oracle(&[p]);
        assert_eq!(
            o.ignores(
                "http://www.example.com/bar.css??/foo.css?body=1",
                Some("http://www.example.com/bar.css??/"),
                None
            ),
            Some(p)
        );
    }

    #[test]
    fn missing_primary_url_expands_to_empty_string() {
        let p = r"{primary_url}foo\.css\?";
        let o = oracle(&[p]);
        assert_eq!(
            o.ignores("http://www.example.com/foo.css?body=1", None, None),
            Some(p)
        );
    }

    #[test]
    fn no_match() {
        let o = oracle(&[P1, P2]);
        assert_eq!(
            o.ignores("http://www.example.com/media/qux.jpg", None, None),
            None
        );
    }

    #[test]
    fn record_info_uses_top_url() {
        let r = parameterize_record_info(None, None, Some("http://www.example.com/"));
        assert_eq!(r.primary_url.as_deref(), Some("http://www.example.com/"));
        assert_eq!(r.primary_netloc.as_deref(), Some("www.example.com"));
    }

    #[test]
    fn record_info_uses_url_at_level_zero() {
        let r = parameterize_record_info(Some(0), Some("http://www.example.com/"), None);
        assert_eq!(r.primary_url.as_deref(), Some("http://www.example.com/"));
        assert_eq!(r.primary_netloc.as_deref(), Some("www.example.com"));
    }

    #[test]
    fn record_info_without_primary_url() {
        assert_eq!(
            parameterize_record_info(None, None, None),
            PrimaryParams::default()
        );
    }

    #[test]
    fn netloc_includes_auth_and_port() {
        let r =
            parameterize_record_info(Some(0), Some("http://foo:bar@www.example.com:8080/"), None);
        assert_eq!(
            r.primary_netloc.as_deref(),
            Some("foo:bar@www.example.com:8080")
        );
    }
}
