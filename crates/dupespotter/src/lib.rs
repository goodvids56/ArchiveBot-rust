//! Duplicate page detection.
//!
//! Many sites serve the same page under endless URL variations (calendars,
//! session IDs, sort orders).  [`process_body`] strips the content that
//! usually differs between such copies (the page's own URL, timestamps,
//! tokens, share buttons, comments) so that an MD5 of the result identifies
//! duplicates.  The crawler skips link extraction from a page whose processed
//! digest it has seen before; see [`DupesDb`].

mod dupes;

pub use dupes::{DupesDb, DupesInMemory, DupesOnDisk};

use std::borrow::Cow;
use std::sync::LazyLock;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use regex::bytes::{Regex, RegexBuilder};

fn re(pattern: &str) -> Regex {
    RegexBuilder::new(pattern)
        .unicode(false)
        .size_limit(256 << 20)
        .dfa_size_limit(64 << 20)
        .build()
        .unwrap_or_else(|e| panic!("bad dupespotter pattern {pattern}: {e}"))
}

fn re_dotall(pattern: &str) -> Regex {
    RegexBuilder::new(pattern)
        .unicode(false)
        .dot_matches_new_line(true)
        .size_limit(256 << 20)
        .dfa_size_limit(64 << 20)
        .build()
        .unwrap_or_else(|e| panic!("bad dupespotter pattern {pattern}: {e}"))
}

macro_rules! regex {
    ($pat:expr) => {{
        static R: LazyLock<Regex> = LazyLock::new(|| re($pat));
        &*R
    }};
}

/// Characters Python's `quote` never escapes.
const PY_ALWAYS_SAFE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');

/// Python's `urllib.parse.quote_plus(s)` (nothing extra is safe).
pub fn quote_plus(s: &str) -> String {
    s.split(' ')
        .map(|part| utf8_percent_encode(part, PY_ALWAYS_SAFE).to_string())
        .collect::<Vec<_>>()
        .join("+")
}

/// Python's `urllib.parse.quote(s)` with the default safe character `/`.
pub fn quote(s: &str) -> String {
    const SAFE_SLASH: &AsciiSet = &PY_ALWAYS_SAFE.remove(b'/');
    utf8_percent_encode(s, SAFE_SLASH).to_string()
}

/// Python's `urllib.parse.unquote(s)`.
pub fn unquote(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

/// Lowercases the hex digits of percent escapes.
pub fn lower_escapes(url: &[u8]) -> Vec<u8> {
    if !url.contains(&b'%') {
        return url.to_vec();
    }
    regex!(r"(%[a-fA-F0-9]{2})")
        .replace_all(url, |c: &regex::bytes::Captures| c[1].to_ascii_lowercase())
        .into_owned()
}

fn replace(body: Vec<u8>, needle: &[u8], with: &[u8]) -> Vec<u8> {
    if needle.is_empty() {
        // Python's bytes.replace(b"", x) inserts x everywhere; only ever
        // called with x == b"" here, which leaves the body unchanged.
        return body;
    }
    let mut matches = memchr::memmem::find_iter(&body, needle).peekable();
    if matches.peek().is_none() {
        return body;
    }
    // find_iter reports non-overlapping matches, left to right, as
    // bytes.replace does.
    let mut out = Vec::with_capacity(body.len());
    let mut last = 0;
    for start in matches {
        out.extend_from_slice(&body[last..start]);
        out.extend_from_slice(with);
        last = start + needle.len();
    }
    out.extend_from_slice(&body[last..]);
    out
}

fn remove(body: Vec<u8>, needle: impl AsRef<[u8]>) -> Vec<u8> {
    replace(body, needle.as_ref(), b"")
}

fn sub(body: Vec<u8>, re: &Regex) -> Vec<u8> {
    match re.replace_all(&body, &b""[..]) {
        Cow::Borrowed(_) => body,
        Cow::Owned(v) => v,
    }
}

/// Removes every spelling of `path` that pages commonly embed.
pub fn kill_path(path: &str, body: Vec<u8>) -> Vec<u8> {
    let mut body = remove(body, path);
    body = remove(body, path.replace('/', r"\/"));
    body = remove(body, quote_plus(path));
    body = remove(body, lower_escapes(quote_plus(path).as_bytes()));
    let without_slashes = path.replace('/', "");
    if without_slashes.chars().count() >= 5 {
        body = remove(body, without_slashes);
    }
    // For Dokuwiki
    body = remove(body, path.replace('/', "_"));
    // For Drupal "jQuery.extend(Drupal.settings" line
    body = remove(body, format!("\"{}\"", path.replace('/', "\\u002F")));
    if path.contains('%') {
        let unquoted = unquote(path);
        if unquoted.chars().count() >= 4 {
            body = remove(body, quote_plus(&unquoted));
            body = remove(body, lower_escapes(quote_plus(&unquoted).as_bytes()));
        }
    }
    body
}

/// The path and query of a URL, split the way Python's `urlsplit` does.
pub fn split_path_query(url: &str) -> (&str, &str) {
    let mut rest = url;
    if let Some(i) = rest.find(':')
        && i > 0
        && rest.as_bytes()[0].is_ascii_alphabetic()
        && rest[..i]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c))
    {
        rest = &rest[i + 1..];
    }
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        rest = &after[end..];
    }
    let rest = rest.split('#').next().unwrap_or("");
    match rest.split_once('?') {
        Some((p, q)) => (p, q),
        None => (rest, ""),
    }
}

static HTML_COMMENT: LazyLock<Regex> = LazyLock::new(|| re_dotall(r"<!--.{1,4000}?-->"));

/// Returns a post-processed page body that excludes irrelevant content that
/// would prevent duplicate pages from being detected as duplicates.
pub fn process_body(body: &[u8], url: &str) -> Vec<u8> {
    let drupal = memchr::memmem::find(body, b"Drupal").is_some();
    let mut body = body.to_vec();

    let (raw_path, query) = split_path_query(url);
    // Needed for www.tragnarion.com
    let path = raw_path.trim_end_matches('/');
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.chars().count() >= 5 {
        body = kill_path(path, body);
    }

    // Drupal websites sometimes embed the current URL excluding the first
    // and/or second path component
    let shorter_path = path.split('/').skip(2).collect::<Vec<_>>().join("/");
    if shorter_path.chars().count() >= 50 {
        body = kill_path(&shorter_path, body);
    }

    if query.chars().count() >= 3 {
        body = remove(body, format!("?{query}"));
        body = remove(body, quote(&format!("?{query}")));
    }

    // Strip HTML comments, which sometimes include timestamps or page
    // generation stats (at most 1000 of them, as before).
    {
        let mut out = Vec::with_capacity(body.len());
        let mut last = 0;
        for m in HTML_COMMENT.find_iter(&body).take(1000) {
            out.extend_from_slice(&body[last..m.start()]);
            last = m.end();
        }
        out.extend_from_slice(&body[last..]);
        body = out;
    }

    // Drupal generates a "theme_token":"..." inside a JSON blob
    // CloudFlare has a petok:"-1413059798-86400"
    body = sub(
        body,
        regex!(r#"(petok|_token|applicationTime)"?:("[-_A-Za-z0-9\.]+"|[0-9\.]+)"#),
    );

    // Handle any 10-256 characters of hex or decimal
    // Minimum of 10 to handle UNIX timestamps
    body = sub(body, regex!(r"[A-Fa-f0-9\.]{10,256}"));

    // Spotted on http://mtnldelhi.in/:
    // id="tabber_container_0_991">
    // id="tab_1-1_340">
    // <a name="tab_1-1_340">
    body = sub(body, regex!(r#"\b(id|name|class)="[^"]{0,100}[-_]\d+""#));

    // Randomized anti-spam mailto: lines
    body = sub(
        body,
        regex!(r#"<a href="mailto:[^"@]{1,100}@[^"]{2,100}">(&#[0-9a-fA-Fx]{2,4};){3,100}</a>"#),
    );

    // Kill twitter and facebook share buttons, no matter what kind of
    // URL they stuffed in there.
    body = sub(body, regex!(r#"<div class="fb-like" data-href=".*?</div>"#));
    body = sub(
        body,
        regex!(
            r#"<a href="https?://twitter.com/share[^"]{0,4096}" class="twitter-share-button.*?</a>"#
        ),
    );

    // Drupal puts the current URL here, and the casing doesn't always match
    body = sub(
        body,
        regex!(
            r#"<(link rel="(canonical|shortlink|alternate)".{1,1000}?href=|meta property="og:url" content=)"[^"]+" />"#
        ),
    );

    // Spotted on eff.org drupal
    body = sub(
        body,
        regex!(r#"<link href="[^"]+" rel="alternate" hreflang="[^"]+" />"#),
    );

    // Spotted on http://www.museodelvideojuego.com/ - handles
    // <input type="hidden" name="form_build_id" value="form-ddmhsyCMnpZsHKCQN-l6R1j9EwMT3lHKDI4xXcyFcBA" />
    // Spotted on http://2045.com/
    // <input type="hidden" name="file_uploadToken" value="\d+"
    body = sub(body, regex!(r#"<input type="hidden"[^>]{1,16384}?>"#));

    // Spotted on http://www.communauteanimalcrossing.fr/
    body = sub(
        body,
        regex!(
            r#"<param name="flashvars" value="servannee=\d{4}&amp;servmois=\d{1,2}&amp;servjour=\d{1,2}&amp;servheure=\d{1,2}&amp;servminute=\d{1,2}&amp;servseconde=\d{1,2}" />"#
        ),
    );

    // vbulletin
    body = sub(body, regex!(r"\(\d+ Viewing\)"));
    body = sub(
        body,
        regex!(r"Currently Active Users</a>: \d+ \(\d+ members and \d+ guests\)"),
    );

    // v= on http://vstreamers.com/v/images/css/p/videos
    // cb= on megahits.sapo.pt
    // pos= on www.smartcast.com.mx
    body = sub(body, regex!(r"[&\?]((v|cb)=\d+|pos=[A-Za-z0-9=]+)"));

    // spotted on espn.go.com and others
    body = sub(body, regex!(r#"(splinks-|var hash = .|":"?)-?\d+"#));

    // Kill newrelic inline script
    body = sub(
        body,
        regex!(r"window\.NREUM\|\|\(NREUM=\{\}\);NREUM\.info=\{.{1,3000}?\}"),
    );

    if drupal {
        // Kill entire Drupal settings line
        body = sub(
            body,
            regex!(r"jQuery\.extend\(Drupal.settings, ?\{.{1,40000}?\}\);"),
        );

        // Drupal generates this class id
        body = sub(body, regex!(r"\bview-dom-id-[0-9a-f]+\b"));

        // Drupal sites have randomized sidebar content with these IDs
        body = sub(
            body,
            regex!(r#"<div class="views-field views-field-[-a-z]+">.*"#),
        );

        // nsslabs.com has this
        body = sub(
            body,
            regex!(r#"<div class="breadcrumb">.{1,4000}?    </div>"#),
        );

        // sbs.com.au has generated /css_ filenames
        body = sub(body, regex!(r"/css_[-_A-Za-z0-9]{10,100}\.css"));

        // stopbadware.org has some differing autogenerated <style>
        body = sub(
            body,
            regex!(r#"<style type="text/css" media="all">@import url\(.{1,4096}?\);</style>"#),
        );
    }

    // Drupal generates <body class="..."> items based on the URL
    // Generated class="" also spotted on non-Drupal www.minutouno.com
    // Duplicate class="" on stopbadware.org
    body = sub(
        body,
        regex!(
            r#"<(body|div)( id="[^"]+")? class="[^"]+"( class="[^"]+")?( data-src="[^"]{1,2000}")?"#
        ),
    );

    body
}

/// MD5 of a page body, processed with [`process_body`] if it is HTML.
pub fn digest(body: &[u8], url: &str, is_html: bool) -> [u8; 16] {
    use md5::Digest;
    let processed;
    let data = if is_html {
        processed = process_body(body, url);
        &processed[..]
    } else {
        body
    };
    md5::Md5::digest(data).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_quoting() {
        assert_eq!(quote_plus("a b/c~d"), "a+b%2Fc~d");
        assert_eq!(quote("?q=a b/c"), "%3Fq%3Da%20b/c");
        assert_eq!(lower_escapes(b"a%2Fb%C3"), b"a%2fb%c3");
    }

    #[test]
    fn splits_like_urlsplit() {
        assert_eq!(split_path_query("http://x.com/a/b?c=d#e"), ("/a/b", "c=d"));
        assert_eq!(split_path_query("http://x.com"), ("", ""));
        assert_eq!(split_path_query("http://x.com?q"), ("", "q"));
    }

    #[test]
    fn removes_url_timestamps_and_comments() {
        let a = br#"<html><!-- generated in 0.12s --><p>Page /calendar/2014/01 at 1414141414</p>
<a href="/calendar/2014/01?v=123">self</a></html>"#;
        let b = br#"<html><!-- generated in 0.98s --><p>Page /calendar/2014/02 at 1414149999</p>
<a href="/calendar/2014/02?v=456">self</a></html>"#;
        assert_eq!(
            process_body(a, "http://example.com/calendar/2014/01"),
            process_body(b, "http://example.com/calendar/2014/02")
        );
        assert_ne!(
            process_body(a, "http://example.com/x"),
            process_body(b, "http://example.com/x")
        );
    }

    #[test]
    fn drupal_settings_are_removed() {
        let a =
            br#"Drupal <script>jQuery.extend(Drupal.settings, {"theme": "a", "n": 1});</script>"#;
        let b =
            br#"Drupal <script>jQuery.extend(Drupal.settings, {"theme": "b", "n": 2});</script>"#;
        assert_eq!(process_body(a, "http://x/"), process_body(b, "http://x/"));
    }

    #[test]
    fn non_html_is_hashed_raw() {
        assert_ne!(
            digest(b"1414141414", "http://x/", false),
            digest(b"1414149999", "http://x/", false)
        );
        assert_eq!(
            digest(b"1414141414", "http://x/", true),
            digest(b"1414149999", "http://x/", true)
        );
    }
}
