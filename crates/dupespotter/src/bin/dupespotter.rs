//! Compares two pages after duplicate-detection processing.
//!
//! `dupespotter URL` fetches and prints a page; `dupespotter URL1 URL2`
//! fetches both, processes them and prints a unified diff of the results.
//! Pages are cached in `./cache` keyed by the MD5 of the URL.

use std::io::Write;
use std::path::PathBuf;

use clap::Parser;
use md5::Digest;

const CACHE_DIR: &str = "cache";
const UA: &str = "Mozilla/5.0 (Windows NT 6.3; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/41.0.2272.76 Safari/537.36";

#[derive(Parser)]
#[command(about = "Show what dupespotter's processing does to one or two pages")]
struct Args {
    url1: String,
    url2: Option<String>,
}

fn md5_url(url: &str) -> String {
    hex::encode(md5::Md5::digest(url.as_bytes()))
}

fn cache_filename(url: &str) -> PathBuf {
    PathBuf::from(CACHE_DIR).join(md5_url(url))
}

fn get_body(url: &str) -> anyhow::Result<Vec<u8>> {
    let fname = cache_filename(url);
    if fname.exists() {
        return Ok(std::fs::read(fname)?);
    }
    // Like wget --content-on-error: keep the body whatever the status.
    let body = reqwest::blocking::Client::new()
        .get(url)
        .header("User-Agent", UA)
        .send()?
        .bytes()?
        .to_vec();
    std::fs::write(&fname, &body)?;
    let mut info = fname.into_os_string();
    info.push(".info.json");
    std::fs::write(info, serde_json::json!({ "url": url }).to_string())?;
    Ok(body)
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    std::fs::create_dir_all(CACHE_DIR)?;
    let mut out = std::io::stdout().lock();

    let Some(url2) = args.url2 else {
        out.write_all(&get_body(&args.url1)?)?;
        return Ok(());
    };
    let url1 = args.url1;
    let body1 = dupespotter::process_body(&get_body(&url1)?, &url1);
    let body2 = dupespotter::process_body(&get_body(&url2)?, &url2);
    writeln!(out, "{} == md5({:?})", md5_url(&url1), url1)?;
    writeln!(out, "{} == md5({:?})", md5_url(&url2), url2)?;
    writeln!(out, "After processing,")?;
    writeln!(out, "len(body({url1:?})) == {}", body1.len())?;
    writeln!(out, "len(body({url2:?})) == {}", body2.len())?;

    let text1 = String::from_utf8_lossy(&body1);
    let text2 = String::from_utf8_lossy(&body2);
    let diff = similar::TextDiff::from_lines(text1.as_ref(), text2.as_ref());
    for line in diff.unified_diff().header(&url1, &url2).to_string().lines() {
        writeln!(out, "{line}")?;
    }
    Ok(())
}
