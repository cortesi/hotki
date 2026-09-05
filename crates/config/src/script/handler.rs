use ruau::vm::ScriptError;

use super::{
    ActionCtx, ActionRepeatPermission, HandlerRef, LoadedConfig, ModeCtx, SelectorItem, diagnostics,
};
use crate::Error;

/// Result of executing a handler closure.
#[derive(Debug)]
pub struct HandlerResult {
    /// Side effects queued by the handler.
    pub effects: Vec<super::Effect>,
    /// True when the handler requested to suppress auto-exit behavior.
    pub stay: bool,
}

/// Drain the queued outputs from a completed handler context.
fn collect_handler_result(action_ctx: &ActionCtx) -> HandlerResult {
    let (effects, stay) = action_ctx.finish();
    HandlerResult { effects, stay }
}

/// Invocation payload specifying how a handler should be called.
#[derive(Debug, Copy, Clone)]
enum HandlerInvocation<'a> {
    /// Standard chord or action invocation with key repeat permission.
    Standard(ActionRepeatPermission),
    /// Selector item chosen by user with item data and active query.
    Selector {
        /// Selected item chosen in the selector UI.
        item: &'a SelectorItem,
        /// Search query that was active when item was chosen.
        query: &'a str,
    },
}

/// Execute a Luau handler invocation with unified context lifecycle and error reporting.
fn execute_invocation(
    cfg: &mut LoadedConfig,
    handler: &HandlerRef,
    ctx: &ModeCtx,
    invocation: HandlerInvocation<'_>,
) -> Result<HandlerResult, Error> {
    let repeat = match invocation {
        HandlerInvocation::Standard(repeat) => repeat,
        HandlerInvocation::Selector { .. } => ActionRepeatPermission::Keyless,
    };
    let action_ctx = ActionCtx::new(ctx.clone(), repeat);
    let mut script_error = None;
    let path = cfg.path.clone();
    let sources = cfg.sources.clone();

    let options = LoadedConfig::entry_options();
    let mut context = cfg.callback_context();
    let step = cfg
        .runtime
        .step_with_context(&mut context, &options, |scope| {
            let ctx_value =
                super::host_userdata::action_context_userdata(scope, action_ctx.clone())?;
            let handler = handler.func.resolve(scope)?;
            let result: Result<(), ScriptError<'_>> = match invocation {
                HandlerInvocation::Standard(_) => scope.call_protected(handler, ctx_value)?,
                HandlerInvocation::Selector { item, query } => {
                    let item_table = scope.create_table()?;
                    item_table.set(scope, "label", item.label.clone())?;
                    item_table.set(scope, "sublabel", item.sublabel.clone())?;
                    item_table.set(scope, "data", item.data.fetch(scope)?)?;
                    scope.call_protected(handler, (ctx_value, item_table, query.to_string()))?
                }
            };
            if let Err(err) = result {
                script_error = Some(diagnostics::config_script_error(
                    path.as_deref(),
                    &sources,
                    scope,
                    &err,
                ));
            }
            Ok(())
        });

    if let Some(err) = script_error {
        action_ctx.invalidate();
        drop(action_ctx);
        cfg.synchronize_callbacks()?;
        return Err(err);
    }
    if let Err(error) = step {
        action_ctx.invalidate();
        drop(action_ctx);
        cfg.synchronize_callbacks()?;
        return Err(diagnostics::config_retained_error(cfg.path.clone(), &error));
    }
    let result = collect_handler_result(&action_ctx);
    drop(action_ctx);
    cfg.synchronize_callbacks()?;
    Ok(result)
}

/// Execute a handler closure and collect its queued effects.
pub fn execute_handler(
    cfg: &mut LoadedConfig,
    handler: &HandlerRef,
    ctx: &ModeCtx,
) -> Result<HandlerResult, Error> {
    execute_handler_with_permission(cfg, handler, ctx, ActionRepeatPermission::HeldKey)
}

/// Execute a handler closure with an explicit repeat permission policy.
pub fn execute_handler_with_permission(
    cfg: &mut LoadedConfig,
    handler: &HandlerRef,
    ctx: &ModeCtx,
    repeat: ActionRepeatPermission,
) -> Result<HandlerResult, Error> {
    execute_invocation(cfg, handler, ctx, HandlerInvocation::Standard(repeat))
}

/// Execute a selector handler closure with `(ctx, item, query)` arguments.
pub fn execute_selector_handler(
    cfg: &mut LoadedConfig,
    handler: &HandlerRef,
    ctx: &ModeCtx,
    item: &SelectorItem,
    query: &str,
) -> Result<HandlerResult, Error> {
    execute_invocation(
        cfg,
        handler,
        ctx,
        HandlerInvocation::Selector { item, query },
    )
}
