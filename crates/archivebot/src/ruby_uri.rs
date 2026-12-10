//! A URI parser that reproduces Ruby's `URI.parse`, `URI#to_s` and
//! `URI#normalize`.
//!
//! Job idents are a UUIDv5 hash of `URI.parse(url).normalize.to_s` as Ruby
//! computes it, so the exact behaviour matters: an ident that drifts by one
//! character would orphan every job and history record that already exists.
//! WHATWG-style parsers (such as the `url` crate) normalize far more
//! aggressively, so this module implements the RFC 3986 rules Ruby follows,
//! including its quirks (the scheme is lowercased on parse but the host only
//! on normalize; FTP URIs with an empty path normalize to `/%2F`).

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid URI: {0}")]
pub struct InvalidUri(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RubyUri {
    pub scheme: Option<String>,
    pub userinfo: Option<String>,
    pub host: Option<String>,
    pub port: Option<u64>,
    /// The path as stored by Ruby.  For FTP URIs this always begins with `/`.
    pub path: String,
    pub opaque: Option<String>,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

fn is_unreserved_or_delim(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=".contains(&c)
}

fn invalid(s: &str) -> InvalidUri {
    InvalidUri(s.to_string())
}

pub fn default_port(scheme: Option<&str>) -> Option<u64> {
    match scheme? {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        "ldap" => Some(389),
        "ldaps" => Some(636),
        _ => None,
    }
}

impl RubyUri {
    /// Equivalent of Ruby's `URI.parse`.
    pub fn parse(input: &str) -> Result<Self, InvalidUri> {
        let bytes = input.as_bytes();

        // Character-level validation: only RFC 3986 characters, and every %
        // must start a valid percent-encoding.
        let mut i = 0;
        while i < bytes.len() {
            let c = bytes[i];
            if c == b'%' {
                let ok = bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                    && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
                if !ok {
                    return Err(invalid(input));
                }
                i += 3;
                continue;
            }
            if !is_unreserved_or_delim(c) {
                return Err(invalid(input));
            }
            i += 1;
        }

        let mut rest = input;

        // scheme
        let mut scheme = None;
        if let Some(colon) = rest.find(':') {
            let candidate = &rest[..colon];
            let valid = candidate
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                && candidate
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c));
            if valid {
                scheme = Some(candidate.to_ascii_lowercase());
                rest = &rest[colon + 1..];
            }
        }

        // fragment
        let mut fragment = None;
        if let Some(hash) = rest.find('#') {
            let frag = &rest[hash + 1..];
            if frag.contains('#') || frag.contains('[') || frag.contains(']') {
                return Err(invalid(input));
            }
            fragment = Some(frag.to_string());
            rest = &rest[..hash];
        }

        // query
        let mut query = None;
        if let Some(q) = rest.find('?') {
            let qs = &rest[q + 1..];
            if qs.contains('[') || qs.contains(']') {
                return Err(invalid(input));
            }
            query = Some(qs.to_string());
            rest = &rest[..q];
        }

        let mut uri = RubyUri {
            scheme,
            userinfo: None,
            host: None,
            port: None,
            path: String::new(),
            opaque: None,
            query,
            fragment,
        };

        if let Some(after) = rest.strip_prefix("//") {
            let (authority, path) = match after.find('/') {
                Some(slash) => (&after[..slash], &after[slash..]),
                None => (after, ""),
            };
            let mut hostport = authority;
            if let Some(at) = authority.rfind('@') {
                let ui = &authority[..at];
                if ui.contains('@') || ui.contains('[') || ui.contains(']') {
                    return Err(invalid(input));
                }
                uri.userinfo = Some(ui.to_string());
                hostport = &authority[at + 1..];
            }
            let (host, port) = if hostport.starts_with('[') {
                let close = hostport.find(']').ok_or_else(|| invalid(input))?;
                let host = &hostport[..=close];
                let after_host = &hostport[close + 1..];
                let port = match after_host {
                    "" => None,
                    p => Some(p.strip_prefix(':').ok_or_else(|| invalid(input))?),
                };
                (host, port)
            } else {
                match hostport.find(':') {
                    Some(colon) => (&hostport[..colon], Some(&hostport[colon + 1..])),
                    None => (hostport, None),
                }
            };
            // Brackets may only delimit an IP literal.
            let brackets_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
                Some(inner) => !inner.contains(['[', ']']),
                None => !host.contains(['[', ']']),
            };
            if !brackets_ok {
                return Err(invalid(input));
            }
            uri.host = Some(host.to_string());
            if let Some(port) = port {
                if !port.bytes().all(|c| c.is_ascii_digit()) {
                    return Err(invalid(input));
                }
                if !port.is_empty() {
                    uri.port = Some(port.parse().unwrap_or(u64::MAX));
                }
            }
            if path.contains('[') || path.contains(']') {
                return Err(invalid(input));
            }
            uri.path = path.to_string();
        } else {
            if rest.contains('[') || rest.contains(']') {
                return Err(invalid(input));
            }
            if uri.scheme.is_some() && !rest.is_empty() && !rest.starts_with('/') {
                uri.opaque = Some(rest.to_string());
            } else {
                uri.path = rest.to_string();
            }
        }

        // Ruby fills in the scheme's default port when none is given; #to_s
        // omits it again, so leaving it unset is equivalent.

        if uri.is_ftp() && uri.opaque.is_none() && uri.host.is_some() && !uri.path.starts_with('/')
        {
            uri.path = format!("/{}", uri.path);
        }

        Ok(uri)
    }

    fn is_ftp(&self) -> bool {
        self.scheme.as_deref() == Some("ftp")
    }

    /// Equivalent of Ruby's `URI#normalize`.
    pub fn normalize(&self) -> RubyUri {
        let mut n = self.clone();
        if n.opaque.is_none() {
            if n.is_ftp() {
                // URI::FTP#path hides the leading slash; an empty path is set
                // to "/", which FTP stores escaped.
                if n.path == "/" || n.path.is_empty() {
                    n.path = "/%2F".to_string();
                }
            } else if n.path.is_empty() {
                n.path = "/".to_string();
            }
        }
        if let Some(h) = &n.host {
            n.host = Some(h.to_ascii_lowercase());
        }
        n
    }

    /// The host as Ruby's `URI#host` returns it.
    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// Path components as seen by Ruby's `uri.path.split('/')`.
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl std::fmt::Display for RubyUri {
    /// Equivalent of Ruby's `URI#to_s`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(s) = &self.scheme {
            write!(f, "{s}:")?;
        }
        if let Some(o) = &self.opaque {
            f.write_str(o)?;
        } else {
            if self.host.is_some() {
                f.write_str("//")?;
            }
            if let Some(ui) = &self.userinfo {
                write!(f, "{ui}@")?;
            }
            if let Some(h) = &self.host {
                f.write_str(h)?;
            }
            if let Some(p) = self.port {
                if Some(p) != default_port(self.scheme.as_deref()) {
                    write!(f, ":{p}")?;
                }
            }
            f.write_str(&self.path)?;
            if let Some(q) = &self.query {
                write!(f, "?{q}")?;
            }
        }
        if let Some(fr) = &self.fragment {
            write!(f, "#{fr}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (input, scheme, host, to_s, normalize.to_s) as produced by Ruby 3.3.
    type Vector = (
        &'static str,
        Option<&'static str>,
        Option<&'static str>,
        &'static str,
        &'static str,
    );
    const VECTORS: &[Vector] = &[
        (
            "http://www.example.com",
            Some("http"),
            Some("www.example.com"),
            "http://www.example.com",
            "http://www.example.com/",
        ),
        (
            "HTTP://WWW.Example.COM:80",
            Some("http"),
            Some("WWW.Example.COM"),
            "http://WWW.Example.COM",
            "http://www.example.com/",
        ),
        (
            "https://x.com:443/a?b#c",
            Some("https"),
            Some("x.com"),
            "https://x.com/a?b#c",
            "https://x.com/a?b#c",
        ),
        (
            "http://x.com:8080",
            Some("http"),
            Some("x.com"),
            "http://x.com:8080",
            "http://x.com:8080/",
        ),
        (
            "ftp://ftp.x.org",
            Some("ftp"),
            Some("ftp.x.org"),
            "ftp://ftp.x.org/",
            "ftp://ftp.x.org/%2F",
        ),
        (
            "ftp://ftp.x.org/pub/",
            Some("ftp"),
            Some("ftp.x.org"),
            "ftp://ftp.x.org/pub/",
            "ftp://ftp.x.org/pub/",
        ),
        (
            "http://u:p@x.com/%7Efoo",
            Some("http"),
            Some("x.com"),
            "http://u:p@x.com/%7Efoo",
            "http://u:p@x.com/%7Efoo",
        ),
        (
            "http://[::1]:80/",
            Some("http"),
            Some("[::1]"),
            "http://[::1]/",
            "http://[::1]/",
        ),
        ("foo", None, None, "foo", "foo"),
        ("http:foo", Some("http"), None, "http:foo", "http:foo"),
        (
            "http://x.com:/p",
            Some("http"),
            Some("x.com"),
            "http://x.com/p",
            "http://x.com/p",
        ),
        ("http://", Some("http"), Some(""), "http://", "http:///"),
        (
            "http://x.com:0080/",
            Some("http"),
            Some("x.com"),
            "http://x.com/",
            "http://x.com/",
        ),
        (
            "http://x.com?q",
            Some("http"),
            Some("x.com"),
            "http://x.com?q",
            "http://x.com/?q",
        ),
        (
            "http://Ex.com/../a/./b",
            Some("http"),
            Some("Ex.com"),
            "http://Ex.com/../a/./b",
            "http://ex.com/../a/./b",
        ),
    ];

    const INVALID: &[&str] = &[
        "http://x.com/a b",
        "http://x.com/a|b",
        "http://x.com/\u{e9}",
        "http://x.com/a^b",
        "http://x.com/a{b}",
        "http://x.com/a%zz",
        "http://x.com/#a#b",
        "http://x.com/a[b]",
    ];

    #[test]
    fn matches_ruby_vectors() {
        for &(input, scheme, host, to_s, normalized) in VECTORS {
            let uri = RubyUri::parse(input).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(uri.scheme.as_deref(), scheme, "scheme of {input}");
            assert_eq!(uri.host.as_deref(), host, "host of {input}");
            assert_eq!(uri.to_string(), to_s, "to_s of {input}");
            assert_eq!(
                uri.normalize().to_string(),
                normalized,
                "normalize of {input}"
            );
        }
    }

    #[test]
    fn rejects_what_ruby_rejects() {
        for input in INVALID {
            assert!(RubyUri::parse(input).is_err(), "{input} should be invalid");
        }
    }
}
