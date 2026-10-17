//! Inspect raw egui input events for Hotki input debugging.

use eframe::egui::{self, Event, Modifiers, Panel, RichText, ScrollArea};

fn main() {
    println!("Starting Key Input Dumper...");

    let options = eframe::NativeOptions::default();

    if let Err(err) = eframe::run_native(
        "Key Input Dumper",
        options,
        Box::new(|_cc| Ok(Box::new(DumpInput::default()))),
    ) {
        eprintln!("Error running GUI: {err}");
    }
}

/// State for the egui input dumping window.
#[derive(Default)]
struct DumpInput {
    /// Captured event log strings.
    events: Vec<String>,
    /// Buffer for single-line text input field.
    text: String,
    /// Whether mouse events should be included in the log.
    show_mouse_events: bool,
}

impl eframe::App for DumpInput {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Top toolbar: title, input, modifiers, clear button
        Panel::top("top_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Key Input Dumper");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Clear").clicked() {
                        self.events.clear();
                        self.text.clear();
                    }
                });
            });

            ui.separator();

            ui.horizontal(|ui| {
                ui.label("Type here:");
                let response = ui.text_edit_singleline(&mut self.text);
                response.request_focus();
                ui.separator();
                ui.checkbox(&mut self.show_mouse_events, "Show Mouse Events");
            });

            // Capture keyboard modifiers from context
            let mods = ctx.input(|i| i.modifiers);
            let mod_str = format!(
                "Modifiers: Cmd={}, Ctrl={}, Alt={}, Shift={}",
                mods.command, mods.ctrl, mods.alt, mods.shift
            );
            ui.label(mod_str);
        });

        // Capture and store input events
        ctx.input(|i| {
            for event in &i.events {
                match event {
                    Event::Key {
                        key,
                        physical_key,
                        pressed,
                        repeat,
                        modifiers,
                    } => {
                        let mut s = format!(
                            "{}: {}",
                            if *pressed { "KeyDown" } else { "KeyUp" },
                            key.symbol_or_name()
                        );

                        if let Some(pk) = physical_key
                            && *pk != *key
                        {
                            s.push_str(&format!(" | phys={}", pk.symbol_or_name()));
                        }

                        if *pressed && *repeat {
                            s.push_str(" | repeat");
                        }

                        s.push_str(&format!(" | mods={}", format_modifiers(*modifiers)));

                        if s.len() < 200 {
                            self.events.push(s);
                        }
                    }
                    Event::Text(t) => {
                        let escaped = escape_for_log(t);
                        let s = format!("Text: '{}' (len={})", escaped, t.chars().count());
                        if s.len() < 200 {
                            self.events.push(s);
                        }
                    }
                    Event::Paste(t) => {
                        let escaped = escape_for_log(t);
                        let s = format!("Paste: '{}' (len={})", escaped, t.chars().count());
                        if s.len() < 200 {
                            self.events.push(s);
                        }
                    }
                    Event::Copy => {
                        self.events.push("Copy".to_string());
                    }
                    Event::Cut => {
                        self.events.push("Cut".to_string());
                    }
                    other => {
                        // Optionally filter out mouse/pointer related events
                        let is_mouse_event = matches!(
                            other,
                            Event::PointerMoved(_)
                                | Event::MouseMoved(_)
                                | Event::PointerButton { .. }
                                | Event::PointerGone
                                | Event::MouseWheel { .. }
                                | Event::Zoom(_)
                        );

                        if self.show_mouse_events || !is_mouse_event {
                            let event_str = format!("{:?}", other);
                            if event_str.len() < 200 {
                                self.events.push(event_str);
                            }
                        }
                    }
                }
            }
        });

        // Main area: fills the remaining space with a scrolling log
        ui.label(RichText::new("Recent events").strong());
        ui.add_space(4.0);
        ScrollArea::vertical()
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for event in &self.events {
                    ui.monospace(event);
                }
            });

        // Keep events list bounded
        if self.events.len() > 500 {
            let drain = self.events.len().saturating_sub(400);
            self.events.drain(0..drain);
        }
    }
}

/// Format modifiers into a compact human-readable string.
fn format_modifiers(mods: Modifiers) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(4);
    if mods.command {
        parts.push("Cmd");
    }
    if mods.ctrl {
        parts.push("Ctrl");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join("+")
    }
}

/// Escape control and quote characters for readable display logging.
fn escape_for_log(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\'' => out.push_str("\\'"),
            _ => out.push(ch),
        }
    }
    out
}
