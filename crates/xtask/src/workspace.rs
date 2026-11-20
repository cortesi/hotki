//! Workspace discovery and metadata helpers.

use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{Error, Result};

/// Determine the workspace root directory.
pub fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .ok_or(Error::WorkspaceRootNotFound)
}

/// Extract the workspace version from `[workspace.package]` in `Cargo.toml`.
pub fn workspace_version(root_dir: &Path) -> Result<String> {
    let manifest_path = root_dir.join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).map_err(|source| Error::Io {
        path: manifest_path.clone(),
        source,
    })?;

    parse_workspace_version(&manifest).ok_or(Error::MissingWorkspaceVersion {
        path: manifest_path,
    })
}

/// Read `[workspace.package].version` from a workspace manifest.
fn parse_workspace_version(manifest: &str) -> Option<String> {
    let document: toml::Value = toml::from_str(manifest).ok()?;
    document
        .get("workspace")?
        .get("package")?
        .get("version")?
        .as_str()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_workspace_version_handles_standard_and_single_quoted_toml() {
        let double_quoted = "[workspace.package]\nversion = \"1.2.3\" # release\n";
        assert_eq!(
            parse_workspace_version(double_quoted).as_deref(),
            Some("1.2.3")
        );

        let single_quoted = "[workspace.package] # header comment\nversion = '0.9.0'\n";
        assert_eq!(
            parse_workspace_version(single_quoted).as_deref(),
            Some("0.9.0")
        );

        assert_eq!(
            parse_workspace_version("[package]\nversion = \"1.0.0\"\n"),
            None
        );
    }
}
