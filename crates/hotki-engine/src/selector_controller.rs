use std::{result, sync::Arc};

use config::runtime as dyn_engine;

use crate::{
    Engine, Result,
    runtime::mode_ctx,
    selector::{SelectorEvent, SelectorSelection, SelectorState},
};

/// Selector close request carrying only the data needed to run terminal
/// handlers.
#[derive(Debug)]
struct SelectorClose {
    /// Terminal selector action.
    terminal: SelectorTerminal,
    /// Selector configuration owning terminal handlers.
    config: dyn_engine::SelectorConfig,
    /// Mode context captured when the selector closed.
    ctx: dyn_engine::ModeCtx,
}

/// Terminal selector action.
#[derive(Debug)]
enum SelectorTerminal {
    /// User selected an item.
    Select(SelectorSelection),
    /// User canceled the selector.
    Cancel,
}

/// Input handling result for one selector key event.
enum SelectorInput {
    /// No selector is active.
    Inactive,
    /// Input was handled without a UI update.
    Consumed,
    /// Input changed selector state and produced a new snapshot.
    Update(hotki_protocol::SelectorSnapshot),
    /// Input closed the selector.
    Close(Box<SelectorClose>),
}

/// Controller for opening, updating, and closing selector UI state.
pub(crate) struct SelectorController<'a> {
    /// Engine that owns selector runtime state and notification channels.
    engine: &'a Engine,
}

impl<'a> SelectorController<'a> {
    /// Construct a controller for an engine.
    pub(crate) fn new(engine: &'a Engine) -> Self {
        Self { engine }
    }

    /// Resolve selector items, install selector state, and publish the initial
    /// snapshot.
    pub(crate) async fn open(
        &self,
        config: dyn_engine::SelectorConfig,
        ctx: dyn_engine::ModeCtx,
    ) -> Result<bool> {
        let items = {
            let mut cfg_guard = self.engine.config.lock().await;
            let Some(cfg) = cfg_guard.as_mut() else {
                tracing::trace!("No dynamic config loaded; ignoring selector");
                return Ok(false);
            };
            match cfg.resolve_selector_items(&config, &ctx) {
                Ok(items) => items,
                Err(err) => {
                    self.engine.notifier.send_error("Selector", err.pretty())?;
                    Vec::new()
                }
            }
        };

        let snapshot = {
            let notify = self.engine.selector_notify.clone();
            let notify_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || notify.notify_one());
            let mut rt = self.engine.runtime.lock().await;
            let prev_hud_visible = rt.hud_visible;
            rt.hud_visible = false;
            let mut selector = SelectorState::new(
                config,
                items,
                notify_cb,
                prev_hud_visible,
                ctx.window.clone(),
            );
            let _changed_ignored = selector.tick();
            let snapshot = selector.snapshot();
            rt.selector = Some(selector);
            snapshot
        };

        self.engine
            .notifier
            .try_send_ui(hotki_protocol::MsgToUI::SelectorUpdate(snapshot))?;
        Ok(true)
    }

    /// Route one key event to an active selector, returning true if consumed.
    pub(crate) async fn handle_input(
        &self,
        chord: &mac_keycode::Chord,
        identifier: &str,
        focus: &Option<hotki_protocol::FocusSnapshot>,
    ) -> Result<bool> {
        match self.selector_input(chord).await {
            SelectorInput::Inactive => Ok(false),
            SelectorInput::Consumed => Ok(true),
            SelectorInput::Update(snapshot) => {
                self.engine
                    .notifier
                    .try_send_ui(hotki_protocol::MsgToUI::SelectorUpdate(snapshot))?;
                Ok(true)
            }
            SelectorInput::Close(close) => {
                self.complete_close(identifier, focus, *close).await?;
                Ok(true)
            }
        }
    }

    /// Apply one key event to the active selector state.
    async fn selector_input(&self, chord: &mac_keycode::Chord) -> SelectorInput {
        let mut rt = self.engine.runtime.lock().await;
        let Some(mut selector) = rt.selector.take() else {
            return SelectorInput::Inactive;
        };

        let event = selector.handle_key_down(chord);
        match event {
            SelectorEvent::Update => {
                let _changed_ignored = selector.tick();
                let snapshot = selector.snapshot();
                rt.selector = Some(selector);
                SelectorInput::Update(snapshot)
            }
            SelectorEvent::Select(selection) => {
                close_selector(&mut rt, selector, SelectorTerminal::Select(selection))
            }
            SelectorEvent::Cancel => close_selector(&mut rt, selector, SelectorTerminal::Cancel),
            SelectorEvent::None => {
                rt.selector = Some(selector);
                SelectorInput::Consumed
            }
        }
    }

    /// Publish close UI and execute the configured terminal handler.
    async fn complete_close(
        &self,
        identifier: &str,
        focus: &Option<hotki_protocol::FocusSnapshot>,
        close: SelectorClose,
    ) -> Result<()> {
        self.engine
            .notifier
            .try_send_ui(hotki_protocol::MsgToUI::SelectorHide)?;

        let result = {
            let mut cfg_guard = self.engine.config.lock().await;
            cfg_guard
                .as_mut()
                .map(|cfg| execute_selector_close(cfg, &close))
        };

        match result {
            Some(Ok(result)) => {
                let _outcome_ignored = self
                    .engine
                    .apply_effects(identifier, result.effects, close.ctx)
                    .await?;
            }
            Some(Err(err)) => {
                self.engine.notifier.send_error("Selector", err.pretty())?;
            }
            None => tracing::trace!("No dynamic config loaded; ignoring selector close"),
        }
        self.engine.rebind_and_refresh(focus).await
    }
}

/// Tear down selector state and package the terminal close request.
fn close_selector(
    rt: &mut crate::runtime::RuntimeState,
    selector: SelectorState,
    terminal: SelectorTerminal,
) -> SelectorInput {
    rt.hud_visible = selector.prev_hud_visible;
    SelectorInput::Close(Box::new(SelectorClose {
        terminal,
        ctx: mode_ctx(&selector.window, rt.hud_visible, rt.depth()),
        config: selector.config,
    }))
}

/// Execute the close handler described by a terminal selector event.
fn execute_selector_close(
    cfg: &mut dyn_engine::ConfigRuntime,
    close: &SelectorClose,
) -> result::Result<dyn_engine::HandlerResult, config::Error> {
    match &close.terminal {
        SelectorTerminal::Select(selection) => cfg.execute_selector_selection(
            &close.config,
            &close.ctx,
            &selection.item,
            &selection.query,
        ),
        SelectorTerminal::Cancel => match cfg.execute_selector_cancel(&close.config, &close.ctx)? {
            Some(result) => Ok(result),
            None => Ok(selector_noop_result()),
        },
    }
}

/// Empty handler result used when a selector terminal action has no handler
/// work.
fn selector_noop_result() -> dyn_engine::HandlerResult {
    dyn_engine::HandlerResult {
        effects: Vec::new(),
        stay: true,
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use hotki_protocol::MsgToUI;

    use super::*;
    use crate::{deps::MockHotkeyApi, test_support::write_test_config};

    async fn close_selector_case(remove_config: bool) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        let engine = Engine::build(
            Arc::new(MockHotkeyApi::new()),
            tx,
            false,
            false,
            Arc::new(hotki_world::TestWorld::new()),
        );
        let path = write_test_config(
            r#"
            return function(menu)
                menu:bind("a", "pick", function(ctx)
                    ctx:select({
                        items = { "Alpha" },
                        on_select = function() end,
                        on_cancel = function() error("close callback failed") end,
                    })
                end)
            end
        "#,
        );
        engine
            .set_config_path(path.clone())
            .await
            .expect("install config");
        fs::remove_file(path).expect("remove test config");
        let id = engine
            .resolve_id_for_ident("a")
            .await
            .expect("selector binding");
        engine
            .dispatch(id, mac_hotkey::EventKind::KeyDown, false)
            .await
            .expect("open selector");
        while rx.try_recv().is_ok() {}
        let retained_config = if remove_config {
            engine.config.lock().await.take()
        } else {
            None
        };

        tokio::time::timeout(
            Duration::from_secs(2),
            SelectorController::new(&engine).handle_input(
                &mac_keycode::Chord::parse("escape").expect("escape"),
                "escape",
                &None,
            ),
        )
        .await
        .expect("selector close must release config lock")
        .expect("close selector");

        assert!(matches!(rx.try_recv(), Ok(MsgToUI::SelectorHide)));
        if !remove_config {
            assert!(
                matches!(rx.try_recv(), Ok(MsgToUI::Notify { title, text, .. })
                if title == "Selector" && text.contains("close callback failed"))
            );
        }
        assert!(matches!(rx.try_recv(), Ok(MsgToUI::HudUpdate { .. })));
        assert!(engine.runtime.lock().await.selector.is_none());
        drop(retained_config);
    }

    #[tokio::test]
    async fn selector_close_without_config_finishes_refresh() {
        close_selector_case(true).await;
    }

    #[tokio::test]
    async fn selector_callback_error_reports_then_refreshes() {
        close_selector_case(false).await;
    }
}
