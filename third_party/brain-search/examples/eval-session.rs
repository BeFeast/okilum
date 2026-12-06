//! Time the public search API with a warmed index. Requests are JSON strings on stdin.

use std::env;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use brain_search::{SearchIndex, SearchOptions};
use serde_json::json;

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [vault, directory, limit, mode] = args.as_slice() else {
        return Err("usage: eval-session VAULT INDEX_DIR LIMIT reuse|reopen|search-only".into());
    };
    if !matches!(mode.as_str(), "reuse" | "reopen" | "search-only") {
        return Err("mode must be reuse, reopen, or search-only".into());
    }
    let vault = Path::new(vault);
    let directory = Path::new(directory);
    let options = SearchOptions {
        limit: limit.parse()?,
        ..SearchOptions::default()
    };

    let mut index = SearchIndex::open(directory)?;
    index.sync(vault)?;
    index.search("warmup", &options)?;
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let query: String = serde_json::from_str(&line?)?;
        let start = Instant::now();
        if mode == "reopen" {
            index = SearchIndex::open(directory)?;
        }
        let opened = Instant::now();
        let sync = if mode == "search-only" {
            None
        } else {
            Some(index.sync(vault)?)
        };
        let synced = Instant::now();
        let response = index.search(&query, &options)?;
        let finished = Instant::now();
        serde_json::to_writer(
            &mut output,
            &json!({
                "open_ms": millis(opened - start),
                "sync_ms": millis(synced - opened),
                "search_ms": millis(finished - synced),
                "elapsed_ms": millis(finished - start),
                "indexed": sync.as_ref().map(|stats| stats.indexed),
                "deleted": sync.as_ref().map(|stats| stats.deleted),
                "response": response,
            }),
        )?;
        writeln!(output)?;
        output.flush()?;
    }
    Ok(())
}
