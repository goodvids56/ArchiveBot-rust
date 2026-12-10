//! Ignore-pattern matching, as the wpull hooks do it for every URL.
use archivebot::ignoracle::{Ignoracle, parameterize_record_info};
use md5::{Digest, Md5};

fn main() -> anyhow::Result<()> {
    let dir = archivebot_bench::input_dir();
    let patterns: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(dir.join("patterns.json"))?)?;
    let text = std::fs::read_to_string(dir.join("urls.tsv"))?;
    let rows: Vec<(&str, &str)> = text.lines().filter_map(|l| l.split_once('\t')).collect();

    let mut oracle = Ignoracle::new();
    oracle.set_patterns(patterns);
    archivebot_bench::report(rows.len(), &[], || {
        let mut h = Md5::new();
        let mut ignored = 0;
        for (url, top) in &rows {
            let p = parameterize_record_info(Some(1), Some(url), Some(top));
            if let Some(hit) =
                oracle.ignores(url, p.primary_url.as_deref(), p.primary_netloc.as_deref())
            {
                ignored += 1;
                h.update(hit.as_bytes());
            }
            h.update(b"\n");
        }
        format!("{ignored}:{}", hex::encode(h.finalize()))
    });
    Ok(())
}
