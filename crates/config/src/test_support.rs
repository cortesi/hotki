//! Test fixtures and directory management for the config crate.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Create an isolated, clean temporary directory under `tmp/` for tests.
pub fn test_dir(prefix: &str, name: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tmp")
        .join(format!("{prefix}-{name}-{id}"));
    if root.exists() {
        drop(fs::remove_dir_all(&root));
    }
    fs::create_dir_all(&root).expect("create tmp dir");
    fs::canonicalize(&root).unwrap_or(root)
}
