//! Mode-stack rendering.

use std::collections::HashSet;

use mac_keycode::Chord;
use ruau::vm::ScriptError;
use tracing::warn;

use super::{
    Binding, BindingKind, Effect, LoadedConfig, ModeCtx, ModeFrame, RenderedState,
    types::{HudRow, SourcePos},
};
use crate::{Error, NotifyKind, Style, error::excerpt_at};

/// Output of rendering a full stack, including user-visible warnings.
#[derive(Debug, Clone)]
pub struct RenderOutput {
    /// Fully rendered state snapshot.
    pub state: RenderedState,
    /// Warning effects emitted during rendering.
    pub warnings: Vec<Effect>,
}

#[derive(Debug)]
/// Rendered output for one mode before stack flattening.
struct ModeView {
    /// Bindings produced by the mode renderer.
    bindings: Vec<Binding>,
    /// Whether this mode requested capture-all behavior.
    capture: bool,
}

/// Render the full mode stack, applying empty/orphan truncation and producing
/// HUD rows.
pub fn render_stack(
    cfg: &mut LoadedConfig,
    stack: &mut Vec<ModeFrame>,
    ctx: &ModeCtx,
    base_style: &Style,
) -> Result<RenderOutput, Error> {
    let mut warnings = Vec::new();

    for depth in 0..stack.len() {
        let (view, mut local_warnings) = render_mode(cfg, &stack[depth], ctx)?;
        warnings.append(&mut local_warnings);

        let frame = &mut stack[depth];
        frame.rendered = view.bindings;
        frame.capture = view.capture;

        if stack[depth].rendered.is_empty() && depth > 0 {
            stack.truncate(depth);
            break;
        }

        if depth + 1 < stack.len() {
            let Some((entered_chord, entered_mode_id)) = stack[depth + 1].entered_via.clone()
            else {
                continue;
            };
            let entry_exists = stack[depth].rendered.iter().any(|binding| {
                binding.chord == entered_chord
                    && match &binding.kind {
                        BindingKind::Mode { mode, .. } => mode.id() == entered_mode_id,
                        _ => false,
                    }
            });
            if !entry_exists {
                stack.truncate(depth + 1);
                break;
            }
        }
    }

    let capture = stack.last().is_some_and(|frame| frame.capture);
    let bindings = flatten_bindings(stack);
    let hud_rows = build_hud_rows(&bindings);

    cfg.synchronize_callbacks()?;

    Ok(RenderOutput {
        state: RenderedState {
            bindings,
            hud_rows,
            style: base_style.clone(),
            capture,
        },
        warnings,
    })
}

/// Render one mode frame and collect duplicate-chord warnings.
fn render_mode(
    cfg: &mut LoadedConfig,
    frame: &ModeFrame,
    ctx: &ModeCtx,
) -> Result<(ModeView, Vec<Effect>), Error> {
    let builder = super::host_userdata::ModeBuilder::new_for_render(frame.entry_capture);
    let render_fn = frame.closure.func.clone();
    cfg.run_entry(|scope| {
        let builder_value = super::host_userdata::mode_builder_userdata(scope, builder.clone())?;
        let ctx_value = super::host_userdata::mode_context_userdata(scope, ctx.clone())?;
        let render = render_fn.resolve(scope)?;
        let result: Result<(), ScriptError<'_>> =
            scope.call_protected(render, (builder_value, ctx_value))?;
        Ok(result)
    })?;

    let (bindings, capture) = builder.finish();
    let (bindings, warnings) = dedup_mode_bindings(cfg, &bindings);

    Ok((ModeView { bindings, capture }, warnings))
}

/// Keep the first binding for each chord and surface warnings for duplicates.
fn dedup_mode_bindings(cfg: &LoadedConfig, bindings: &[Binding]) -> (Vec<Binding>, Vec<Effect>) {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(bindings.len());
    let mut warnings = Vec::new();

    for binding in bindings {
        let ident = binding.chord.to_string();
        if seen.insert(ident.clone()) {
            out.push(binding.clone());
            continue;
        }

        let excerpt = binding.pos.as_ref().and_then(|pos| excerpt_for(cfg, pos));
        let loc = binding
            .pos
            .as_ref()
            .map(location_string)
            .unwrap_or_else(|| "unknown location".to_string());
        let mut body = format!("Duplicate chord '{}' ignored at {}.", ident, loc);
        if let Some(excerpt) = excerpt {
            body.push('\n');
            body.push_str(&excerpt);
        }

        warn!(target: "config::script", "{body}");
        warnings.push(Effect::Notify {
            kind: NotifyKind::Warn,
            title: "Config".to_string(),
            body,
        });
    }

    (out, warnings)
}

/// Flatten local and inherited bindings into dispatch order.
fn flatten_bindings(stack: &[ModeFrame]) -> Vec<Binding> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let Some((top, parents)) = stack.split_last() else {
        return out;
    };

    for binding in &top.rendered {
        let ident = binding.chord.to_string();
        if seen.insert(ident) {
            out.push(binding.clone());
        }
    }

    for frame in parents.iter().rev() {
        for binding in frame.rendered.iter().filter(|binding| binding.flags.global) {
            let ident = binding.chord.to_string();
            if seen.insert(ident) {
                out.push(binding.clone());
            }
        }
    }

    out
}

/// Build visible HUD rows from the flattened binding list.
fn build_hud_rows(bindings: &[Binding]) -> Vec<HudRow> {
    let mut rows = Vec::new();

    for binding in bindings {
        if binding.flags.hidden {
            continue;
        }

        rows.push(HudRow {
            chord: binding.chord.clone(),
            desc: binding.desc.clone(),
            is_mode: matches!(binding.kind, BindingKind::Mode { .. }),
            stay: binding.flags.stay,
        });
    }

    rows
}

/// Render the excerpt for a binding source position when its source is cached.
fn excerpt_for(cfg: &LoadedConfig, pos: &SourcePos) -> Option<String> {
    let path = pos.path.as_ref()?;
    let line = pos.line?;
    let col = pos.col.unwrap_or(1);
    let source = cfg.source_for(path)?;
    Some(excerpt_at(source.as_ref(), line, col))
}

/// Format a source position for user-facing warning messages.
fn location_string(pos: &SourcePos) -> String {
    match (&pos.path, pos.line, pos.col) {
        (Some(path), Some(line), Some(col)) => format!("{}:{}:{}", path.display(), line, col),
        (Some(path), Some(line), None) => format!("{}:{}", path.display(), line),
        (Some(path), None, _) => path.display().to_string(),
        (None, Some(line), Some(col)) => format!("line {} col {}", line, col),
        (None, Some(line), None) => format!("line {}", line),
        (None, None, _) => "unknown location".to_string(),
    }
}

/// Resolve a chord against the flattened rendered bindings.
pub fn resolve_binding<'a>(state: &'a RenderedState, chord: &Chord) -> Option<&'a Binding> {
    state
        .bindings
        .iter()
        .find(|binding| &binding.chord == chord)
}
