//! App bundle build helpers.

use std::{
    ffi::OsString,
    fs,
    io::{Error as IoError, ErrorKind},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};

use clap::Args;
use serde_json::Value;

use crate::{
    Error, Result, cargo_env,
    cmd::{OutputMode, run_status},
    workspace::workspace_version,
};

/// Default app name used for release bundles.
const RELEASE_APP_NAME: &str = "Hotki";
/// Default GUI executable name embedded in release bundles.
const APP_BIN_NAME: &str = "hotki-app";
/// Default CLI executable name embedded in release bundles.
pub const CLI_BIN_NAME: &str = "hotki";
/// Default macOS bundle identifier for release builds.
const RELEASE_BUNDLE_ID: &str = "si.corte.hotki";
/// Default output directory (workspace-relative) for release bundles.
const RELEASE_OUT_DIR: &str = "target/bundle";
/// Default source icon path (workspace-relative) for release bundles.
const RELEASE_ICON_SRC: &str = "crates/hotki-app/assets/logo.png";

/// Arguments for `cargo xtask bundle`.
#[derive(Debug, Args)]
pub struct BundleArgs {
    /// Bundle application name (also used as `.app` directory name).
    #[arg(long, default_value = RELEASE_APP_NAME)]
    app_name: String,
    /// GUI binary name embedded as the bundle executable.
    #[arg(long, default_value = APP_BIN_NAME)]
    app_bin_name: String,
    /// CLI binary name embedded beside the app executable.
    #[arg(long, default_value = CLI_BIN_NAME)]
    cli_bin_name: String,
    /// Bundle identifier.
    #[arg(long, default_value = RELEASE_BUNDLE_ID)]
    bundle_id: String,
    /// Output directory (relative to workspace root).
    #[arg(long, default_value = RELEASE_OUT_DIR)]
    out_dir: PathBuf,
    /// Source icon PNG (relative to workspace root).
    #[arg(long, default_value = RELEASE_ICON_SRC)]
    icon_src: PathBuf,
}

impl Default for BundleArgs {
    fn default() -> Self {
        Self {
            app_name: RELEASE_APP_NAME.to_string(),
            app_bin_name: APP_BIN_NAME.to_string(),
            cli_bin_name: CLI_BIN_NAME.to_string(),
            bundle_id: RELEASE_BUNDLE_ID.to_string(),
            out_dir: PathBuf::from(RELEASE_OUT_DIR),
            icon_src: PathBuf::from(RELEASE_ICON_SRC),
        }
    }
}

/// Arguments for `cargo xtask bundle-dev`.
#[derive(Debug, Args)]
pub struct BundleDevArgs {
    /// Bundle application name (also used as `.app` directory name).
    #[arg(long, default_value = "Hotki-Dev")]
    app_name: String,
    /// GUI binary name embedded as the bundle executable.
    #[arg(long, default_value = APP_BIN_NAME)]
    app_bin_name: String,
    /// CLI binary name embedded beside the app executable.
    #[arg(long, default_value = CLI_BIN_NAME)]
    cli_bin_name: String,
    /// Bundle identifier.
    #[arg(long, default_value = "si.corte.hotki.dev")]
    bundle_id: String,
    /// Cargo feature flags (passed to `cargo build --features`).
    #[arg(long)]
    features: Vec<String>,
    /// Output directory (relative to workspace root).
    #[arg(long, default_value = "target/bundle-dev")]
    out_dir: PathBuf,
    /// Source icon PNG (relative to workspace root).
    #[arg(long, default_value = "crates/hotki-app/assets/logo-dev.png")]
    icon_src: PathBuf,
}

/// Cargo profile used when building the bundle executables.
#[derive(Clone, Copy, Debug)]
enum BuildProfile {
    /// Build the debug binary.
    Debug,
    /// Build the release binary.
    Release,
}

/// Flavor of Info.plist metadata to emit for the bundle.
#[derive(Clone, Copy, Debug)]
enum PlistKind {
    /// Development plist with debugger-friendly defaults.
    Dev,
    /// Release plist for packaged app bundles.
    Release,
}

/// Shared bundle configuration derived from either CLI entrypoint.
#[derive(Debug)]
struct BundleSpec {
    /// `.app` directory name and user-visible application name.
    app_name: String,
    /// GUI executable name embedded in the bundle.
    app_bin_name: String,
    /// CLI executable name embedded beside the app executable.
    cli_bin_name: String,
    /// macOS bundle identifier.
    bundle_id: String,
    /// Output directory relative to the workspace root.
    out_dir: PathBuf,
    /// Source PNG used to generate the iconset.
    icon_src: PathBuf,
    /// Cargo features forwarded to `cargo build`.
    features: Vec<String>,
    /// Build profile for the bundle executable.
    build_profile: BuildProfile,
    /// Icon variant to render into the bundle resources.
    icon_profile: IconsetProfile,
    /// Metadata flavor for `Info.plist`.
    plist_kind: PlistKind,
}

impl From<&BundleArgs> for BundleSpec {
    fn from(args: &BundleArgs) -> Self {
        Self {
            app_name: args.app_name.clone(),
            app_bin_name: args.app_bin_name.clone(),
            cli_bin_name: args.cli_bin_name.clone(),
            bundle_id: args.bundle_id.clone(),
            out_dir: args.out_dir.clone(),
            icon_src: args.icon_src.clone(),
            features: Vec::new(),
            build_profile: BuildProfile::Release,
            icon_profile: IconsetProfile::Release,
            plist_kind: PlistKind::Release,
        }
    }
}

impl From<&BundleDevArgs> for BundleSpec {
    fn from(args: &BundleDevArgs) -> Self {
        Self {
            app_name: args.app_name.clone(),
            app_bin_name: args.app_bin_name.clone(),
            cli_bin_name: args.cli_bin_name.clone(),
            bundle_id: args.bundle_id.clone(),
            out_dir: args.out_dir.clone(),
            icon_src: args.icon_src.clone(),
            features: args.features.clone(),
            build_profile: BuildProfile::Debug,
            icon_profile: IconsetProfile::Dev,
            plist_kind: PlistKind::Dev,
        }
    }
}

/// Build a release `.app` bundle.
pub fn bundle_release(root_dir: &Path, args: &BundleArgs) -> Result<()> {
    let app_dir = build_bundle(root_dir, &BundleSpec::from(args))?;
    println!("==> Bundle ready: {}", app_dir.display());
    println!("    Run with: open \"{}\"", app_dir.display());
    Ok(())
}

/// Build a release bundle using the default `bundle` arguments and return the
/// app path.
pub fn bundle_release_default(root_dir: &Path) -> Result<PathBuf> {
    build_bundle(root_dir, &BundleSpec::from(&BundleArgs::default()))
}

/// Verify the files and executable permissions required from a release bundle
/// readback.
pub fn verify_release_bundle(path: &Path) -> Result<()> {
    if !path.is_dir() {
        return Err(Error::Io {
            path: path.to_path_buf(),
            source: io_not_found("release bundle directory is missing"),
        });
    }
    let contents = path.join("Contents");
    let plist = contents.join("Info.plist");
    if fs::read(&plist)
        .map_err(|source| Error::Io {
            path: plist.clone(),
            source,
        })?
        .is_empty()
    {
        return Err(Error::Io {
            path: plist,
            source: IoError::new(ErrorKind::InvalidData, "Info.plist is empty"),
        });
    }
    for executable in [APP_BIN_NAME, CLI_BIN_NAME] {
        verify_executable(&contents.join("MacOS").join(executable))?;
    }
    ensure_file_exists(
        &contents
            .join("Resources")
            .join(format!("{APP_BIN_NAME}.icns")),
    )
}

/// Build a debug `.app` bundle (dev identifiers + icon).
pub fn bundle_dev(root_dir: &Path, args: &BundleDevArgs) -> Result<()> {
    let app_dir = build_bundle(root_dir, &BundleSpec::from(args))?;
    println!("==> Dev bundle ready: {}", app_dir.display());
    Ok(())
}

/// Build one app bundle from a normalized bundle specification.
fn build_bundle(root_dir: &Path, spec: &BundleSpec) -> Result<PathBuf> {
    let version = workspace_version(root_dir)?;
    println!(
        "==> Building {} bundle ({}, {})",
        match spec.build_profile {
            BuildProfile::Debug => "debug",
            BuildProfile::Release => "release",
        },
        spec.app_name,
        version
    );

    let (app_bin_path, cli_bin_path) = build_bundle_binaries(root_dir, spec)?;
    if !app_bin_path.is_file() {
        return Err(Error::Io {
            path: app_bin_path,
            source: io_not_found("app binary missing after cargo build"),
        });
    }
    if !cli_bin_path.is_file() {
        return Err(Error::Io {
            path: cli_bin_path,
            source: io_not_found("CLI binary missing after cargo build"),
        });
    }

    let out_dir = root_dir.join(&spec.out_dir);
    let app_dir = out_dir.join(format!("{}.app", spec.app_name));
    let contents_dir = app_dir.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    let res_dir = contents_dir.join("Resources");
    let iconset_dir = out_dir.join("icon.iconset");
    let icns_file = res_dir.join(format!("{}.icns", spec.app_bin_name));
    let icon_src = root_dir.join(&spec.icon_src);

    ensure_file_exists(&icon_src)?;
    prepare_bundle_dirs(&app_dir, &iconset_dir, &macos_dir, &res_dir)?;

    generate_iconset(root_dir, &icon_src, &iconset_dir, spec.icon_profile)?;
    run_status(
        root_dir,
        "iconutil",
        iconutil_args(&iconset_dir, &icns_file),
        OutputMode::Streaming,
    )?;
    remove_dir_all_if_exists(&iconset_dir)?;

    let plist_path = contents_dir.join("Info.plist");
    write_file(
        &plist_path,
        plist_contents(
            spec.plist_kind,
            &spec.app_name,
            &spec.app_bin_name,
            &spec.bundle_id,
            &version,
        ),
    )?;

    copy_executable(&app_bin_path, &macos_dir.join(&spec.app_bin_name))?;
    copy_executable(&cli_bin_path, &macos_dir.join(&spec.cli_bin_name))?;

    Ok(app_dir)
}

/// Build the app and CLI executables that will be embedded in the bundle.
fn build_bundle_binaries(root_dir: &Path, spec: &BundleSpec) -> Result<(PathBuf, PathBuf)> {
    let app_bin = build_package_binary(
        root_dir,
        spec.build_profile,
        "hotki-app",
        APP_BIN_NAME,
        &spec.features,
    )?;
    let cli_bin = build_package_binary(root_dir, spec.build_profile, "hotki", CLI_BIN_NAME, &[])?;
    Ok((app_bin, cli_bin))
}

/// Build one Cargo package binary for the selected bundle profile and return
/// the executable path emitted in Cargo's `compiler-artifact` JSON stream.
fn build_package_binary(
    root_dir: &Path,
    build_profile: BuildProfile,
    package: &str,
    bin_target: &str,
    features: &[String],
) -> Result<PathBuf> {
    let mut command = cargo_env::command("cargo");
    command
        .args([
            "build",
            "--locked",
            "--message-format=json-render-diagnostics",
            "-p",
            package,
            "--bin",
            bin_target,
        ])
        .current_dir(root_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if matches!(build_profile, BuildProfile::Release) {
        command.arg("--release");
    }
    if !features.is_empty() {
        command.arg("--features").arg(features.join(","));
    }
    let output = command
        .spawn()
        .map_err(|source| Error::CommandStart {
            program: "cargo".to_string(),
            source,
        })?
        .wait_with_output()
        .map_err(|source| Error::Io {
            path: PathBuf::from("cargo"),
            source,
        })?;
    if !output.status.success() {
        return Err(Error::CommandFailed {
            program: "cargo".to_string(),
            status: output.status,
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_artifact_executable(&stdout, bin_target).ok_or_else(|| Error::Io {
        path: PathBuf::from(bin_target),
        source: io_not_found("cargo build did not emit an executable compiler-artifact"),
    })
}

/// Extract the built binary path for `bin_target` from Cargo JSON messages.
fn parse_artifact_executable(stdout: &str, bin_target: &str) -> Option<PathBuf> {
    stdout.lines().rev().find_map(|line| {
        let message = serde_json::from_str::<Value>(line).ok()?;
        if message.get("reason").and_then(Value::as_str) != Some("compiler-artifact") {
            return None;
        }
        let target = message.get("target")?;
        if target.get("name").and_then(Value::as_str) != Some(bin_target) {
            return None;
        }
        let is_bin = target
            .get("kind")
            .and_then(Value::as_array)
            .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"));
        if !is_bin {
            return None;
        }
        message
            .get("executable")
            .and_then(Value::as_str)
            .map(PathBuf::from)
    })
}

/// Copy a built executable into the bundle and ensure it is executable.
fn copy_executable(src: &Path, dst: &Path) -> Result<()> {
    fs::copy(src, dst).map_err(|source| Error::Io {
        path: dst.to_path_buf(),
        source,
    })?;
    chmod_executable(dst)
}

/// Recreate the bundle directory structure and the iconset directory.
fn prepare_bundle_dirs(
    app_dir: &Path,
    iconset_dir: &Path,
    macos_dir: &Path,
    res_dir: &Path,
) -> Result<()> {
    remove_dir_all_if_exists(app_dir)?;
    remove_dir_all_if_exists(iconset_dir)?;
    fs::create_dir_all(macos_dir).map_err(|source| Error::Io {
        path: macos_dir.to_path_buf(),
        source,
    })?;
    fs::create_dir_all(res_dir).map_err(|source| Error::Io {
        path: res_dir.to_path_buf(),
        source,
    })?;
    fs::create_dir_all(iconset_dir).map_err(|source| Error::Io {
        path: iconset_dir.to_path_buf(),
        source,
    })?;
    Ok(())
}

/// Remove a directory tree if it exists.
fn remove_dir_all_if_exists(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    fs::remove_dir_all(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Ensure a required input file exists.
fn ensure_file_exists(path: &Path) -> Result<()> {
    if path.is_file() {
        return Ok(());
    }
    Err(Error::Io {
        path: path.to_path_buf(),
        source: io_not_found("file does not exist"),
    })
}

/// Ensure the bundle binary is executable.
fn chmod_executable(path: &Path) -> Result<()> {
    let metadata = fs::metadata(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut perms = metadata.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Require a regular file with at least one executable bit set.
fn verify_executable(path: &Path) -> Result<()> {
    let metadata = fs::metadata(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(Error::Io {
            path: path.to_path_buf(),
            source: IoError::new(
                ErrorKind::PermissionDenied,
                "bundle executable is missing execute permission",
            ),
        });
    }
    Ok(())
}

/// Write a UTF-8 file.
fn write_file(path: &Path, contents: String) -> Result<()> {
    fs::write(path, contents).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Render the bundle's `Info.plist` contents.
fn plist_contents(
    kind: PlistKind,
    app_name: &str,
    bin_name: &str,
    bundle_id: &str,
    version: &str,
) -> String {
    match kind {
        PlistKind::Release => release_plist(app_name, bin_name, bundle_id, version),
        PlistKind::Dev => dev_plist(app_name, bin_name, bundle_id, version),
    }
}

/// Generate the `Info.plist` for the release bundle.
fn release_plist(app_name: &str, bin_name: &str, bundle_id: &str, version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>{bin_name}</string>
  <key>CFBundleIconFile</key>
  <string>{bin_name}</string>
  <key>CFBundleIdentifier</key>
  <string>{bundle_id}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>{app_name}</string>
  <key>CFBundleDisplayName</key>
  <string>{app_name}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{version}</string>
  <key>CFBundleVersion</key>
  <string>{version}</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.utilities</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
  <key>LSUIElement</key>
  <true/>
</dict>
</plist>
"#
    )
}

/// Generate the `Info.plist` for the debug/dev bundle.
fn dev_plist(app_name: &str, bin_name: &str, bundle_id: &str, version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>{bin_name}</string>
    <key>CFBundleIconFile</key>
    <string>{bin_name}</string>
    <key>CFBundleIdentifier</key>
    <string>{bundle_id}</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>{app_name}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>LSMinimumSystemVersion</key>
    <string>10.15</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
"#
    )
}

#[derive(Clone, Copy, Debug)]
/// Icon size profile for iconset generation.
enum IconsetProfile {
    /// A more complete iconset used by dev bundling.
    Dev,
    /// A minimal iconset used for release bundling.
    Release,
}

/// Generate an iconset directory suitable for `iconutil -c icns`.
fn generate_iconset(
    root_dir: &Path,
    icon_src: &Path,
    iconset_dir: &Path,
    profile: IconsetProfile,
) -> Result<()> {
    let sizes: &[(u32, u32)] = match profile {
        IconsetProfile::Dev => &[
            (16, 32),
            (32, 64),
            (64, 128),
            (128, 256),
            (256, 512),
            (512, 1024),
        ],
        IconsetProfile::Release => &[(16, 32), (32, 64), (128, 256), (256, 512), (512, 1024)],
    };

    for (base, two) in sizes {
        let base_out = iconset_dir.join(format!("icon_{base}x{base}.png"));
        let two_out = iconset_dir.join(format!("icon_{base}x{base}@2x.png"));

        let base = base.to_string();
        let two = two.to_string();
        run_status(
            root_dir,
            "sips",
            sips_args(&base, icon_src, &base_out),
            OutputMode::Quiet,
        )?;
        run_status(
            root_dir,
            "sips",
            sips_args(&two, icon_src, &two_out),
            OutputMode::Quiet,
        )?;
    }

    Ok(())
}

/// Create a `NotFound` IO error for internal checks.
fn io_not_found(message: &str) -> IoError {
    IoError::new(ErrorKind::NotFound, message)
}

/// Construct `iconutil` arguments.
fn iconutil_args(iconset_dir: &Path, icns_file: &Path) -> [OsString; 5] {
    [
        OsString::from("-c"),
        OsString::from("icns"),
        OsString::from("-o"),
        icns_file.as_os_str().to_os_string(),
        iconset_dir.as_os_str().to_os_string(),
    ]
}

/// Construct `sips` arguments for resizing a square icon.
fn sips_args(size: &str, icon_src: &Path, out_path: &Path) -> [OsString; 6] {
    [
        OsString::from("-z"),
        OsString::from(size),
        OsString::from(size),
        icon_src.as_os_str().to_os_string(),
        OsString::from("--out"),
        out_path.as_os_str().to_os_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_artifact_executable_selects_matching_bin_target() {
        let stream = concat!(
            r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"hotki-app"},"executable":null}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"hotki-app"},"executable":"/custom/target/release/hotki-app"}"#,
            "\n",
            r#"{"reason":"build-finished","success":true}"#,
            "\n",
        );

        assert_eq!(
            parse_artifact_executable(stream, "hotki-app"),
            Some(PathBuf::from("/custom/target/release/hotki-app"))
        );
        assert_eq!(parse_artifact_executable(stream, "hotki"), None);
    }
}
