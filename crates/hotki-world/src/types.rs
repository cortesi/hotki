use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::time::Instant as TokioInstant;

use crate::{Capabilities, EventCursor, FocusSnapshot, WorldSnapshotLite};

/// Result of resolving one exact running application name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplicationResolution {
    /// Exactly one running process has the requested localized name.
    Found(i32),
    /// No running process has the requested localized name.
    NotRunning,
    /// Multiple distinct running processes have the requested localized name.
    Ambiguous(usize),
}

/// Minimal running-application record used by platform and deterministic
/// worlds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunningApplication {
    pub(crate) name: Option<String>,
    pub(crate) pid: i32,
    pub(crate) terminated: bool,
}

/// Resolve an exact localized name from a running-application snapshot.
pub(crate) fn resolve_application(
    applications: &[RunningApplication],
    app_name: &str,
) -> ApplicationResolution {
    let mut pids: Vec<_> = applications
        .iter()
        .filter(|application| {
            !application.terminated
                && application.pid > 0
                && application.name.as_deref() == Some(app_name)
        })
        .map(|application| application.pid)
        .collect();
    pids.sort_unstable();
    pids.dedup();

    match pids.as_slice() {
        [] => ApplicationResolution::NotRunning,
        [pid] => ApplicationResolution::Found(*pid),
        pids => ApplicationResolution::Ambiguous(pids.len()),
    }
}

/// Unique key for a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WindowKey {
    /// Process identifier that owns the window.
    pub pid: i32,
    /// Window identifier (opaque, best-effort).
    pub id: u32,
}

/// Subscribe to world events together with the current focused snapshot, if
/// any.
pub fn subscribe_with_snapshot(world: &dyn WorldView) -> (EventCursor, Option<FocusSnapshot>) {
    let cursor = world.subscribe();
    let focus = world.snapshot().focused;
    (cursor, focus)
}

/// Complete focus transition carried by each focus event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FocusChange {
    /// A window became focused or its focused snapshot changed.
    Focused(FocusSnapshot),
    /// No window is focused.
    Cleared,
}

/// World events stream payloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorldEvent {
    /// The focused window changed, including best-effort context.
    FocusChanged(FocusChange),
    /// Display geometry snapshot changed.
    DisplaysChanged,
}

/// Diagnostic snapshot of world internals.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldStatus {
    /// Number of windows currently tracked.
    pub windows_count: usize,
    /// Key of the currently focused window, if any.
    pub focused: Option<WindowKey>,
    /// Last polling duration in milliseconds.
    pub last_tick_ms: u64,
    /// Current polling interval in milliseconds.
    pub current_poll_ms: u64,
    /// Capability snapshot.
    pub capabilities: Capabilities,
}

/// Configuration for the world service.
#[derive(Clone, Debug)]
pub struct WorldCfg {
    /// Minimum poll interval in milliseconds.
    pub poll_ms_min: u64,
    /// Maximum poll interval in milliseconds.
    pub poll_ms_max: u64,
}

impl Default for WorldCfg {
    fn default() -> Self {
        Self {
            poll_ms_min: 200,
            poll_ms_max: 500,
        }
    }
}

/// Read-only interface exposed by the world service.
#[async_trait]
pub trait WorldView: Send + Sync {
    /// Subscribe to live [`WorldEvent`] updates.
    fn subscribe(&self) -> EventCursor;

    /// Await the next event for the given cursor until the deadline expires.
    async fn next_event_until(
        &self,
        cursor: &mut EventCursor,
        deadline: TokioInstant,
    ) -> Option<WorldEvent>;

    /// Retrieve the latest world snapshot (focus + displays).
    fn snapshot(&self) -> WorldSnapshotLite;

    /// Fetch comprehensive world status diagnostics.
    fn status(&self) -> WorldStatus;

    /// Resolve one exact AppKit localized name to a running process.
    fn resolve_application(&self, app_name: &str) -> ApplicationResolution;

    /// Wait until a refresh begun after this call has updated the world state.
    async fn refresh(&self);
}
