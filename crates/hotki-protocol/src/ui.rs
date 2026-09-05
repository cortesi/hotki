use mac_keycode::Chord;
use serde::{Deserialize, Serialize};

use crate::{display::DisplaysSnapshot, focus::FocusSnapshot, style::Style};

/// One HUD row entry produced by server-side rendering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HudRow {
    /// Key chord that triggers the binding.
    pub chord: Chord,
    /// Human-readable description.
    pub desc: String,
    /// True when the binding enters a child mode.
    pub is_mode: bool,
    /// True when the binding declares stay-in-mode behavior.
    pub stay: bool,
}

/// HUD snapshot pushed from the server to the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HudState {
    /// Whether the HUD should be visible.
    pub visible: bool,
    /// Rows to display.
    pub rows: Vec<HudRow>,
    /// Current stack depth (root = 0).
    pub depth: usize,
    /// Mode titles from root→current (excluding the synthetic root frame).
    pub breadcrumbs: Vec<String>,
    /// Effective computed style (HUD + notifications + selector).
    pub style: Style,
    /// True when capture-all mode is active.
    pub capture: bool,
}

/// One selector item entry produced by server-side fuzzy matching.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SelectorItemSnapshot {
    /// Primary text displayed in the list.
    pub label: String,
    /// Optional secondary text displayed alongside the label.
    pub sublabel: Option<String>,
    /// Codepoint indices in `label` to highlight.
    pub label_match_indices: Vec<u32>,
}

/// Selector snapshot pushed from the server to the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SelectorSnapshot {
    /// Title shown in the selector header.
    pub title: String,
    /// Placeholder shown when the query is empty.
    pub placeholder: String,
    /// Current query text.
    pub query: String,
    /// Visible items for the selector.
    pub items: Vec<SelectorItemSnapshot>,
    /// Index of the selected item within `items`.
    pub selected: usize,
    /// Total matched item count.
    pub total_matches: usize,
}

/// Three-state toggle used for boolean-like actions.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Toggle {
    /// Set the option to enabled/on.
    On,
    /// Set the option to disabled/off.
    Off,
    /// Flip the current option state.
    Toggle,
}

/// Notification kinds supported by the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyKind {
    /// Informational notification.
    Info,
    /// Warning notification.
    Warn,
    /// Error notification.
    Error,
    /// Success/affirmation notification.
    Success,
    /// Ignore output; produce no notification.
    Ignore,
}

/// Streamed world events from the server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorldStreamMsg {
    /// Focus changed to the provided context. `None` when no focused window.
    FocusChanged(Option<FocusSnapshot>),
}

/// Messages sent from the server to UI clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MsgToUI {
    /// Physical press state for one visible stay-binding HUD row.
    HudKeyState {
        /// Chord identifying the HUD row.
        chord: Chord,
        /// True on initial key down and false on matching key up.
        pressed: bool,
    },
    /// HUD update containing the fully rendered state.
    HudUpdate {
        /// HUD state snapshot.
        hud: Box<HudState>,
        /// Display geometry snapshot for UI placement.
        displays: DisplaysSnapshot,
    },
    /// Show/update selector popup.
    SelectorUpdate(SelectorSnapshot),
    /// Hide selector popup.
    SelectorHide,
    /// Notification request for the UI.
    Notify {
        /// Notification kind (controls styling/severity).
        kind: NotifyKind,
        /// Notification title text.
        title: String,
        /// Notification body text.
        text: String,
    },
    /// Clear notifications request for the UI.
    ClearNotifications,
    /// Control the main window visibility.
    ShowMainWindow(Toggle),
    /// Streaming log message from the server.
    Log {
        /// Log level string (e.g., "info").
        level: String,
        /// Log target/module.
        target: String,
        /// Rendered log message fields.
        message: String,
    },
    /// Server→client heartbeat carrying current physical-input health.
    Heartbeat(crate::Heartbeat),
    /// World service streaming event.
    World(WorldStreamMsg),
}

/// Delivery policy shared by client and UI queues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryClass {
    /// Retain the message in the ordered lane.
    Ordered,
    /// Drop the log if the ordered lane has no capacity.
    DroppableLog,
    /// Replace the pending snapshot with the same key.
    Snapshot(SnapshotKey),
}

/// Identity of a replaceable protocol snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKey {
    /// HUD content and display geometry.
    Hud,
    /// Selector contents or hidden state.
    Selector,
    /// Server heartbeat and input health.
    Heartbeat,
    /// Current world state.
    World,
}

impl MsgToUI {
    /// Return this message's queue delivery policy without changing its wire
    /// format.
    pub fn delivery_class(&self) -> DeliveryClass {
        match self {
            Self::HudUpdate { .. } => DeliveryClass::Snapshot(SnapshotKey::Hud),
            Self::SelectorUpdate(_) | Self::SelectorHide => {
                DeliveryClass::Snapshot(SnapshotKey::Selector)
            }
            Self::Heartbeat(_) => DeliveryClass::Snapshot(SnapshotKey::Heartbeat),
            Self::World(_) => DeliveryClass::Snapshot(SnapshotKey::World),
            Self::Log { .. } => DeliveryClass::DroppableLog,
            Self::HudKeyState { .. }
            | Self::Notify { .. }
            | Self::ClearNotifications
            | Self::ShowMainWindow(_) => DeliveryClass::Ordered,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_has_a_delivery_class() {
        let cases = [
            (
                MsgToUI::HudKeyState {
                    chord: Chord::parse("a").expect("test chord"),
                    pressed: true,
                },
                DeliveryClass::Ordered,
            ),
            (
                MsgToUI::HudUpdate {
                    hud: Box::new(HudState {
                        visible: false,
                        rows: Vec::new(),
                        depth: 0,
                        breadcrumbs: Vec::new(),
                        style: Style::default(),
                        capture: false,
                    }),
                    displays: DisplaysSnapshot::default(),
                },
                DeliveryClass::Snapshot(SnapshotKey::Hud),
            ),
            (
                MsgToUI::SelectorUpdate(SelectorSnapshot {
                    title: String::new(),
                    placeholder: String::new(),
                    query: String::new(),
                    items: Vec::new(),
                    selected: 0,
                    total_matches: 0,
                }),
                DeliveryClass::Snapshot(SnapshotKey::Selector),
            ),
            (
                MsgToUI::SelectorHide,
                DeliveryClass::Snapshot(SnapshotKey::Selector),
            ),
            (
                MsgToUI::Notify {
                    kind: NotifyKind::Info,
                    title: String::new(),
                    text: String::new(),
                },
                DeliveryClass::Ordered,
            ),
            (MsgToUI::ClearNotifications, DeliveryClass::Ordered),
            (MsgToUI::ShowMainWindow(Toggle::On), DeliveryClass::Ordered),
            (
                MsgToUI::Log {
                    level: String::new(),
                    target: String::new(),
                    message: String::new(),
                },
                DeliveryClass::DroppableLog,
            ),
            (
                MsgToUI::Heartbeat(crate::Heartbeat::new(0, crate::InputHealth::default())),
                DeliveryClass::Snapshot(SnapshotKey::Heartbeat),
            ),
            (
                MsgToUI::World(WorldStreamMsg::FocusChanged(None)),
                DeliveryClass::Snapshot(SnapshotKey::World),
            ),
        ];
        for (message, expected) in cases {
            assert_eq!(message.delivery_class(), expected, "{message:?}");
        }
    }
}
