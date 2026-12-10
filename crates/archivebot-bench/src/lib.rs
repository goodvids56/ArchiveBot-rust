//! Shared helpers for the benchmark programs.  Each program reads the inputs
//! `bench/gen_inputs.py` wrote, runs one of ArchiveBot's hot paths over them
//! and prints `{"result": CHECKSUM, "items": N, "seconds": LOOP_TIME}`, the
//! same line the matching program in `bench/original/` prints, so that
//! `bench/run.py` can check both computed the same thing.

use std::path::PathBuf;
use std::time::Instant;

/// The input directory: the first command-line argument.
pub fn input_dir() -> PathBuf {
    std::env::args_os()
        .nth(1)
        .expect("usage: PROGRAM INPUT_DIR")
        .into()
}

/// Times `f` and prints the result line.
pub fn report(items: usize, extra: &[(&str, serde_json::Value)], f: impl FnOnce() -> String) {
    let start = Instant::now();
    let result = f();
    let seconds = start.elapsed().as_secs_f64();
    let mut out = serde_json::Map::new();
    out.insert("result".into(), result.into());
    out.insert("items".into(), items.into());
    for (k, v) in extra {
        out.insert((*k).into(), v.clone());
    }
    out.insert("seconds".into(), seconds.into());
    println!("{}", serde_json::Value::Object(out));
}
