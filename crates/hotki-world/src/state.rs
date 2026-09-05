use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::RwLock;
use tokio::time::Instant as TokioInstant;

use crate::{
    Capabilities, DisplayFrame, DisplaysSnapshot, EventCursor, FocusChange, FocusSnapshot,
    WindowKey, WorldEvent, WorldSnapshotLite, WorldStatus, WorldView,
    events::{DEFAULT_EVENT_CAPACITY, EventHub as InternalHub},
};

pub(crate) struct WorldCore {
    pub(crate) state: Arc<WorldState>,
    pub(crate) hub: Arc<InternalHub>,
}

impl WorldCore {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(WorldState::default()),
            hub: Arc::new(InternalHub::new(DEFAULT_EVENT_CAPACITY)),
        })
    }
}

#[derive(Default, Clone)]
struct WorldStateData {
    snapshot: WorldSnapshotLite,
    capabilities: Capabilities,
    last_tick_ms: u64,
    current_poll_ms: u64,
}

#[derive(Default)]
pub(crate) struct WorldState {
    data: RwLock<WorldStateData>,
}

impl WorldState {
    pub(crate) fn snapshot(&self) -> WorldSnapshotLite {
        self.data.read().snapshot.clone()
    }

    pub(crate) fn status(&self) -> WorldStatus {
        let data = self.data.read();
        WorldStatus {
            windows_count: if data.snapshot.focused.is_some() {
                1
            } else {
                0
            },
            focused: data.snapshot.focused.as_ref().map(|focus| WindowKey {
                pid: focus.pid,
                id: focus.id,
            }),
            last_tick_ms: data.last_tick_ms,
            current_poll_ms: data.current_poll_ms,
            capabilities: data.capabilities,
        }
    }

    pub(crate) fn apply_poll_update(
        &self,
        update: WorldPollUpdate,
        last_tick_ms: u64,
        current_poll_ms: u64,
    ) -> WorldPollChanges {
        let mut data = self.data.write();

        let displays_changed = data.snapshot.displays != update.displays;
        if displays_changed {
            data.snapshot.displays = update.displays;
        }

        let focus_changed = if data.snapshot.focused != update.focus {
            Some(
                update
                    .focus
                    .clone()
                    .map_or(FocusChange::Cleared, FocusChange::Focused),
            )
        } else {
            None
        };
        data.snapshot.focused = update.focus;

        data.capabilities = update.capabilities;
        data.last_tick_ms = last_tick_ms;
        data.current_poll_ms = current_poll_ms;

        WorldPollChanges {
            displays_changed,
            focus_changed,
        }
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn set_focus(&self, focus: Option<FocusSnapshot>) -> Option<FocusChange> {
        let mut data = self.data.write();
        if data.snapshot.focused != focus {
            let change = focus
                .as_ref()
                .cloned()
                .map_or(FocusChange::Cleared, FocusChange::Focused);
            data.snapshot.focused = focus;
            Some(change)
        } else {
            None
        }
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn set_displays(&self, displays: DisplaysSnapshot) -> bool {
        let mut data = self.data.write();
        if data.snapshot.displays != displays {
            data.snapshot.displays = displays;
            true
        } else {
            false
        }
    }
}

pub(crate) struct WorldPollUpdate {
    pub(crate) focus: Option<FocusSnapshot>,
    pub(crate) displays: DisplaysSnapshot,
    pub(crate) capabilities: Capabilities,
}

pub(crate) struct WorldPollChanges {
    pub(crate) displays_changed: bool,
    pub(crate) focus_changed: Option<FocusChange>,
}

impl WorldPollChanges {
    pub(crate) fn publish(self, hub: &InternalHub) {
        if self.displays_changed {
            hub.publish(WorldEvent::DisplaysChanged);
        }
        if let Some(change) = self.focus_changed {
            hub.publish(WorldEvent::FocusChanged(change));
        }
    }
}

#[async_trait]
pub(crate) trait CoreWorldView {
    fn core(&self) -> &Arc<WorldCore>;

    fn resolve_application_impl(&self, app_name: &str) -> crate::ApplicationResolution;

    async fn refresh_impl(&self);
}

#[async_trait]
impl<T> WorldView for T
where
    T: CoreWorldView + Send + Sync,
{
    fn subscribe(&self) -> EventCursor {
        self.core().hub.subscribe()
    }

    async fn next_event_until(
        &self,
        cursor: &mut EventCursor,
        deadline: TokioInstant,
    ) -> Option<WorldEvent> {
        self.core().hub.next_event_until(cursor, deadline).await
    }

    fn snapshot(&self) -> WorldSnapshotLite {
        self.core().state.snapshot()
    }

    fn status(&self) -> WorldStatus {
        self.core().state.status()
    }

    fn resolve_application(&self, app_name: &str) -> crate::ApplicationResolution {
        self.resolve_application_impl(app_name)
    }

    async fn refresh(&self) {
        self.refresh_impl().await;
    }
}

pub(crate) fn display_frame(id: u32, x: f32, y: f32, width: f32, height: f32) -> DisplayFrame {
    DisplayFrame {
        id,
        x,
        y,
        width,
        height,
    }
}
