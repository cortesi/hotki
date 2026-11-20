//! Resolved style aliases, overlay helpers, and style-file loading.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ruau::{
    bytecode::CompileOptions,
    vm::{
        Ambient, CallOptions, Limits, RuntimeCapabilities, Scope, ScopedValue, ScriptError, Vm,
        serde::from_scoped_value,
    },
};
use serde::{Deserialize, Serialize};

use crate::{Error, error::excerpt_at, raw, script::diagnostics};

/// Visual theme configuration grouping HUD and notification settings.
pub type Style = hotki_protocol::Style;

/// HUD configuration section.
pub type Hud = hotki_protocol::HudStyle;

/// Notification configuration section.
pub type Notify = hotki_protocol::NotifyConfig;

/// Selector configuration section.
pub type Selector = hotki_protocol::SelectorStyle;

/// Name of the optional style override searched next to `config.luau`.
pub const STYLE_FILE_NAME: &str = "style.luau";

/// Gas budget for evaluating a single style source.
const STYLE_GAS_LIMIT: u64 = 1_000_000;

/// Heap budget for the short-lived VM used to evaluate one style source.
const STYLE_MEMORY_LIMIT: usize = 16 * 1024 * 1024;

/// Source provenance for the resolved base style.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum StyleProvenance {
    /// Only the protocol default style was applied.
    #[default]
    DefaultOnly,
    /// A sibling `style.luau` file was merged over the default style.
    Override {
        /// Filesystem path to the loaded override.
        path: PathBuf,
    },
}

/// Resolved base style plus provenance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolvedStyle {
    /// Fully resolved style applied to the app.
    pub style: Style,
    /// Source of the resolved style.
    pub provenance: StyleProvenance,
}

/// Return the sibling `style.luau` path next to `config_path`.
fn sibling_style_path(config_path: &Path) -> PathBuf {
    let dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    dir.join(STYLE_FILE_NAME)
}

/// Read an optional UTF-8 file, returning `Ok(None)` when missing.
pub(crate) fn read_optional_file(path: &Path) -> Result<Option<String>, Error> {
    match fs::read_to_string(path) {
        Ok(source) => Ok(Some(source)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::Read {
            path: Some(path.to_path_buf()),
            message: error.to_string(),
        }),
    }
}

/// Evaluate style override source and build its resolved style with provenance.
pub(crate) fn resolve_style_source(path: &Path, source: &str) -> Result<ResolvedStyle, Error> {
    let overlay = eval_style_source(source, path)?;
    let provenance_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Ok(ResolvedStyle {
        style: overlay_raw(Style::default(), &overlay),
        provenance: StyleProvenance::Override {
            path: provenance_path,
        },
    })
}

/// Resolve the effective style for a config path by looking for a sibling
/// `style.luau`.
pub fn resolve_style(config_path: &Path) -> Result<ResolvedStyle, Error> {
    let override_path = sibling_style_path(config_path);
    resolve_style_from_override_path(Some(&override_path))
}

/// Resolve the effective style from an optional explicit override path.
pub fn resolve_style_from_override_path(
    override_path: Option<&Path>,
) -> Result<ResolvedStyle, Error> {
    let Some(path) = override_path else {
        return Ok(ResolvedStyle {
            style: Style::default(),
            provenance: StyleProvenance::DefaultOnly,
        });
    };
    let Some(source) = read_optional_file(path)? else {
        return Ok(ResolvedStyle {
            style: Style::default(),
            provenance: StyleProvenance::DefaultOnly,
        });
    };
    resolve_style_source(path, &source)
}

/// Read sibling `style.luau` source if it exists next to `config_path`.
pub fn read_sibling_style_source(config_path: &Path) -> Result<Option<(PathBuf, String)>, Error> {
    let path = sibling_style_path(config_path);
    Ok(read_optional_file(&path)?.map(|source| (path, source)))
}

/// Overlay raw style overrides onto this base style using current values as
/// defaults.
pub fn overlay_raw(mut style: Style, overrides: &raw::RawStyle) -> Style {
    if let Some(hud) = overrides.hud.clone() {
        style.hud = hud.into_hud_over(&style.hud);
    }
    if let Some(notify) = overrides.notify.clone() {
        style.notify = notify.into_notify_over(&style.notify);
    }
    if let Some(selector) = overrides.selector.clone() {
        style.selector = selector.into_selector_over(&style.selector);
    }
    style
}

/// Evaluate one Luau style source file into a raw style overlay.
pub fn eval_style_source(source: &str, path: &Path) -> Result<raw::RawStyle, Error> {
    let runtime_capabilities = RuntimeCapabilities::default().enable_runtime_compilation();
    let chunk = runtime_capabilities
        .compile_source(source.as_bytes(), &CompileOptions::new())
        .map_err(|err| diagnostics::config_compile_error(source, &err, Some(path)))?;
    let chunk_name = format!("@{}", path.display());
    let mut vm = build_style_vm(runtime_capabilities, path)?;
    let module = vm
        .load_named(&chunk, chunk_name.as_bytes())
        .map_err(|err| diagnostics::config_validation(Some(path.to_path_buf()), err))?;

    let mut parsed = None;
    let mut script_error = None;
    let mut decode_error = None;
    vm.step_with(&CallOptions::new().limits(style_limits()), |scope| {
        let main = scope.module_function(&module);
        let result: Result<ScopedValue<'_>, ScriptError<'_>> = scope.call_protected(main, ())?;
        match result {
            Ok(value) => match from_scoped_value::<raw::RawStyle>(scope, value) {
                Ok(style) => match style.validate() {
                    Ok(()) => parsed = Some(style),
                    Err(message) => decode_error = Some(format!("invalid style: {message}")),
                },
                Err(err) => decode_error = Some(err.message().to_string()),
            },
            Err(err) => script_error = Some(style_script_error(source, path, scope, &err)),
        }
        Ok(())
    })
    .map_err(|err| diagnostics::config_validation(Some(path.to_path_buf()), err.message()))?;

    if let Some(err) = script_error {
        return Err(err);
    }
    if let Some(message) = decode_error {
        return Err(Error::Validation {
            path: Some(path.to_path_buf()),
            line: None,
            col: None,
            message: format!("invalid style table: {message}"),
            excerpt: None,
        });
    }

    parsed.ok_or_else(|| {
        diagnostics::config_validation(Some(path.to_path_buf()), "style script returned no value")
    })
}

/// Build the sandboxed VM used to evaluate one style file.
fn build_style_vm(runtime_capabilities: RuntimeCapabilities, path: &Path) -> Result<Vm, Error> {
    Vm::builder()
        .ambient(Ambient::deterministic(0))
        .limits(style_limits())
        .runtime_capabilities(runtime_capabilities)
        .sandboxed()
        .build()
        .map_err(|err| diagnostics::config_validation(Some(path.to_path_buf()), err))
}

/// Return the per-style execution limits.
fn style_limits() -> Limits {
    Limits::metered(STYLE_GAS_LIMIT, STYLE_MEMORY_LIMIT)
}

/// Convert a protected style script failure into a located validation error.
fn style_script_error<'s>(
    source: &str,
    path: &Path,
    scope: &Scope<'s>,
    err: &ScriptError<'s>,
) -> Error {
    let message = diagnostics::script_error_message(scope, err, "style script");
    let (line, col, excerpt) = err
        .primary_frame()
        .and_then(|frame| frame.line_number())
        .filter(|&line| line > 0)
        .map(|line| {
            let line = line as usize;
            (Some(line), Some(1), Some(excerpt_at(source, line, 1)))
        })
        .unwrap_or((None, None, None));
    Error::Validation {
        path: Some(path.to_path_buf()),
        line,
        col,
        message,
        excerpt,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use super::{
        Style, StyleProvenance, eval_style_source, overlay_raw, resolve_style,
        resolve_style_from_override_path,
    };
    use crate::test_support::test_dir as create_test_dir;

    fn test_dir(name: &str) -> PathBuf {
        create_test_dir("style", name)
    }

    #[test]
    fn default_only_resolves_embedded_style() {
        let resolved = resolve_style_from_override_path(None).expect("style");

        assert_eq!(resolved.provenance, StyleProvenance::DefaultOnly);
        assert!(resolved.style.hud.font_size > 0.0);
    }

    #[test]
    fn missing_sibling_style_uses_default_only_provenance() {
        let root = test_dir("missing-sibling");
        let config_path = root.join("config.luau");
        let resolved = resolve_style(&config_path).expect("style");

        assert_eq!(resolved.provenance, StyleProvenance::DefaultOnly);
    }

    #[test]
    fn style_source_decoding_preserves_overlay_inheritance() {
        let base = Style::default();
        let path = Path::new("<test:style-overlay>");

        for source in [
            "return {}",
            "return { hud = nil, notify = { timeout = nil }, selector = nil }",
        ] {
            let raw = eval_style_source(source, path).expect("style source");
            assert_eq!(overlay_raw(base.clone(), &raw), base);
        }

        let raw = eval_style_source(
            r##"
                return {
                    hud = {
                        font_size = 19,
                        pressed = { min_duration_ms = 25 },
                    },
                    notify = { timeout = 3 },
                    selector = { bg = "#123456" },
                }
            "##,
            path,
        )
        .expect("style source");
        let resolved = overlay_raw(base, &raw);

        assert_eq!(resolved.hud.font_size, 19.0);
        assert_eq!(resolved.hud.pressed.min_duration_ms, 25);
        assert_eq!(resolved.notify.timeout, 3.0);
        assert_eq!(resolved.selector.bg, (0x12, 0x34, 0x56));
    }

    #[test]
    fn sibling_style_overrides_default() {
        let root = test_dir("sibling-override");
        let style_path = root.join("style.luau");
        fs::write(&style_path, r##"return { hud = { bg = "#010203" } }"##).expect("write style");

        let resolved = resolve_style_from_override_path(Some(&style_path)).expect("style");

        assert_eq!(resolved.style.hud.bg, (1, 2, 3));
        assert!(matches!(
            resolved.provenance,
            StyleProvenance::Override { path } if path.ends_with("style.luau")
        ));
    }

    #[test]
    fn sibling_style_partially_overlays_pressed_hud_style() {
        let root = test_dir("pressed-partial");
        let style_path = root.join("style.luau");
        fs::write(
            &style_path,
            r##"return { hud = { pressed = { bg = "#010203" } } }"##,
        )
        .expect("write style");

        let defaults = Style::default().hud.pressed;
        let pressed = resolve_style_from_override_path(Some(&style_path))
            .expect("style")
            .style
            .hud
            .pressed;

        assert_eq!(pressed.bg, (1, 2, 3));
        assert_eq!(pressed.min_duration_ms, defaults.min_duration_ms);
        assert_eq!(pressed.key_bg, defaults.key_bg);
    }

    #[test]
    fn zero_pressed_duration_is_accepted() {
        let root = test_dir("pressed-zero");
        let style_path = root.join("style.luau");
        fs::write(
            &style_path,
            "return { hud = { pressed = { min_duration_ms = 0 } } }",
        )
        .expect("write style");

        let resolved = resolve_style_from_override_path(Some(&style_path)).expect("style");

        assert_eq!(resolved.style.hud.pressed.min_duration_ms, 0);
    }

    #[test]
    fn excessive_pressed_duration_is_rejected() {
        let root = test_dir("pressed-excessive");
        let style_path = root.join("style.luau");
        fs::write(
            &style_path,
            "return { hud = { pressed = { min_duration_ms = 2001 } } }",
        )
        .expect("write style");

        let error =
            resolve_style_from_override_path(Some(&style_path)).expect_err("style should fail");

        assert!(
            error
                .pretty()
                .contains("hud.pressed.min_duration_ms must be between 0 and 2000")
        );
    }

    #[test]
    fn explicit_config_path_resolves_sibling_style() {
        let root = test_dir("config-path-sibling");
        fs::write(
            root.join("style.luau"),
            r##"return { notify = { timeout = 2.5 } }"##,
        )
        .expect("write style");

        let resolved = resolve_style(&root.join("config.luau")).expect("style");

        assert_eq!(resolved.style.notify.timeout, 2.5);
    }

    #[test]
    fn invalid_sibling_style_reports_style_path() {
        let root = test_dir("invalid-sibling");
        let style_path = root.join("style.luau");
        fs::write(&style_path, "return { hud = @ }").expect("write style");

        let err =
            resolve_style_from_override_path(Some(&style_path)).expect_err("style should fail");

        assert_eq!(err.path(), Some(style_path.as_path()));
    }

    #[test]
    fn non_finite_style_values_are_rejected() {
        let root = test_dir("nonfinite");
        let style_path = root.join("style.luau");
        fs::write(&style_path, "return { notify = { timeout = 0 / 0 } }").expect("write style");

        let err =
            resolve_style_from_override_path(Some(&style_path)).expect_err("style should fail");

        assert!(err.pretty().contains("notify.timeout must be finite"));
    }

    #[test]
    fn style_runtime_error_reports_line_for_long_paths() {
        let long_path = PathBuf::from(
            "/Users/example/very/deeply/nested/configuration/directory/with/long/name/style.luau",
        );
        let source = "local x = 1\nerror(\"boom\")\nreturn {}\n";
        let err = super::eval_style_source(source, &long_path).expect_err("runtime error");

        match err {
            crate::Error::Validation {
                path,
                line,
                excerpt,
                message,
                ..
            } => {
                assert_eq!(path.as_deref(), Some(long_path.as_path()));
                assert_eq!(line, Some(2));
                assert!(excerpt.is_some());
                assert!(message.contains("boom"), "unexpected message: {message}");
            }
            other => panic!("expected validation error, got {other:?}"),
        }
    }
}
