//! Hand-off to the separate `cavesson-tui` binary and shared path helpers.

use cavesson::config::Config;
#[cfg(not(unix))]
use cavesson::error::EXIT_FATAL;
use cavesson::error::{HarnessError, Result};
use std::path::{Path, PathBuf};

pub(crate) fn find_tui_binary() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "cavesson-tui.exe"
    } else {
        "cavesson-tui"
    };
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}

/// `cavesson tui [ARGS]` — hand over to the separate `cavesson-tui` binary.
pub(crate) fn launch_tui(args: Vec<String>) -> Result<i32> {
    let bin = find_tui_binary().ok_or_else(|| {
        HarnessError::Usage(
            "`cavesson-tui` was not found next to `cavesson` or on PATH; build it with \
             `cargo build --release --manifest-path tui/Cargo.toml` and copy \
             `tui/target/release/cavesson-tui` beside the `cavesson` binary"
                .into(),
        )
    })?;
    let mut cmd = std::process::Command::new(&bin);
    cmd.args(&args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Replaces this process; only returns if the exec failed.
        let err = cmd.exec();
        Err(HarnessError::Fatal(format!(
            "cannot start {}: {}",
            bin.display(),
            err
        )))
    }
    #[cfg(not(unix))]
    {
        let status = cmd
            .status()
            .map_err(|e| HarnessError::Fatal(format!("cannot start {}: {}", bin.display(), e)))?;
        Ok(status.code().unwrap_or(EXIT_FATAL))
    }
}

pub(crate) fn repo_root() -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    Ok(std::fs::canonicalize(&cwd).unwrap_or(cwd))
}

pub(crate) fn store_path(root: &Path, cfg: &Config) -> PathBuf {
    let p = Path::new(&cfg.storage.db_path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}
