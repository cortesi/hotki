use egui::{AsIdSalt, Context, Pos2, Vec2, ViewportBuilder, ViewportCommand, ViewportId};

use crate::display::DisplayMetrics;

/// Shared display metrics cache used by overlay windows and window collections.
#[derive(Debug, Clone, Default)]
pub struct OverlayMetrics {
    /// Cached display snapshot used for geometry decisions.
    display: DisplayMetrics,
}

impl OverlayMetrics {
    /// Access the cached display metrics.
    pub fn display(&self) -> &DisplayMetrics {
        &self.display
    }

    /// Replace the cached display metrics and return true when the active frame
    /// changed.
    pub fn set_display_metrics(&mut self, metrics: DisplayMetrics) -> bool {
        let changed = self.display.active_frame() != metrics.active_frame();
        self.display = metrics;
        changed
    }
}

/// Shared viewport state for a single overlay window.
#[derive(Debug, Clone)]
pub struct OverlayWindow {
    /// Stable viewport identifier for this overlay window.
    id: ViewportId,
    /// Cached display snapshot shared with the owner window/widget.
    metrics: OverlayMetrics,
    /// Last known outer position applied to the viewport.
    last_pos: Option<Pos2>,
    /// Last known inner size applied to the viewport.
    last_size: Option<Vec2>,
    /// Whether a hide has sent `Visible(false)` since the last show. egui
    /// applies the commands of a frame after the viewport's builder, so a show
    /// in the frame of a hide must send `Visible(true)` after it.
    hidden: bool,
}

impl OverlayWindow {
    /// Create a new overlay window with a stable viewport id.
    pub fn new(id: impl AsIdSalt) -> Self {
        Self {
            id: ViewportId::from_hash_of(id),
            metrics: OverlayMetrics::default(),
            last_pos: None,
            last_size: None,
            hidden: false,
        }
    }

    /// Return the viewport identifier.
    pub fn id(&self) -> ViewportId {
        self.id
    }

    /// Access the cached display metrics.
    pub fn display(&self) -> &DisplayMetrics {
        self.metrics.display()
    }

    /// Reset cached geometry so the next render recomputes placement.
    pub fn reset_geometry(&mut self) {
        self.last_pos = None;
        self.last_size = None;
    }

    /// Hide the viewport immediately.
    pub fn hide(&mut self, ctx: &Context) {
        self.reset_geometry();
        self.hidden = true;
        ctx.send_viewport_cmd_to(self.id, ViewportCommand::Visible(false));
    }

    /// Update cached display metrics and return true when the active frame
    /// changed.
    pub fn set_display_metrics(&mut self, metrics: DisplayMetrics) -> bool {
        let changed = self.metrics.set_display_metrics(metrics);
        if changed {
            self.last_pos = None;
        }
        changed
    }

    /// Keep the cached viewport geometry in sync with the desired geometry, and
    /// show the window again after a hide.
    pub fn sync_builder(
        &mut self,
        ctx: &Context,
        mut builder: ViewportBuilder,
        pos: Pos2,
        size: Vec2,
    ) -> ViewportBuilder {
        if self.hidden {
            self.hidden = false;
            ctx.send_viewport_cmd_to(self.id, ViewportCommand::Visible(true));
        }
        if self.last_pos != Some(pos) {
            ctx.send_viewport_cmd_to(self.id, ViewportCommand::OuterPosition(pos));
        }
        if self.last_pos.is_none() {
            builder = builder.with_position(pos);
        }
        if self.last_size != Some(size) {
            ctx.send_viewport_cmd_to(self.id, ViewportCommand::InnerSize(size));
        }
        builder
    }

    /// Record the most recently applied geometry.
    pub fn record_geometry(&mut self, pos: Pos2, size: Vec2) {
        self.last_pos = Some(pos);
        self.last_size = Some(size);
    }
}

#[cfg(test)]
mod tests {
    use egui::{Context, RawInput, ViewportBuilder, ViewportCommand, pos2, vec2};

    use super::OverlayWindow;

    /// Run one frame and return the commands sent to `window`'s viewport.
    fn frame_commands(
        ctx: &Context,
        window: &mut OverlayWindow,
        mut frame: impl FnMut(&Context, &mut OverlayWindow),
    ) -> Vec<ViewportCommand> {
        let id = window.id();
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            frame(ui.ctx(), window);
            // Show the viewport, so that the frame reports its commands.
            ui.ctx()
                .show_viewport_deferred(id, ViewportBuilder::default(), |_, _| {});
        });
        // No renderer applies the font atlas of the frame.
        output.textures_delta.clear();
        output
            .viewport_output
            .get(&id)
            .map(|viewport| viewport.commands.clone())
            .unwrap_or_default()
    }

    #[test]
    fn show_in_the_frame_of_a_hide_ends_visible() {
        let ctx = Context::default();
        ctx.set_embed_viewports(false);
        let mut window = OverlayWindow::new("overlay_test");
        let commands = frame_commands(&ctx, &mut window, |ctx, window| {
            window.hide(ctx);
            window.sync_builder(
                ctx,
                ViewportBuilder::default(),
                pos2(1.0, 2.0),
                vec2(3.0, 4.0),
            );
        });
        let visibility = commands
            .iter()
            .filter_map(|command| match command {
                ViewportCommand::Visible(visible) => Some(*visible),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(visibility, vec![false, true]);

        let commands = frame_commands(&ctx, &mut window, |ctx, window| {
            window.sync_builder(
                ctx,
                ViewportBuilder::default(),
                pos2(1.0, 2.0),
                vec2(3.0, 4.0),
            );
        });
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Visible(_))),
            "a shown window sends no visibility command"
        );
    }
}
