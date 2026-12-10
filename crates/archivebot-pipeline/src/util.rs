//! Helpers for finding programs and naming things.

use std::process::Command;

/// Returns the first of `paths` that runs successfully with `version_arg`
/// and, if `version` is given, mentions it in its output.
pub fn find_executable(
    name: &str,
    version: Option<&str>,
    paths: &[&str],
    version_arg: &str,
) -> Option<String> {
    for path in paths {
        println!("Looking for {name} in {path}");
        match Command::new(path).arg(version_arg).output() {
            Ok(out) => {
                if !out.status.success() {
                    println!("{path}: Returned code {}", out.status.code().unwrap_or(-1));
                    continue;
                }
                if let Some(v) = version {
                    let mut all = out.stdout.clone();
                    all.extend_from_slice(&out.stderr);
                    if !String::from_utf8_lossy(&all).contains(v) {
                        println!("{path}: Incorrect {name} version (want {v}).");
                        continue;
                    }
                }
                println!("Found usable {name} in {path}");
                return Some(path.to_string());
            }
            Err(e) => println!("{path}: {e}"),
        }
    }
    None
}

/// A unique item id: the UNIX time followed by 16 random hex digits.
pub fn unique_id() -> String {
    let r: u64 = rand::random();
    format!("{}{r:016x}", archivebot::unix_time() as i64)
}

/// The pipeline id: `pipeline:` and the MD5 of `hostname:fqdn:pid`.
pub fn pipeline_id(hostname: &str, fqdn: &str, pid: u32) -> String {
    use md5::{Digest, Md5};
    format!(
        "pipeline:{}",
        hex::encode(Md5::digest(format!("{hostname}:{fqdn}:{pid}").as_bytes()))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_ids_match_python() {
        // hashlib.md5(b"host:host.example.com:1234").hexdigest()
        assert_eq!(
            pipeline_id("host", "host.example.com", 1234),
            "pipeline:ff1f642b153e8aa03a1322b68509288f"
        );
    }

    #[test]
    fn unique_ids_look_like_seesaws() {
        let id = unique_id();
        assert_eq!(id.len(), 10 + 16);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
