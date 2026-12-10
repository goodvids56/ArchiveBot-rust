//! Job idents: UUIDv5 of the normalized URL, in base 36.
use archivebot::job::ident_for;
use archivebot::ruby_uri::RubyUri;
use md5::{Digest, Md5};

fn main() -> anyhow::Result<()> {
    let dir = archivebot_bench::input_dir();
    let text = std::fs::read_to_string(dir.join("idents.txt"))?;
    let urls: Vec<&str> = text.lines().collect();
    archivebot_bench::report(urls.len(), &[], || {
        let mut h = Md5::new();
        for u in &urls {
            let uri = RubyUri::parse(u).expect("valid URL");
            h.update(ident_for(&uri));
            h.update(b"\n");
        }
        hex::encode(h.finalize())
    });
    Ok(())
}
