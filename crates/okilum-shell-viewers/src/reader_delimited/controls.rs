use super::*;
use std::process::{Command, Stdio};

/// Toast text when no DuckDB executable is found (frame 7, «DuckDB is not installed»).
pub const MISSING_DUCKDB: &str = "DuckDB was not found on this computer.";

impl TablePreview {
    pub fn open_duckdb(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.external_pending {
            return;
        }
        self.external_error = None;
        self.external_pending = true;
        let path = self.path.clone();
        #[cfg(any(test, feature = "test-support"))]
        let program_override = self.duckdb_override.clone();
        let (send, receive) = std::sync::mpsc::channel();
        // The external UI can outlive this view; reap it without occupying a
        // GPUI executor. Keep stdin open so the CLI cannot exit at pipe EOF.
        let started = std::thread::Builder::new().name("duckdb-ui".into()).spawn(move || {
            #[cfg(not(any(test, feature = "test-support")))]
            let program = duckdb_program();
            #[cfg(any(test, feature = "test-support"))]
            let program = program_override.unwrap_or_else(duckdb_program);
            let result = match program {
                None => Err(MISSING_DUCKDB.to_owned()),
                Some(program) => (|| -> anyhow::Result<()> {
                    let args = duckdb_args(&path)?;
                    let mut child = Command::new(program).args(args).stdin(Stdio::piped())
                        .stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
                    let _input = child.stdin.take();
                    anyhow::ensure!(child.wait()?.success(), "DuckDB could not open this file. Check that your DuckDB CLI supports -ui and this file format.");
                    Ok(())
                })()
                .map_err(|e| format!("Cannot open in DuckDB: {e:#}")),
            };
            let _ = send.send(result);
        });
        if let Err(error) = started {
            self.external_pending = false;
            self.external_error = Some(format!("Cannot start DuckDB: {error}"));
            reader_toast::duckdb_error(self.external_error.clone().unwrap(), window, cx);
        } else {
            // A cheap try_recv every 200 ms, only while DuckDB runs. A
            // cross-thread waker would also work in production, but GPUI's
            // deterministic test scheduler rejects wakes from foreign threads.
            cx.spawn_in(window, async move |this, cx| loop {
                if this.upgrade().is_none() {
                    break;
                }
                let result = match receive.try_recv() {
                    Ok(result) => result,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(200))
                            .await;
                        continue;
                    }
                };
                let _ = this.update_in(cx, |this, window, cx| {
                    this.external_pending = false;
                    this.external_error = result.err();
                    if let Some(error) = &this.external_error {
                        reader_toast::duckdb_error(error.clone(), window, cx);
                    }
                    cx.notify();
                });
                break;
            })
            .detach();
        }
        cx.notify();
    }
}

fn duckdb_program() -> Option<PathBuf> {
    let executable = if cfg!(windows) {
        "duckdb.exe"
    } else {
        "duckdb"
    };
    let mut directories: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    directories.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        directories.push(PathBuf::from(home).join(".duckdb/cli/latest"));
    }
    directories
        .into_iter()
        .map(|dir| dir.join(executable))
        .find(|path| path.is_file())
}

fn duckdb_args(path: &Path) -> anyhow::Result<Vec<String>> {
    let path = std::fs::canonicalize(path)?;
    let path = okilum_core::vault::plain_path(&path);
    let path = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("DuckDB requires a UTF-8 file path"))?;
    let pattern: String = path
        .chars()
        .map(|ch| match ch {
            '[' => "[[]".to_owned(),
            ']' => "[]]".to_owned(),
            '*' => "[*]".to_owned(),
            '?' => "[?]".to_owned(),
            '\\' if cfg!(windows) => "/".to_owned(),
            ch => ch.to_string(),
        })
        .collect();
    let function = if path.to_ascii_lowercase().ends_with(".json") {
        "read_json_auto"
    } else {
        "read_csv_auto"
    };
    // A SQL string literal, never a shell command. Disable glob expansion so
    // filenames containing [] or * cannot select neighbouring files.
    let sql = format!(
        "CREATE VIEW okilum_data AS SELECT * FROM {function}('{}');",
        pattern.replace('\'', "''")
    );
    Ok(vec!["-cmd".into(), sql, "-ui".into()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    #[test]
    pub fn duckdb_uses_one_escaped_file_and_no_shell() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("O'Brien [1]; $HOME.json");
        std::fs::write(&path, "[]").unwrap();
        let args = duckdb_args(&path).unwrap();
        assert_eq!(args.last().unwrap(), "-ui");
        assert!(args[1].contains("read_json_auto('"));
        assert!(args[1].contains("O''Brien [[]1[]]; $HOME.json"));
    }
}
