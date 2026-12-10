//! Dupespotter: md5(process_body(body, url)) for every page.
use base64::Engine;
use md5::{Digest, Md5};

fn main() -> anyhow::Result<()> {
    let dir = archivebot_bench::input_dir();
    let mut pages = Vec::new();
    let file = std::io::BufReader::new(std::fs::File::open(dir.join("pages.jsonl"))?);
    for line in std::io::BufRead::lines(file) {
        let v: serde_json::Value = serde_json::from_str(&line?)?;
        let body =
            base64::engine::general_purpose::STANDARD.decode(v["body"].as_str().unwrap_or(""))?;
        pages.push((body, v["url"].as_str().unwrap_or("").to_string()));
    }
    let size: usize = pages.iter().map(|(b, _)| b.len()).sum();
    archivebot_bench::report(pages.len(), &[("bytes", size.into())], || {
        let mut h = Md5::new();
        for (body, url) in &pages {
            h.update(Md5::digest(dupespotter::process_body(body, url)));
        }
        hex::encode(h.finalize())
    });
    Ok(())
}
