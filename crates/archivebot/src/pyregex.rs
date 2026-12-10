//! Translation of Python `re` syntax into `fancy-regex` syntax.
//!
//! Ignore patterns were written for Python's `re` module, and the existing
//! sets rely on backreferences and lookahead, so they are compiled with
//! `fancy-regex`.  A few constructs mean different things in the two
//! dialects; this module rewrites them so patterns keep their Python meaning:
//!
//! * A `{` that does not start a valid quantifier is a literal in Python but
//!   an error in Rust, so it is escaped.  `{,n}` becomes `{0,n}`.
//! * `\Z` (end of string) becomes `\z`.
//! * `(?P=name)` becomes `\k<name>`; `(?#...)` comments are dropped.
//! * `\<`, `\>` and escaped non-ASCII characters are literals in Python.
//! * Inside character classes `[` is a literal and `&&`/`~~` are not set
//!   operators.
//! * Octal escapes (`\0`, `\012`) become hex escapes.
//! * Unknown letter escapes such as `\m` are the letter itself, as they were
//!   in Python 3.4, which the original pipelines ran.

/// Letters that form escapes in Python's `re`.
const PYTHON_LETTER_ESCAPES: &str = "abfnrtvxuUNdDsSwWAZB";

/// Returns the length of a valid quantifier starting at `chars[i] == '{'`,
/// along with its Rust spelling.
fn quantifier_at(chars: &[char], i: usize) -> Option<(usize, String)> {
    let mut j = i + 1;
    let start_min = j;
    while j < chars.len() && chars[j].is_ascii_digit() {
        j += 1;
    }
    let min: String = chars[start_min..j].iter().collect();
    let mut max = None;
    if j < chars.len() && chars[j] == ',' {
        j += 1;
        let start_max = j;
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
        }
        max = Some(chars[start_max..j].iter().collect::<String>());
    }
    if j >= chars.len() || chars[j] != '}' {
        return None;
    }
    let spelled = match (&min[..], max.as_deref()) {
        ("", None) => return None,     // "{}" is a literal
        ("", Some("")) => return None, // "{,}" is a literal
        ("", Some(m)) => format!("{{0,{m}}}"),
        (n, None) => format!("{{{n}}}"),
        (n, Some(m)) => format!("{{{n},{m}}}"),
    };
    Some((j - i + 1, spelled))
}

/// Rewrites a Python regular expression into an equivalent `fancy-regex`
/// pattern.  Patterns that are invalid in Python stay invalid.
pub fn translate(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut i = 0;
    let mut in_class = false;
    let mut class_start = 0;

    while i < chars.len() {
        let c = chars[i];

        if c == '\\' {
            let Some(&n) = chars.get(i + 1) else {
                out.push('\\'); // trailing backslash: leave it invalid
                break;
            };
            i += 2;
            match n {
                'Z' if !in_class => out.push_str(r"\z"),
                '<' | '>' => out.push(n),
                '0'..='7'
                    if n == '0'
                        || in_class
                        || (chars.get(i).is_some_and(|c| ('0'..='7').contains(c))
                            && chars.get(i + 1).is_some_and(|c| ('0'..='7').contains(c))) =>
                {
                    // Octal escape: up to three digits.
                    let mut digits = String::from(n);
                    while digits.len() < 3 && i < chars.len() && ('0'..='7').contains(&chars[i]) {
                        digits.push(chars[i]);
                        i += 1;
                    }
                    let v = u32::from_str_radix(&digits, 8).unwrap_or(0);
                    out.push_str(&format!(r"\x{{{v:x}}}"));
                }
                n if !n.is_ascii() => out.push(n),
                // Inside a class, \b is a backspace.
                'b' if in_class => out.push_str(r"\x08"),
                // Python 3.4 (which ArchiveBot's pipelines ran) read unknown
                // letter escapes as the letter itself; shipped ignore sets
                // depend on that (e.g. `.*\meetup\.com`).
                n if n.is_ascii_alphabetic() && !PYTHON_LETTER_ESCAPES.contains(n) => out.push(n),
                n => {
                    out.push('\\');
                    out.push(n);
                }
            }
            continue;
        }

        if in_class {
            match c {
                ']' if i > class_start => {
                    in_class = false;
                    out.push(']');
                }
                '[' => out.push_str(r"\["),
                '&' | '~' if chars.get(i + 1) == Some(&c) => {
                    out.push('\\');
                    out.push(c);
                }
                _ => out.push(c),
            }
            i += 1;
            continue;
        }

        match c {
            '[' => {
                in_class = true;
                out.push('[');
                i += 1;
                if chars.get(i) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                // A leading ']' is a literal.
                class_start = i + usize::from(chars.get(i) == Some(&']'));
                if chars.get(i) == Some(&']') {
                    out.push_str(r"\]");
                    i += 1;
                }
            }
            '{' => match quantifier_at(&chars, i) {
                Some((len, spelled)) => {
                    out.push_str(&spelled);
                    i += len;
                    // Lazy/possessive suffixes pass through on the next turn.
                }
                None => {
                    out.push_str(r"\{");
                    i += 1;
                }
            },
            '}' => {
                out.push_str(r"\}");
                i += 1;
            }
            '(' if chars.get(i + 1) == Some(&'?') => {
                let rest: String = chars[i..].iter().collect();
                if rest.starts_with("(?#") {
                    // Comment group: drop through the closing parenthesis.
                    match chars[i..].iter().position(|&c| c == ')') {
                        Some(p) => i += p + 1,
                        None => {
                            out.push_str(&rest);
                            break;
                        }
                    }
                } else if let Some(after) = rest.strip_prefix("(?P=") {
                    match after.find(')') {
                        Some(end) => {
                            out.push_str(&format!(r"\k<{}>", &after[..end]));
                            i += 4 + after[..end].chars().count() + 1;
                        }
                        None => {
                            out.push_str(&rest);
                            break;
                        }
                    }
                } else {
                    out.push('(');
                    i += 1;
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }

    out
}

/// Compiles a Python-syntax pattern.
#[allow(clippy::result_large_err)]
pub fn compile(pattern: &str) -> Result<fancy_regex::Regex, fancy_regex::Error> {
    fancy_regex::Regex::new(&translate(pattern))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, haystack: &str) -> bool {
        compile(pattern).unwrap().is_match(haystack).unwrap()
    }

    #[test]
    fn braces_that_are_not_quantifiers_are_literals() {
        assert_eq!(translate("a{}b"), r"a\{\}b");
        assert!(matches("x{}y", "x{}y"));
        assert!(matches("a{boom}", "a{boom}"));
        assert!(matches("a{,}", "a{,}"));
    }

    #[test]
    fn quantifiers_survive() {
        assert_eq!(translate("a{3}b{2,}c{1,4}"), "a{3}b{2,}c{1,4}");
        assert_eq!(translate("a{,2}"), "a{0,2}");
        assert!(matches("^a{,2}$", "aa"));
        assert!(!matches("^a{,2}$", "aaa"));
    }

    #[test]
    fn backrefs_and_lookahead() {
        assert!(matches(
            r"/(.*)/(\1/){3,}",
            "http://www.example.com/foo/foo/foo/foo/foo"
        ));
        assert!(matches(r"lang=(?!czech|english)", "?lang=german"));
        assert!(!matches(r"lang=(?!czech|english)", "?lang=english"));
        assert!(matches(r"(?P<x>ab)-(?P=x)", "ab-ab"));
    }

    #[test]
    fn python_escapes() {
        assert!(matches(r"foo\Z", "a foo"));
        assert!(matches(r"\<b\>", "<b>"));
        assert!(matches(r"\0", "\0"));
        assert!(matches(r"\101", "A"));
        assert!(matches(
            r"^https?://.*\meetup\.com/",
            "http://www.meetup.com/"
        ));
        assert!(matches(r"[\b]", "\x08"));
        assert!(matches(r"(a)\1", "aa"));
        assert!(matches(r"caf\é", "café"));
        assert!(matches(r#"/\\+["']"#, r#"/\""#));
    }

    #[test]
    fn character_classes() {
        assert!(matches(r"[[]", "["));
        assert!(matches(r"[]a]", "]"));
        assert!(matches(r"[^]a]", "b"));
        assert!(matches(r"[{}]", "{"));
        assert!(matches(r"[a&&b]", "&"));
    }

    #[test]
    fn comments_are_dropped() {
        assert!(matches(r"a(?#comment)b", "ab"));
    }

    #[test]
    fn invalid_patterns_stay_invalid() {
        assert!(compile("???").is_err());
        assert!(compile("(unclosed").is_err());
    }

    #[test]
    fn all_shipped_ignore_sets_compile() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../db/ignore_patterns");
        let mut count = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let doc: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            for p in doc["patterns"].as_array().unwrap() {
                let p = p
                    .as_str()
                    .unwrap()
                    .replace("{primary_url}", "")
                    .replace("{primary_netloc}", "");
                compile(&p).unwrap_or_else(|e| panic!("{}: {p}: {e}", path.display()));
                count += 1;
            }
        }
        assert!(count > 100);
    }
}
