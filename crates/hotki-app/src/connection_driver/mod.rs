use std::{collections::VecDeque, fmt::Write as _, path::PathBuf, pin::Pin};

use egui::Context;
use hotki_protocol::{NotifyKind, ipc::heartbeat, rpc::InjectKind};
use hotki_server::{Client, Connection, Result as ServerResult, SpawnOptions};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Duration, Instant as TokioInstant, Sleep, sleep},
};
use tracing::{debug, error, info, warn};

use crate::{
    app::{UiCommand, UiEvent},
    health::{InputProjection, RuntimeHealth, RuntimePhase, secure_input_detail},
    logs,
    permissions::{PermissionsStatus, check_permissions},
    runtime::ControlMsg,
    ui_delivery::{UiDeliveryOutcome, UiDeliveryTx},
};

/// Drives the MRPC connection for the UI: connect, process events, and apply
/// config/overrides.
pub struct ConnectionDriver {
    /// Path to the on-disk Hotki config.
    config_path: PathBuf,
    /// Optional log filter for any auto-spawned server process.
    server_log_filter: Option<String>,
    /// Sender for UI-thread events.
    tx_keys: UiDeliveryTx,
    /// Egui context used for repaint and root-viewport commands.
    egui_ctx: Context,
    /// Receiver of control messages from tray/UI.
    rx_ctrl: mpsc::UnboundedReceiver<ControlMsg>,
    /// Whether the auto-spawned server should observe physical keyboard events.
    server_event_tap_enabled: bool,
    /// Whether to log periodic world snapshots.
    dumpworld: bool,
    /// Complete app/runtime health published atomically to every UI surface.
    health: RuntimeHealth,
    /// Deterministic permission state supplied by devtools, when active.
    permission_override: Option<PermissionsStatus>,
    /// Server-bound controls received before a connection is ready.
    pending_controls: VecDeque<ControlMsg>,
    /// Whether this app session already warned for the current active
    /// observation run.
    secure_input_warning_sent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Result of processing a control message.
enum ControlOutcome {
    /// Continue connecting or driving events.
    Continue,
    /// Retry the server connection.
    RetryConnect,
    /// Pause an in-flight connection until required permissions are granted.
    PauseConnect,
    /// Stop the current driver loop.
    Stop,
}

impl ConnectionDriver {
    /// Construct a new driver with channels and initial config.
    pub(crate) fn new(
        config_path: PathBuf,
        server_log_filter: Option<String>,
        tx_keys: UiDeliveryTx,
        egui_ctx: Context,
        rx_ctrl: mpsc::UnboundedReceiver<ControlMsg>,
        server_event_tap_enabled: bool,
        dumpworld: bool,
    ) -> Self {
        let permissions = check_permissions();
        let mut health = RuntimeHealth::connecting(config_path.clone());
        health.permissions = permissions;
        let driver = Self {
            config_path,
            server_log_filter,
            tx_keys,
            egui_ctx,
            rx_ctrl,
            server_event_tap_enabled,
            dumpworld,
            health,
            permission_override: None,
            pending_controls: VecDeque::new(),
            secure_input_warning_sent: false,
        };
        driver.publish_health();
        driver
    }

    /// Forward a UI event and immediately request a repaint.
    fn emit(&self, event: UiEvent) {
        self.egui_ctx.request_repaint();
        match self.tx_keys.send(event) {
            Ok(UiDeliveryOutcome::Queued) => {}
            Ok(UiDeliveryOutcome::Coalesced) => {
                tracing::trace!("coalesced superseded UI snapshot");
            }
            Ok(UiDeliveryOutcome::DroppedFull) => {
                tracing::trace!("dropped UI event because bounded lane is full");
            }
            Err(error) => tracing::warn!("failed to forward UI event: {error}"),
        }
    }

    /// Notify the user through the in-app notification path.
    fn notify(&self, kind: NotifyKind, title: &str, text: &str) {
        self.emit(UiEvent::Message(hotki_protocol::MsgToUI::Notify {
            kind,
            title: title.to_string(),
            text: text.to_string(),
        }));
    }

    /// Publish the complete health snapshot after a state transition.
    fn publish_health(&self) {
        self.emit(UiEvent::Command(UiCommand::SetRuntimeHealth(
            self.health.clone(),
        )));
    }

    /// Record a connection failure that can be retried.
    fn mark_disconnected(&mut self, message: impl Into<String>) {
        self.health.disconnect(message);
        self.emit(UiEvent::Command(UiCommand::SetServerBindings(Vec::new())));
        self.publish_health();
    }

    /// Begin the first connection or a reconnect attempt.
    fn mark_connecting(&mut self) {
        self.health.start_connecting(self.config_path.clone());
        self.publish_health();
    }

    /// Record that required macOS permissions are still missing.
    fn mark_waiting_for_permissions(&mut self) {
        self.health.block_on_permissions();
        self.publish_health();
    }

    /// Record an acknowledged active config and ready server.
    fn mark_ready(&mut self) {
        self.health.run_config(self.config_path.clone());
        self.publish_health();
    }

    /// Record a rejected config while keeping any prior active config explicit.
    fn mark_invalid_config(&mut self, message: impl Into<String>) {
        self.health.reject_config(self.config_path.clone(), message);
        self.publish_health();
    }

    /// Handle one control message, routing to connected or local handlers.
    async fn handle_control_msg(
        &mut self,
        conn: Option<&mut Connection>,
        msg: ControlMsg,
    ) -> ControlOutcome {
        match msg {
            ControlMsg::Shutdown => {
                self.begin_shutdown();
                if let Some(conn) = conn {
                    match conn.shutdown().await {
                        Ok(()) => info!("server acknowledged shutdown"),
                        Err(err) => warn!("server shutdown was not acknowledged: {err}"),
                    }
                }
                ControlOutcome::Stop
            }
            ControlMsg::Reload => {
                if let Some(conn) = conn {
                    if !self.event_tap_permissions_missing() {
                        self.reload_config(conn).await;
                    }
                    ControlOutcome::Continue
                } else {
                    self.pending_controls.push_back(ControlMsg::Reload);
                    self.health.queue_reconnect(self.config_path.clone());
                    self.publish_health();
                    ControlOutcome::RetryConnect
                }
            }
            ControlMsg::InjectKey {
                ident,
                report_errors,
            } => {
                if let Some(conn) = conn {
                    if self
                        .inject_key(conn, &ident, InjectKind::Down, report_errors)
                        .await
                    {
                        self.inject_key(conn, &ident, InjectKind::Up, false).await;
                    }
                    ControlOutcome::Continue
                } else {
                    self.pending_controls.push_back(ControlMsg::InjectKey {
                        ident,
                        report_errors,
                    });
                    self.health.queue_reconnect(self.config_path.clone());
                    self.publish_health();
                    ControlOutcome::RetryConnect
                }
            }
            ControlMsg::PermissionsChanged(observation) => {
                let status = observation.status();
                self.permission_override = observation.is_overridden().then_some(status);
                self.health.permissions = status;
                if !Self::observed_permissions_granted(status) {
                    if self.health.server_connected()
                        && self.health.phase() == RuntimePhase::InvalidConfig
                    {
                        self.publish_health();
                    } else {
                        self.mark_waiting_for_permissions();
                    }
                    if self.server_event_tap_enabled && !self.health.server_connected() {
                        ControlOutcome::PauseConnect
                    } else {
                        ControlOutcome::Continue
                    }
                } else if self.health.server_connected()
                    && self.health.phase() == RuntimePhase::WaitingPermissions
                {
                    self.mark_ready();
                    ControlOutcome::Continue
                } else if matches!(
                    self.health.phase(),
                    RuntimePhase::Disconnected
                        | RuntimePhase::Connecting
                        | RuntimePhase::WaitingPermissions
                ) {
                    self.health.queue_reconnect(self.config_path.clone());
                    self.publish_health();
                    ControlOutcome::RetryConnect
                } else {
                    self.publish_health();
                    ControlOutcome::Continue
                }
            }
        }
    }

    /// Record shutdown before waiting for owned runtime work to finish.
    fn begin_shutdown(&mut self) {
        self.health.begin_shutdown();
        self.publish_health();
    }

    /// Close the UI after server and connection work has finished.
    fn finish_shutdown(&self) {
        self.emit(UiEvent::Command(UiCommand::Shutdown));
    }

    /// Drain server-bound controls queued while connecting.
    async fn drain_pending_controls(&mut self, conn: &mut Connection) {
        while let Some(control) = self.pending_controls.pop_front() {
            let _ = self.handle_control_msg(Some(conn), control).await;
        }
    }

    /// Record, log, and display a client-originated notification.
    fn notify_local(&self, kind: NotifyKind, title: &str, text: &str) {
        logs::push_client_notification(kind, title, text);
        self.notify(kind, title, text);
    }

    /// Whether the current permission snapshot allows the server event tap to
    /// start.
    fn required_permissions_granted(&self, perms: PermissionsStatus) -> bool {
        !self.server_event_tap_enabled || Self::observed_permissions_granted(perms)
    }

    /// Whether the latest observation contains both permissions used by
    /// hotkeys.
    fn observed_permissions_granted(perms: PermissionsStatus) -> bool {
        perms.accessibility_ok() && perms.input_ok()
    }

    /// Show permission guidance and keep the server from being spawned without
    /// required grants.
    fn event_tap_permissions_missing(&mut self) -> bool {
        let perms = self.permission_override.unwrap_or_else(check_permissions);
        if self.health.permissions != perms {
            self.health.permissions = perms;
            self.publish_health();
        }
        if self.required_permissions_granted(perms) {
            return false;
        }

        self.mark_waiting_for_permissions();
        self.emit(UiEvent::Command(UiCommand::ShowPermissionsHelp));
        self.notify_local(
            NotifyKind::Error,
            "Permissions",
            "Grant Accessibility and Input Monitoring to Hotki. It will retry automatically.",
        );
        true
    }

    /// Reload the current config path on the server and notify the UI.
    async fn reload_config(&mut self, conn: &mut Connection) {
        self.health.start_config_reload(self.config_path.clone());
        self.publish_health();

        match self.activate_config(conn).await {
            Ok(()) => {
                self.notify_local(
                    NotifyKind::Success,
                    "Config reloaded",
                    "The new configuration is active.",
                );
                self.refresh_server_bindings(conn).await;
            }
            Err(err) => {
                self.notify_local(NotifyKind::Error, "Config", &err.to_string());
            }
        }
    }

    /// Ask the server to activate the configured path and publish the exact
    /// outcome.
    async fn activate_config(&mut self, conn: &mut Connection) -> hotki_server::Result<()> {
        match conn
            .set_config_path(self.config_path.to_string_lossy().as_ref())
            .await
        {
            Ok(()) => {
                self.mark_ready();
                Ok(())
            }
            Err(err) => {
                let message = err.to_string();
                error!(error = %err, "server rejected config candidate");
                self.mark_invalid_config(message);
                Err(err)
            }
        }
    }

    /// Inject a synthetic key event through the server-side test hook.
    async fn inject_key(
        &self,
        conn: &mut Connection,
        ident: &str,
        kind: InjectKind,
        report_errors: bool,
    ) -> bool {
        let result = conn.inject_key(ident, kind, false).await;
        match result {
            Ok(()) => true,
            Err(err) => {
                if report_errors {
                    self.notify_local(
                        NotifyKind::Error,
                        "Devtools",
                        &format!("Failed to inject {ident}: {err}"),
                    );
                }
                false
            }
        }
    }

    /// Process a message from the server and update the UI accordingly.
    async fn handle_server_msg(&mut self, msg: hotki_protocol::MsgToUI) {
        match msg {
            hotki_protocol::MsgToUI::Log {
                level,
                target,
                message,
            } => {
                logs::push_server(level, target, message);
                self.egui_ctx.request_repaint();
            }
            hotki_protocol::MsgToUI::Heartbeat(heartbeat) => {
                self.handle_input_health(&heartbeat.input);
            }
            hotki_protocol::MsgToUI::World(msg) => {
                if self.dumpworld {
                    debug!("World event: {:?}", msg);
                }
            }
            other => self.emit(UiEvent::Message(other)),
        }
    }

    /// Publish full diagnostics and transition-stable presentation from one
    /// heartbeat.
    fn handle_input_health(&mut self, input: &hotki_protocol::InputHealth) {
        let projection = InputProjection::from(input);
        self.emit(UiEvent::Command(UiCommand::SetInputHealth(input.clone())));
        if self.health.input != projection {
            self.health.input = projection;
            self.publish_health();
        }

        if input.secure_input == hotki_protocol::SecureInputState::Inactive {
            if self.secure_input_warning_sent {
                self.notify_local(
                    NotifyKind::Success,
                    "Secure Input ended",
                    "Physical hotkeys have resumed.",
                );
                self.secure_input_warning_sent = false;
            }
        } else if input.blocked && !self.secure_input_warning_sent {
            let detail = secure_input_detail(&self.health.input);
            self.notify_local(NotifyKind::Warn, "Hotkeys paused by Secure Input", &detail);
            self.secure_input_warning_sent = true;
        }
    }

    /// Connect to the server, draining any queued control messages after
    /// connect.
    pub(crate) async fn connect(&mut self) -> Option<Connection> {
        if self.event_tap_permissions_missing() {
            return None;
        }

        self.mark_connecting();
        let mut connect_task = spawn_connect(
            self.server_log_filter.clone(),
            self.server_event_tap_enabled,
        );
        let mut conn = self.wait_for_connected_client(&mut connect_task).await?;

        if self.event_tap_permissions_missing() {
            return None;
        }

        if let Err(err) = self.activate_config(&mut conn).await {
            self.notify_local(NotifyKind::Error, "Config", &err.to_string());
        } else {
            self.refresh_server_bindings(&mut conn).await;
            info!("Config path sent to server engine");
        }

        self.drain_pending_controls(&mut conn).await;

        Some(conn)
    }

    /// Run the connection lifecycle until shutdown.
    pub(crate) async fn run(&mut self) {
        loop {
            if self.health.is_shutting_down() {
                break;
            }

            if let Some(mut conn) = self.connect().await {
                self.drive_events(&mut conn).await;
                continue;
            }

            if self.health.is_shutting_down() {
                break;
            }

            if !self.wait_for_retry_signal().await {
                break;
            }
        }

        if self.health.is_shutting_down() {
            self.finish_shutdown();
        }
    }

    /// Wait for a local control, permission change, or queued server command
    /// that should retry.
    async fn wait_for_retry_signal(&mut self) -> bool {
        while let Some(msg) = self.rx_ctrl.recv().await {
            let outcome = self.handle_control_msg(None, msg).await;
            if outcome == ControlOutcome::Stop {
                return false;
            }
            if outcome == ControlOutcome::RetryConnect {
                return true;
            }
        }
        false
    }

    /// Wait for the background connect task while still accepting local
    /// controls.
    async fn wait_for_connected_client(
        &mut self,
        connect_task: &mut ConnectTask,
    ) -> Option<Connection> {
        loop {
            tokio::select! {
                biased;
                res = &mut connect_task.result => {
                    connect_task.join().await;
                    return self.handle_connect_result(res);
                }
                Some(msg) = self.rx_ctrl.recv() => {
                    let outcome = self.handle_control_msg(None, msg).await;
                    if matches!(outcome, ControlOutcome::Stop | ControlOutcome::PauseConnect) {
                        connect_task.cancel().await;
                        return None;
                    }
                }
            }
        }
    }

    /// Convert the background connect result into a client or user-facing
    /// error.
    fn handle_connect_result(
        &mut self,
        result: Result<ServerResult<Connection>, oneshot::error::RecvError>,
    ) -> Option<Connection> {
        match result {
            Ok(Ok(conn)) => Some(conn),
            Ok(Err(err)) => {
                error!("Failed to connect to hotkey server: {}", err);
                self.notify_local(
                    NotifyKind::Error,
                    "Connection",
                    &format!("Failed to start hotkey server: {err}"),
                );
                self.mark_disconnected(format!("Failed to start hotkey server: {err}"));
                None
            }
            Err(_) => {
                error!("Connect task canceled before reporting a result");
                if !self.health.is_shutting_down() {
                    self.mark_disconnected("Server connection attempt was canceled");
                }
                None
            }
        }
    }

    /// Refresh UI-visible server binding diagnostics.
    async fn refresh_server_bindings(&self, conn: &mut Connection) {
        match conn.get_bindings().await {
            Ok(bindings) => self.emit(UiEvent::Command(UiCommand::SetServerBindings(bindings))),
            Err(err) => warn!("failed to refresh server bindings: {err}"),
        }
    }

    /// Main UI event loop once connected: handles control, server events, and
    /// heartbeat.
    pub(crate) async fn drive_events(&mut self, conn: &mut Connection) {
        let hb_timer: Sleep = sleep(heartbeat::timeout());
        tokio::pin!(hb_timer);

        let dump_interval = Duration::from_secs(5);
        let dump_timer: Sleep = sleep(dump_interval);
        tokio::pin!(dump_timer);

        loop {
            if !self
                .drive_event_once(conn, &mut hb_timer, &mut dump_timer, dump_interval)
                .await
            {
                break;
            }
        }
        info!("Exiting key loop");
        if !self.health.is_shutting_down() {
            self.mark_disconnected("Server connection lost; reconnecting");
        }
    }

    /// Drive one select iteration for the connected event loop.
    async fn drive_event_once(
        &mut self,
        conn: &mut Connection,
        hb_timer: &mut Pin<&mut Sleep>,
        dump_timer: &mut Pin<&mut Sleep>,
        dump_interval: Duration,
    ) -> bool {
        let dumpworld = self.dumpworld;
        tokio::select! {
            biased;
            _ = hb_timer.as_mut() => {
                error!("No IPC activity within heartbeat timeout; exiting UI event loop");
                false
            }
            Some(msg) = self.rx_ctrl.recv() => {
                self.handle_control_msg(Some(conn), msg).await != ControlOutcome::Stop
            }
            resp = conn.recv_event() => self.handle_recv_event_result(resp, hb_timer).await,
            _ = dump_timer.as_mut(), if dumpworld => {
                self.dump_world_snapshot(conn).await;
                dump_timer.as_mut().reset(TokioInstant::now() + dump_interval);
                true
            }
        }
    }

    /// Handle one server event receive result.
    async fn handle_recv_event_result(
        &mut self,
        resp: Option<hotki_protocol::MsgToUI>,
        hb_timer: &mut Pin<&mut Sleep>,
    ) -> bool {
        match resp {
            Some(msg) => {
                hb_timer
                    .as_mut()
                    .reset(TokioInstant::now() + heartbeat::timeout());
                self.handle_server_msg(msg).await;
                true
            }
            None => {
                tracing::info!("Event channel closed; exiting event loop");
                false
            }
        }
    }

    /// Log a world snapshot for dumpworld diagnostics.
    async fn dump_world_snapshot(&self, conn: &mut hotki_server::Connection) {
        let Ok(snap) = conn.get_world_snapshot().await else {
            return;
        };

        let mut out = String::new();
        let focused_ctx = snap
            .focused
            .as_ref()
            .map(|focused| format!("{} (pid={}) — {}", focused.app, focused.pid, focused.title))
            .unwrap_or_else(|| "none".to_string());
        let display_count = snap.displays.displays.len();
        let active_disp = snap
            .displays
            .active
            .as_ref()
            .map(|display| display.id.to_string())
            .unwrap_or_else(|| "-".into());
        if writeln!(
            out,
            "World: focused={} displays={} active_display={}",
            focused_ctx, display_count, active_disp
        )
        .is_err()
        {
            tracing::warn!("failed to format world dump line");
        }
        tracing::info!(target: "hotki::worlddump", "\n{}", out);
    }
}

/// Owned asynchronous server-connect attempt.
struct ConnectTask {
    /// Delivers the connection attempt's typed result.
    result: oneshot::Receiver<ServerResult<Connection>>,
    /// Owned task that must finish or be canceled before shutdown proceeds.
    handle: JoinHandle<()>,
}

impl ConnectTask {
    /// Wait for the task to finish after its result becomes available.
    async fn join(&mut self) {
        if let Err(err) = (&mut self.handle).await
            && !err.is_cancelled()
        {
            warn!("server connect task failed: {err}");
        }
    }

    /// Cancel an in-flight connect and wait until it has stopped.
    async fn cancel(&mut self) {
        self.handle.abort();
        self.join().await;
    }
}

/// Spawn an owned background connect task.
fn spawn_connect(log_filter: Option<String>, server_event_tap_enabled: bool) -> ConnectTask {
    let (tx_conn_ready, rx) = oneshot::channel::<ServerResult<Connection>>();
    let handle = tokio::spawn(async move {
        let client = Client::new().with_spawn(SpawnOptions {
            log_filter,
            event_tap_enabled: server_event_tap_enabled,
        });
        let result = client.connect().await;
        if tx_conn_ready.send(result).is_err() {
            tracing::warn!("connect-ready channel closed before send");
        }
    });
    ConnectTask { result: rx, handle }
}

#[cfg(test)]
mod tests {
    use std::{future, iter, path::Path};

    use hotki_protocol::{InputHealth, SecureInputOwner, SecureInputState, TapLifecycle, TapMode};
    use permissions::PermissionState;
    use tokio::sync::{mpsc::unbounded_channel, oneshot};

    use super::{ConnectTask, ConnectionDriver, ControlOutcome};
    use crate::{
        app::{UiCommand, UiEvent},
        health::{ConnectionStatus, RetryState, RuntimePhase, RuntimeState},
        permissions::{PermissionObservation, PermissionsStatus},
        runtime::ControlMsg,
        ui_delivery::{UiDeliveryRx, ui_delivery_channel},
    };

    #[tokio::test]
    async fn permission_status_retries_when_disconnected_and_ready() {
        let (tx_ui, rx_ui) = ui_delivery_channel();
        let (_tx_ctrl, rx_ctrl) = unbounded_channel();
        let ctx = egui::Context::default();
        let mut driver =
            ConnectionDriver::new("config.luau".into(), None, tx_ui, ctx, rx_ctrl, true, false);
        drop(rx_ui);

        let ready = PermissionsStatus {
            accessibility: PermissionState::Granted,
            input_monitoring: PermissionState::Granted,
            screen_recording: PermissionState::Denied,
        };
        assert_eq!(
            driver
                .handle_control_msg(
                    None,
                    ControlMsg::PermissionsChanged(PermissionObservation::system(ready)),
                )
                .await,
            ControlOutcome::RetryConnect
        );

        driver.health.run_config("config.luau".into());
        assert_eq!(
            driver
                .handle_control_msg(
                    None,
                    ControlMsg::PermissionsChanged(PermissionObservation::system(ready)),
                )
                .await,
            ControlOutcome::Continue
        );
    }

    #[tokio::test]
    async fn permission_loss_pauses_connect_and_fixture_override_has_explicit_lifetime() {
        let (tx_ui, _rx_ui) = ui_delivery_channel();
        let (_tx_ctrl, rx_ctrl) = unbounded_channel();
        let ctx = egui::Context::default();
        let mut driver =
            ConnectionDriver::new("config.luau".into(), None, tx_ui, ctx, rx_ctrl, true, false);
        let denied = PermissionsStatus {
            accessibility: PermissionState::Denied,
            input_monitoring: PermissionState::Denied,
            screen_recording: PermissionState::Denied,
        };
        let ready = PermissionsStatus {
            accessibility: PermissionState::Granted,
            input_monitoring: PermissionState::Granted,
            screen_recording: PermissionState::Denied,
        };
        assert_eq!(
            driver
                .handle_control_msg(
                    None,
                    ControlMsg::PermissionsChanged(PermissionObservation::devtools(denied)),
                )
                .await,
            ControlOutcome::PauseConnect
        );
        assert_eq!(driver.permission_override, Some(denied));
        assert_eq!(driver.health.phase(), RuntimePhase::WaitingPermissions);

        assert_eq!(
            driver
                .handle_control_msg(
                    None,
                    ControlMsg::PermissionsChanged(PermissionObservation::system(ready)),
                )
                .await,
            ControlOutcome::RetryConnect
        );
        assert_eq!(driver.permission_override, None);
    }

    #[tokio::test]
    async fn server_control_without_connection_is_queued_retry() {
        let (tx_ui, _rx_ui) = ui_delivery_channel();
        let (_tx_ctrl, rx_ctrl) = unbounded_channel();
        let ctx = egui::Context::default();
        let mut driver = ConnectionDriver::new(
            "config.luau".into(),
            None,
            tx_ui,
            ctx,
            rx_ctrl,
            false,
            false,
        );

        let outcome = driver.handle_control_msg(None, ControlMsg::Reload).await;

        assert_eq!(outcome, ControlOutcome::RetryConnect);
        assert_eq!(driver.pending_controls.len(), 1);
        assert_eq!(driver.pending_controls[0], ControlMsg::Reload);
        assert!(matches!(
            driver.health.state,
            RuntimeState::QueuedReconnect { .. }
        ));
    }

    #[tokio::test]
    async fn shutdown_closes_ui_only_after_driver_finishes() {
        let (tx_ui, rx_ui) = ui_delivery_channel();
        let (_tx_ctrl, rx_ctrl) = unbounded_channel();
        let ctx = egui::Context::default();
        let mut driver = ConnectionDriver::new(
            "config.luau".into(),
            None,
            tx_ui,
            ctx,
            rx_ctrl,
            false,
            false,
        );

        let outcome = driver.handle_control_msg(None, ControlMsg::Shutdown).await;

        assert_eq!(outcome, ControlOutcome::Stop);
        assert_eq!(driver.health.phase(), RuntimePhase::ShuttingDown);
        assert!(!drain_for_shutdown(&rx_ui));

        driver.finish_shutdown();

        assert!(drain_for_shutdown(&rx_ui));
    }

    #[test]
    fn invalid_candidate_preserves_active_config_and_exposes_retry() {
        let (tx_ui, _rx_ui) = ui_delivery_channel();
        let (_tx_ctrl, rx_ctrl) = unbounded_channel();
        let ctx = egui::Context::default();
        let mut driver = ConnectionDriver::new(
            "candidate.luau".into(),
            None,
            tx_ui,
            ctx,
            rx_ctrl,
            false,
            false,
        );
        driver.health.run_config("active.luau".into());

        driver.mark_invalid_config("candidate rejected");

        assert_eq!(driver.health.phase(), RuntimePhase::InvalidConfig);
        assert_eq!(driver.health.connection(), ConnectionStatus::Connected);
        assert_eq!(
            driver.health.active_config(),
            Some(Path::new("active.luau"))
        );
        assert_eq!(
            driver.health.pending_config(),
            Some(Path::new("candidate.luau"))
        );
        assert_eq!(driver.health.retry(), RetryState::Available);
        assert!(matches!(
            &driver.health.state,
            RuntimeState::ConfigRejected { message, .. } if message == "candidate rejected"
        ));
    }

    #[tokio::test]
    async fn cancel_connect_task_waits_for_owned_task() {
        let (result_tx, result) = oneshot::channel();
        let (started_tx, started_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            let _result_tx = result_tx;
            started_tx.send(()).expect("signal task start");
            future::pending::<()>().await;
        });
        started_rx.await.expect("connect task started");
        let mut task = ConnectTask { result, handle };

        task.cancel().await;

        assert!(task.handle.is_finished());
    }

    fn drain_for_shutdown(rx: &UiDeliveryRx) -> bool {
        let mut found = false;
        while let Some(event) = rx.try_recv() {
            found |= matches!(event, UiEvent::Command(UiCommand::Shutdown));
        }
        found
    }

    fn input_health(state: SecureInputState, blocked: bool, count: u64) -> InputHealth {
        InputHealth {
            tap_mode: TapMode::Physical,
            tap_lifecycle: TapLifecycle::Running,
            secure_input: state,
            secure_input_owner: (state == SecureInputState::Active).then(|| SecureInputOwner {
                pid: 42,
                app_name: "Terminal".to_string(),
            }),
            blocked,
            registered_hotkeys: usize::from(blocked),
            physical_event_count: count,
            server_pid: 7,
            ..InputHealth::default()
        }
    }

    #[test]
    fn secure_input_warning_latches_until_inactive_observation() {
        let (tx_ui, rx_ui) = ui_delivery_channel();
        let (_tx_ctrl, rx_ctrl) = unbounded_channel();
        let mut driver = ConnectionDriver::new(
            "config.luau".into(),
            None,
            tx_ui,
            egui::Context::default(),
            rx_ctrl,
            false,
            false,
        );
        while rx_ui.try_recv().is_some() {}

        driver.handle_input_health(&input_health(SecureInputState::Active, true, 1));
        driver.mark_disconnected("test reconnect");
        driver.handle_input_health(&input_health(SecureInputState::Active, true, 2));
        driver.handle_input_health(&input_health(SecureInputState::Active, false, 3));
        driver.handle_input_health(&input_health(SecureInputState::Inactive, false, 4));

        let mut warning_count = 0;
        let mut recovery_count = 0;
        while let Some(event) = rx_ui.try_recv() {
            if let UiEvent::Message(hotki_protocol::MsgToUI::Notify { title, .. }) = event {
                warning_count += usize::from(title == "Hotkeys paused by Secure Input");
                recovery_count += usize::from(title == "Secure Input ended");
            }
        }
        assert_eq!(warning_count, 1);
        assert_eq!(recovery_count, 1);
        assert!(!driver.secure_input_warning_sent);
    }

    #[test]
    fn secure_input_warning_names_the_likely_owner() {
        let (tx_ui, rx_ui) = ui_delivery_channel();
        let (_tx_ctrl, rx_ctrl) = unbounded_channel();
        let mut driver = ConnectionDriver::new(
            "config.luau".into(),
            None,
            tx_ui,
            egui::Context::default(),
            rx_ctrl,
            false,
            false,
        );
        while rx_ui.try_recv().is_some() {}

        driver.handle_input_health(&input_health(SecureInputState::Active, true, 1));

        assert!(iter::from_fn(|| rx_ui.try_recv()).any(|event| matches!(
            event,
            UiEvent::Message(hotki_protocol::MsgToUI::Notify { title, text, .. })
                if title == "Hotkeys paused by Secure Input"
                    && text.starts_with("Terminal may be holding Secure Input.")
        )));
    }

    #[test]
    fn volatile_input_counters_do_not_republish_runtime_health() {
        let (tx_ui, rx_ui) = ui_delivery_channel();
        let (_tx_ctrl, rx_ctrl) = unbounded_channel();
        let mut driver = ConnectionDriver::new(
            "config.luau".into(),
            None,
            tx_ui,
            egui::Context::default(),
            rx_ctrl,
            false,
            false,
        );
        while rx_ui.try_recv().is_some() {}

        driver.handle_input_health(&input_health(SecureInputState::Inactive, false, 1));
        while rx_ui.try_recv().is_some() {}
        driver.handle_input_health(&input_health(SecureInputState::Inactive, false, 2));

        let events = iter::from_fn(|| rx_ui.try_recv()).collect::<Vec<_>>();
        assert!(events.iter().any(|event| matches!(
            event,
            UiEvent::Command(UiCommand::SetInputHealth(input))
                if input.physical_event_count == 2
        )));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, UiEvent::Command(UiCommand::SetRuntimeHealth(_))))
        );
    }
}
