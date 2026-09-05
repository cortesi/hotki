//! Luau validation tasks.

use std::path::Path;

use crate::{
    Result,
    cmd::{OutputMode, run_status},
};

/// Validate the checked-in Luau API, embedded style, and example configs.
pub fn luau(root_dir: &Path) -> Result<()> {
    run_status(
        root_dir,
        "cargo",
        [
            "run",
            "--locked",
            "-p",
            "config",
            "--bin",
            "hotki-check-luau",
            "--",
            &root_dir.to_string_lossy(),
        ],
        OutputMode::Streaming,
    )
}
