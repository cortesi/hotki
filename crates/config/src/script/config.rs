use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use ruau::{
    session::Runtime,
    vm::{CallOptions, Limits, RuntimeError, Scope, ScriptError},
};

use super::{
    ModeRef,
    callback::{CallbackContext, CallbackRegistry, SharedCallbackRegistry},
    diagnostics,
    util::lock_unpoisoned,
};
use crate::{Error, Style, StyleProvenance};

/// Gas budget for each dynamic config entrypoint.
pub const SCRIPT_GAS_LIMIT: u64 = 4_000_000;

/// Heap budget for the retained dynamic config VM.
pub const SCRIPT_MEMORY_LIMIT: usize = 32 * 1024 * 1024;

/// Shared loaded sources used for error excerpts.
pub type SourceMap = Arc<Mutex<HashMap<PathBuf, Arc<str>>>>;

/// A loaded Luau configuration consisting of a root mode plus the runtime.
pub struct LoadedConfig {
    /// Root mode renderer returned by the entry module.
    pub(crate) root: ModeRef,
    /// Resolved base style loaded from the embedded default and optional
    /// sibling override.
    pub(crate) base_style: Style,
    /// Source of the resolved base style.
    pub(crate) style_provenance: StyleProvenance,
    /// Retained Ruau runtime used for later renders and handler execution.
    pub(crate) runtime: Runtime,
    /// Callback promotion and deferred-release registry.
    pub(super) callbacks: SharedCallbackRegistry,
    /// Filesystem origin path for the loaded config.
    pub(crate) path: PathBuf,
    /// Cached source text for excerpts and diagnostics.
    pub(crate) sources: SourceMap,
    /// Number of checked behavior modules, including the entry module.
    pub(crate) module_count: usize,
    /// Gas spent evaluating the entry module.
    pub(crate) entry_gas: u64,
    /// Gas spent by the initial root validation render.
    pub(crate) validation_gas: u64,
}

impl LoadedConfig {
    /// Root mode closure for this config.
    #[cfg(test)]
    pub(crate) fn root(&self) -> ModeRef {
        self.root.clone()
    }

    /// Return the resolved base style.
    #[cfg(test)]
    pub(crate) fn base_style(&self) -> Style {
        self.base_style.clone()
    }

    /// Return the resolved style and its provenance.
    pub(crate) fn resolved_style(&self) -> crate::ResolvedStyle {
        crate::ResolvedStyle {
            style: self.base_style.clone(),
            provenance: self.style_provenance.clone(),
        }
    }

    /// Return cached source text for a known filesystem path.
    pub(crate) fn source_for(&self, path: &PathBuf) -> Option<Arc<str>> {
        lock_unpoisoned(&self.sources).get(path).cloned()
    }

    /// Number of behavior modules validated for this config.
    pub(crate) const fn module_count(&self) -> usize {
        self.module_count
    }

    /// Return entry gas, validation gas, and retained heap for load
    /// diagnostics.
    pub(crate) fn load_metrics(&self) -> (u64, u64, usize) {
        (
            self.entry_gas,
            self.validation_gas,
            self.runtime.heap_used_bytes(),
        )
    }

    /// Return the per-entrypoint execution limits.
    pub(crate) fn entry_limits() -> Limits {
        Limits::metered(SCRIPT_GAS_LIMIT, SCRIPT_MEMORY_LIMIT)
    }

    /// Build complete options for one config entrypoint.
    pub(crate) fn entry_options() -> CallOptions {
        CallOptions::new().limits(Self::entry_limits())
    }

    /// Build the borrowed callback context for one config entrypoint.
    pub(crate) fn callback_context(&self) -> CallbackContext {
        CallbackContext::new(Arc::clone(&self.callbacks))
    }

    /// Promote newly stashed callbacks and release callbacks whose last owner
    /// dropped.
    pub(crate) fn synchronize_callbacks(&mut self) -> Result<(), Error> {
        CallbackRegistry::synchronize(&self.callbacks, &mut self.runtime)
            .map_err(|error| diagnostics::config_retained_error(&self.path, &error))
    }

    /// Execute one dynamic config entrypoint closure inside a managed Ruau
    /// scope.
    ///
    /// Manages entry limits, borrowed callback context, script error
    /// formatting, callback synchronization, and strict error ordering.
    pub(crate) fn run_entry<T>(
        &mut self,
        f: impl for<'s> FnOnce(&Scope<'s>) -> Result<Result<T, ScriptError<'s>>, RuntimeError>,
    ) -> Result<T, Error> {
        let options = Self::entry_options();
        let mut context = self.callback_context();
        let mut script_error = None;
        let mut value = None;
        let path = self.path.clone();
        let sources = Arc::clone(&self.sources);

        let step = self
            .runtime
            .step_with_context(&mut context, &options, |scope| {
                match f(scope)? {
                    Ok(val) => {
                        value = Some(val);
                    }
                    Err(err) => {
                        script_error = Some(diagnostics::config_script_error(
                            &path, &sources, scope, &err,
                        ));
                    }
                }
                Ok(())
            });

        let sync_result = self.synchronize_callbacks();

        if let Some(err) = script_error {
            return Err(err);
        }
        if let Err(err) = step {
            return Err(diagnostics::config_retained_error(&self.path, &err));
        }
        sync_result?;

        Ok(value.expect("entry produced value"))
    }

    /// Allocate the callback registry used while loading a config.
    pub(super) fn callback_registry() -> SharedCallbackRegistry {
        Arc::new(Mutex::new(CallbackRegistry::default()))
    }
}

impl Drop for LoadedConfig {
    fn drop(&mut self) {
        drop(CallbackRegistry::synchronize(
            &self.callbacks,
            &mut self.runtime,
        ));
        self.runtime.invalidate();
    }
}
