//! End-to-end test tools: a crawlable test website and a runner that
//! drives a whole ArchiveBot installation over IRC.

/// A page of the test site: links to the next page at several depths.
pub fn page(sec: &str, id: u64) -> String {
    let n = id + 1;
    format!(
        r#"<!doctype html>
<html>
<head><title>What</title></head>
<body>
  <a href="/{sec}/{n}.html">{n}</a>
  <a href="/{sec}/0/{n}.html">{n}</a>
  <a href="/{sec}/1/{n}.html">{n}</a>
  <a href="/{sec}/2/{n}.html">{n}</a>
  <a href="/{sec}/3/{n}.html">{n}</a>
  <a href="/{sec}/4/{n}.html">{n}</a>
</body>
</html>"#
    )
}

/// Routes a request path: `Some(body)` for a page, `None` for 404.
pub fn route(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let is_sec = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    };
    let html_id = |s: &str| s.strip_suffix(".html").and_then(|n| n.parse::<u64>().ok());
    match parts.as_slice() {
        [sec, ""] if is_sec(sec) => Some(page(sec, 0)),
        [sec, file] if is_sec(sec) => html_id(file).filter(|&i| i < 500).map(|i| page(sec, i)),
        [sec, d, file] if is_sec(sec) && d.chars().all(|c| c.is_ascii_digit()) => {
            html_id(file).filter(|&i| i < 1000).map(|i| page(sec, i))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_like_the_sinatra_server() {
        assert!(
            route("/abc/")
                .unwrap()
                .contains(r#"<a href="/abc/1.html">1</a>"#)
        );
        assert!(route("/abc/499.html").is_some());
        assert!(route("/abc/500.html").is_none());
        assert!(
            route("/abc/3/999.html")
                .unwrap()
                .contains("/abc/4/1000.html")
        );
        assert!(route("/abc/3/1000.html").is_none());
        assert!(route("/ABC/").is_none());
    }
}
