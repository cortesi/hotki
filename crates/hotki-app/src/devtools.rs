//! Developer automation hooks for eguidev instrumentation.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use egui::Context;
use eguidev::{
    DevMcp, DiagnosticError, FixtureError, FixtureParam, FixtureParams, FixtureResponse,
    FixtureResult, FixtureSpec, FixtureTargetSpec, FrameGuard, ViewportSel, WidgetRole,
    WidgetRoleMeta, WidgetValue,
};
use hotki_protocol::{
    DisplayFrame, DisplaysSnapshot, HudRow, HudState, InputHealth, Mode, MsgToUI, NotifyKind,
    NotifyPos, SecureInputOwner, SecureInputState, SelectorItemSnapshot, SelectorSnapshot, Style,
    TapLifecycle, TapMode, Toggle,
};
use mac_keycode::Chord;
use permissions::{PermissionState, PermissionsStatus};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    app::{HudPresentation, NotificationPresentation, SelectorPresentation, UiCommand, UiEvent},
    diagnostics::{self, DiagnosticStore},
    health::{InputProjection, RuntimeHealth, RuntimeState},
    logs,
    notification::{NotificationStackAlias, render_stack_metadata},
    runtime::ControlMsg,
    ui_delivery::{UiDeliveryStats, UiDeliveryTx},
};

#[derive(Clone, Default)]
/// Shared fixture runtime state filled in as eframe finishes startup.
pub struct FixtureRuntime {
    /// Egui context becomes available only inside `HotkiApp::new`.
    ctx: Arc<Mutex<Option<Context>>>,
    /// Latest app diagnostic snapshot recorded from the UI thread.
    diagnostics: DiagnosticStore,
    /// Latest UI-thread idle state reported to eguidev settle waits.
    app_idle: Arc<AtomicBool>,
}

impl FixtureRuntime {
    /// Store the egui context used to request frames after fixture application.
    pub fn set_context(&self, ctx: Context) {
        if let Ok(mut stored) = self.ctx.lock() {
            *stored = Some(ctx);
        }
        self.request_repaint();
    }

    /// Request a repaint if eframe has already provided a context.
    fn request_repaint(&self) {
        if let Ok(stored) = self.ctx.lock()
            && let Some(ctx) = stored.as_ref()
        {
            ctx.request_repaint();
        }
    }

    /// Update the app diagnostic snapshot from the UI thread.
    pub fn update_diagnostics(
        &self,
        runtime_health: &RuntimeHealth,
        server_bindings: &[String],
        input_health: &hotki_protocol::InputHealth,
        notification_stack: &[NotificationStackAlias],
        delivery_stats: UiDeliveryStats,
    ) {
        self.diagnostics.update(
            runtime_health,
            server_bindings,
            input_health,
            notification_stack,
            delivery_stats,
        );
    }

    /// Update whether the UI has no finite animation work in progress.
    pub fn set_app_idle(&self, idle: bool) {
        self.app_idle.store(idle, Ordering::Relaxed);
    }

    /// Return the latest UI idle state for eguidev settle waits.
    fn is_app_idle(&self) -> bool {
        self.app_idle.load(Ordering::Relaxed)
    }

    /// Return the latest app diagnostic snapshot.
    fn diagnostic(&self) -> Result<Value, DiagnosticError> {
        Ok(self.diagnostics.json())
    }

    /// Clone the shared diagnostic store for another renderer.
    pub(crate) fn diagnostic_store(&self) -> DiagnosticStore {
        self.diagnostics.clone()
    }
}

/// Inert DevMCP instrumentation prepared for UI-thread runtime attachment.
pub struct PreparedDevMcp {
    /// Instrumentation handle with Hotki fixtures and diagnostics installed.
    devmcp: DevMcp,
    /// Whether the embedded automation server should be attached.
    enable_runtime: bool,
}

impl PreparedDevMcp {
    /// Return whether an automation session owns macOS presentation for this
    /// run.
    pub fn automation_owns_presentation(&self) -> bool {
        self.enable_runtime
    }

    /// Attach the requested runtime after eframe has initialized AppKit.
    pub fn attach(self) -> DevMcp {
        attach_runtime(self.devmcp, self.enable_runtime)
    }
}

/// Build the inert DevMCP handle for this run.
pub fn build_devmcp(
    enable_runtime: bool,
    tx_ui: UiDeliveryTx,
    tx_ctrl: UnboundedSender<ControlMsg>,
) -> Result<(PreparedDevMcp, FixtureRuntime), String> {
    #[cfg(not(feature = "devtools"))]
    if enable_runtime {
        return Err("--dev-mcp requires building hotki with --features devtools".to_string());
    }

    let fixture_runtime = FixtureRuntime::default();
    let bridge = FixtureBridge {
        tx_ui,
        tx_ctrl,
        fixture_runtime: fixture_runtime.clone(),
    };
    let diagnostic_runtime = fixture_runtime.clone();
    let idle_runtime = fixture_runtime.clone();
    let shutdown_ctrl = bridge.tx_ctrl.clone();
    let devmcp = DevMcp::new()
        // The root viewport cancels its close, so a managed shutdown quits
        // through the runtime, as the tray's Quit does.
        .on_shutdown(move || {
            if shutdown_ctrl.send(ControlMsg::Shutdown).is_err() {
                tracing::warn!("devtools shutdown found the runtime already stopped");
            }
        })
        .fixtures(fixture_specs())
        .expect("hard-coded hotki fixture specs are valid")
        .on_fixture_runtime(move |call| {
            let fixture = resolve_fixture(&call.name)?;
            bridge.apply(fixture, &call.params)
        })
        .expect("hard-coded hotki fixture handler is unique")
        .diagnostic("hotki.state", move || diagnostic_runtime.diagnostic())
        .expect("hard-coded hotki diagnostic name is unique")
        .on_idle_ui(move |_| idle_runtime.is_app_idle())
        .expect("hard-coded hotki idle provider is unique");
    Ok((
        PreparedDevMcp {
            devmcp,
            enable_runtime,
        },
        fixture_runtime,
    ))
}

/// Run one named viewport frame under Eguidev instrumentation.
pub fn viewport_frame<R>(
    devmcp: &DevMcp,
    ui: &mut egui::Ui,
    viewport_name: impl Into<String>,
    container_id: impl Into<String>,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let viewport_name = viewport_name.into();
    eguidev::frame_scope(devmcp, ui, container_id, |ui| {
        eguidev::name_viewport(ui.ctx(), viewport_name);
        add_contents(ui)
    })
}

/// Record a metadata widget without changing visible content.
pub fn value_anchor(ui: &mut egui::Ui, id: impl Into<String>, value: WidgetValue) {
    let id = id.into();
    eguidev::track_widget_with_meta(
        ui,
        id.clone(),
        WidgetRoleMeta::Plain(WidgetRole::Label),
        Some(id),
        Some(value),
        |ui| {
            let (_, response) =
                ui.allocate_exact_size(egui::Vec2::splat(1.0), egui::Sense::hover());
            response
        },
    );
}

/// Stable fixture ids advertised through eguidev and dispatched by
/// `FixtureBridge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkiFixture {
    /// Baseline main-window readiness fixture.
    BasicDefault,
    /// Ready main window with no recent activity.
    MainReadyEmpty,
    /// Ready main window with deterministic activity.
    MainPopulated,
    /// Main window waiting for required permissions.
    MainPermissionRequired,
    /// Main window showing invalid-config recovery.
    MainInvalidConfig,
    /// Main window showing an active Secure Input pause.
    MainSecureInputBlocked,
    /// Main window after Secure Input recovery.
    MainSecureInputRecovered,
    /// Dedicated logs window.
    Logs,
    /// Native tray About command.
    TrayAbout,
    /// Permissions helper fixture.
    Permissions,
    /// Permissions fixture with all required grants present.
    PermissionsAllGranted,
    /// Permissions fixture with all required grants missing.
    PermissionsNoneGranted,
    /// Permissions fixture with mixed grant state.
    PermissionsMixed,
    /// Hidden permission observer fixture with required grants missing.
    PermissionsHiddenMissing,
    /// Hidden permission observer fixture with required grants restored.
    PermissionsHiddenRecovered,
    /// Single notification plus main-window activity fixture.
    Notifications,
    /// Default-right notification variants fixture.
    NotificationVariants,
    /// Explicit-left notification variants fixture.
    NotificationLeftVariants,
    /// Vertically truncated notification fixture.
    NotificationTruncated,
    /// One notification of a chosen kind with the default style.
    NotificationSingle,
    /// Server-driven HUD fixture.
    Hud,
    /// Server-driven Demo submenu fixture.
    HudDemo,
    /// Direct tall HUD fixture.
    HudTall,
    /// Direct HUD fixture with one pressed stay row.
    HudPressed,
    /// Server-driven mini HUD fixture.
    HudMini,
    /// Direct HUD fixture with the default style and three submenus.
    HudDefault,
    /// Server-driven selector fixture.
    Selector,
    /// Server-driven selector query fixture.
    SelectorQuery,
    /// Selector confirmation fixture.
    SelectorConfirmed,
    /// Selector cancellation fixture.
    SelectorCanceled,
    /// Direct selector fixture with a query and three matches.
    SelectorMatches,
}

/// One Hotki fixture definition.
struct HotkiFixtureDefinition {
    /// Application fixture kind.
    kind: HotkiFixture,
    /// Stable runtime fixture name.
    name: &'static str,
    /// Human-readable fixture description.
    description: &'static str,
}

impl HotkiFixtureDefinition {
    /// Create one fixture definition.
    const fn new(kind: HotkiFixture, name: &'static str, description: &'static str) -> Self {
        Self {
            kind,
            name,
            description,
        }
    }

    /// Build the Eguidev fixture specification.
    fn spec(&self) -> FixtureSpec {
        self.kind
            .spec(FixtureSpec::new(self.name, self.description))
    }
}

/// Fixtures in the order advertised to Eguidev.
const HOTKI_FIXTURES: &[HotkiFixtureDefinition] = &[
    HotkiFixtureDefinition::new(
        HotkiFixture::BasicDefault,
        "hotki.basic.default",
        "UI-thread lane: open the ready main window for baseline readiness.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::MainReadyEmpty,
        "hotki.main.ready_empty",
        "UI-thread lane: open the ready main window with no activity.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::MainPopulated,
        "hotki.main.populated",
        "UI-thread lane: open the ready main window with deterministic activity.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::MainPermissionRequired,
        "hotki.main.permission_required",
        "UI-thread lane: open the main window while required permissions are missing.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::MainInvalidConfig,
        "hotki.main.invalid_config",
        "UI-thread lane: open the main window after a rejected configuration.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::MainSecureInputBlocked,
        "hotki.main.secure_input_blocked",
        "UI-thread lane: open the main window while Secure Input blocks physical hotkeys.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::MainSecureInputRecovered,
        "hotki.main.secure_input_recovered",
        "UI-thread lane: open the main window after Secure Input recovery.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::Logs,
        "hotki.logs",
        "UI-thread lane: open the dedicated diagnostic logs window.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::TrayAbout,
        "hotki.tray.about",
        "UI-thread lane: invoke the tray's standard native About command.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::Permissions,
        "hotki.permissions",
        "UI-thread lane: open the Permissions helper window.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::PermissionsAllGranted,
        "hotki.permissions.all_granted",
        "UI-thread lane: open Permissions with deterministic granted status.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::PermissionsNoneGranted,
        "hotki.permissions.none_granted",
        "UI-thread lane: open Permissions with deterministic missing status.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::PermissionsMixed,
        "hotki.permissions.mixed",
        "UI-thread lane: open Permissions with Accessibility granted and Input Monitoring missing.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::PermissionsHiddenMissing,
        "hotki.permissions.hidden_missing",
        "UI-thread lane: observe missing permissions while the helper remains hidden.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::PermissionsHiddenRecovered,
        "hotki.permissions.hidden_recovered",
        "UI-thread lane: observe restored permissions while the helper remains hidden.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::Notifications,
        "hotki.notifications",
        "UI-thread lane: create a deterministic notification and open recent activity.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::NotificationVariants,
        "hotki.notifications.variants",
        "UI-thread lane: create deterministic default-right notification variants.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::NotificationLeftVariants,
        "hotki.notifications.left_variants",
        "UI-thread lane: create deterministic explicit-left notification variants.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::NotificationTruncated,
        "hotki.notifications.truncated",
        "UI-thread lane: create a notification that must vertically truncate on a short display.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::NotificationSingle,
        "hotki.notifications.single",
        "UI-thread lane: show one notification of the chosen kind with the default style, \
         in the viewport `notification.<kind>`.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::Hud,
        "hotki.hud",
        "Runtime/server lane: open the demo HUD through server key injection.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::HudDemo,
        "hotki.hud.demo",
        "Runtime/server lane: enter the Demo submenu through server key injection.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::HudTall,
        "hotki.hud.tall",
        "UI-thread lane: render a tall HUD that should fit without clipping.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::HudPressed,
        "hotki.hud.pressed",
        "UI-thread lane: render a full HUD with one pressed stay row.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::HudMini,
        "hotki.hud.mini",
        "UI-thread lane: render the deterministic mini HUD style.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::HudDefault,
        "hotki.hud.default",
        "UI-thread lane: render a HUD of three submenus with the default style.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::Selector,
        "hotki.selector",
        "Runtime/server lane: open the demo selector through server key injection.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::SelectorQuery,
        "hotki.selector.query",
        "Runtime/server lane: open the selector and type a deterministic query.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::SelectorConfirmed,
        "hotki.selector.confirmed",
        "Runtime/server lane: confirm the selector, then open recent activity.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::SelectorCanceled,
        "hotki.selector.canceled",
        "Runtime/server lane: cancel the selector, then open recent activity.",
    ),
    HotkiFixtureDefinition::new(
        HotkiFixture::SelectorMatches,
        "hotki.selector.matches",
        "UI-thread lane: render the selector with the query `cal`, three matches, and the \
         default style.",
    ),
];

/// Build the fixture specifications advertised to Eguidev.
fn fixture_specs() -> Vec<FixtureSpec> {
    HOTKI_FIXTURES
        .iter()
        .map(HotkiFixtureDefinition::spec)
        .collect()
}

/// Resolve a stable runtime fixture name to its Hotki fixture kind.
fn resolve_fixture(name: &str) -> Result<HotkiFixture, FixtureError> {
    HOTKI_FIXTURES
        .iter()
        .find(|definition| definition.name == name)
        .map(|definition| definition.kind)
        .ok_or_else(|| FixtureError::new("unknown_fixture", format!("unknown fixture `{name}`")))
}

impl HotkiFixture {
    /// Add the declarative contract for one typed fixture.
    fn spec(&self, spec: FixtureSpec) -> FixtureSpec {
        match *self {
            Self::BasicDefault | Self::MainReadyEmpty => app_ready(spec)
                .ready_in("main.activity.empty", viewport_sel("main"))
                .ready_in("main.footer.logs", viewport_sel("main")),
            Self::MainPopulated => app_ready(spec)
                .ready_in("main.activity.0.title", viewport_sel("main"))
                .ready_in("main.footer.primary", viewport_sel("main")),
            Self::MainPermissionRequired => app_ready(spec)
                .ready_value_in(
                    "main.notice.title",
                    WidgetValue::Text("Hotki needs permission".to_string()),
                    viewport_sel("main"),
                )
                .ready_in("main.footer.primary", viewport_sel("main")),
            Self::MainInvalidConfig => app_ready(spec)
                .ready_value_in(
                    "main.notice.title",
                    WidgetValue::Text("Hotki couldn't load the configuration".to_string()),
                    viewport_sel("main"),
                )
                .ready_in("main.footer.primary", viewport_sel("main")),
            Self::MainSecureInputBlocked => app_ready(spec)
                .ready_value("app.input.blocked", WidgetValue::Bool(true))
                .ready_value_in(
                    "main.notice.title",
                    WidgetValue::Text("Hotkeys paused by Secure Input".to_string()),
                    viewport_sel("main"),
                ),
            Self::MainSecureInputRecovered => app_ready(spec)
                .ready_value("app.input.blocked", WidgetValue::Bool(false))
                .ready_in("main.activity.empty", viewport_sel("main")),
            Self::Logs => app_ready(spec)
                .ready_in("logs.clear", viewport_sel("logs"))
                .ready_in("logs.copy_diagnostics", viewport_sel("logs"))
                .ready_in("logs.0.message", viewport_sel("logs")),
            Self::TrayAbout => {
                app_ready(spec).ready_value("app.about.opened", WidgetValue::Bool(true))
            }
            Self::Permissions => {
                app_ready(spec).ready_in("permissions.root", viewport_sel("permissions"))
            }
            Self::PermissionsAllGranted => permission_status_spec(spec, true, true),
            Self::PermissionsNoneGranted => permission_status_spec(spec, false, false),
            Self::PermissionsMixed => permission_status_spec(spec, true, false),
            Self::PermissionsHiddenMissing => hidden_permission_status_spec(spec, false, false),
            Self::PermissionsHiddenRecovered => hidden_permission_status_spec(spec, true, true),
            Self::Notifications => {
                app_ready(spec).ready_in("main.activity.0.title", viewport_sel("main"))
            }
            Self::NotificationVariants
            | Self::NotificationLeftVariants
            | Self::NotificationTruncated => app_ready(spec),
            Self::NotificationSingle => app_ready(spec).param(
                FixtureParam::text("kind", "Notification kind.")
                    .choices(SingleNotification::ALL.iter().map(|shot| shot.kind_name()))
                    .default(SingleNotification::Info.kind_name()),
            ),
            Self::Hud => runtime_ready(spec)
                .ready_value_in(
                    "hud.row.0.chord",
                    WidgetValue::Text("d".to_string()),
                    viewport_sel("hud"),
                )
                .ready_in("hud.panel", viewport_sel("hud")),
            Self::HudDemo => runtime_ready(spec)
                .precondition_value_in(
                    "hud.row.0.chord",
                    WidgetValue::Text("d".to_string()),
                    viewport_sel("hud"),
                )
                .ready_value_in(
                    "hud.row.0.chord",
                    WidgetValue::Text("n".to_string()),
                    viewport_sel("hud"),
                ),
            Self::HudTall => app_ready(spec).ready_in("hud.row.21.desc", viewport_sel("hud")),
            Self::HudPressed => app_ready(spec)
                .ready_value_in(
                    "hud.row.0.stay",
                    WidgetValue::Bool(true),
                    viewport_sel("hud"),
                )
                .ready_value_in(
                    "hud.row.0.pressed",
                    WidgetValue::Bool(true),
                    viewport_sel("hud"),
                ),
            Self::HudMini => app_ready(spec)
                .ready_value_in(
                    "hud.mode",
                    WidgetValue::Text("mini".to_string()),
                    viewport_sel("hud"),
                )
                .ready_in("hud.mini.title", viewport_sel("hud")),
            Self::HudDefault => app_ready(spec)
                .ready_value_in(
                    "hud.row.2.desc",
                    WidgetValue::Text("Media".to_string()),
                    viewport_sel("hud"),
                )
                .ready_in("hud.panel", viewport_sel("hud")),
            Self::SelectorMatches => app_ready(spec).ready_value_in(
                "selector.item.2.label",
                WidgetValue::Text("Calculator".to_string()),
                viewport_sel("selector"),
            ),
            Self::Selector => runtime_ready(spec)
                .precondition_value_in(
                    "hud.row.0.chord",
                    WidgetValue::Text("n".to_string()),
                    viewport_sel("hud"),
                )
                .ready_in("selector.panel", viewport_sel("selector")),
            Self::SelectorQuery => runtime_ready(spec)
                .precondition_in("selector.panel", viewport_sel("selector"))
                .ready_value_in(
                    "selector.item.0.label",
                    WidgetValue::Text("Beta".to_string()),
                    viewport_sel("selector"),
                ),
            Self::SelectorConfirmed | Self::SelectorCanceled => runtime_ready(spec)
                .precondition_in("selector.panel", viewport_sel("selector"))
                .ready_in("main.activity.0.title", viewport_sel("main")),
        }
    }
}

/// Add the baseline app-ready condition common to every UI fixture.
fn app_ready(spec: FixtureSpec) -> FixtureSpec {
    spec.ready_value("app.ready", WidgetValue::Bool(true))
}

/// Add runtime/server preconditions and ready conditions common to
/// server-driven fixtures.
fn runtime_ready(spec: FixtureSpec) -> FixtureSpec {
    app_ready(spec)
        .precondition_value("app.server.connected", WidgetValue::Bool(true))
        .precondition_value("app.server.bindings.loaded", WidgetValue::Bool(true))
        .ready_value("app.server.connected", WidgetValue::Bool(true))
}

/// Build a Permissions fixture with deterministic grant-state ready conditions.
fn permission_status_spec(
    spec: FixtureSpec,
    accessibility: bool,
    input_monitoring: bool,
) -> FixtureSpec {
    app_ready(spec)
        .ready_value_in(
            "permissions.accessibility.granted",
            WidgetValue::Bool(accessibility),
            viewport_sel("permissions"),
        )
        .ready_value_in(
            "permissions.input_monitoring.granted",
            WidgetValue::Bool(input_monitoring),
            viewport_sel("permissions"),
        )
}

/// Build a hidden Permissions observer fixture with root health ready
/// conditions.
fn hidden_permission_status_spec(
    spec: FixtureSpec,
    accessibility: bool,
    input_monitoring: bool,
) -> FixtureSpec {
    runtime_ready(spec)
        .ready_value(
            "app.runtime.permissions.accessibility",
            WidgetValue::Text(permission_fixture_label(accessibility).to_string()),
        )
        .ready_value(
            "app.runtime.permissions.input_monitoring",
            WidgetValue::Text(permission_fixture_label(input_monitoring).to_string()),
        )
}

/// Exact permission label expected from a deterministic fixture override.
fn permission_fixture_label(granted: bool) -> &'static str {
    if granted { "granted" } else { "denied" }
}

/// Build a checked semantic viewport selector for a hard-coded Hotki viewport.
fn viewport_sel(name: &'static str) -> ViewportSel {
    ViewportSel::name(name).expect("hard-coded hotki viewport name is valid")
}

/// Synthetic display small enough to force vertical notification truncation.
fn short_display_snapshot() -> DisplaysSnapshot {
    DisplaysSnapshot {
        global_top: 90.0,
        active: Some(DisplayFrame {
            id: 1,
            x: 0.0,
            y: 0.0,
            width: 500.0,
            height: 90.0,
        }),
        displays: Vec::new(),
    }
}

/// Synthetic display used for tall HUD layout coverage.
fn tall_hud_display_snapshot() -> DisplaysSnapshot {
    DisplaysSnapshot {
        global_top: 900.0,
        active: Some(DisplayFrame {
            id: 1,
            x: 0.0,
            y: 0.0,
            width: 1200.0,
            height: 900.0,
        }),
        displays: Vec::new(),
    }
}

/// Time of the activity rows of the populated and invalid-config fixtures.
const FIXTURE_ACTIVITY_TIME: &str = "09:41";

/// Seconds that a single-notification fixture keeps its card, so that a
/// capture never races the dismissal. The next fixture clears it.
const SINGLE_NOTIFICATION_TIMEOUT_SECS: f32 = 3600.0;

/// The notification kinds of `hotki.notifications.single`, with their content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SingleNotification {
    /// An error notification.
    Error,
    /// An informational notification.
    Info,
    /// A success notification.
    Success,
    /// A warning notification.
    Warn,
}

impl SingleNotification {
    /// Every kind, in the order of the fixture's choices.
    const ALL: [Self; 4] = [Self::Error, Self::Info, Self::Success, Self::Warn];

    /// The `kind` param value, which is also the protocol name of the kind.
    fn kind_name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Info => "info",
            Self::Success => "success",
            Self::Warn => "warn",
        }
    }

    /// Resolve a validated `kind` param.
    fn from_name(name: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|shot| shot.kind_name() == name)
            .ok_or_else(|| format!("unknown notification kind `{name}`"))
    }

    /// The eguidev name of the card and its viewport.
    fn viewport_name(self) -> String {
        format!("notification.{}", self.kind_name())
    }

    /// The protocol kind, title, and body of the card.
    fn content(self) -> (NotifyKind, &'static str, &'static str) {
        match self {
            Self::Error => (NotifyKind::Error, "Error", "Command failed"),
            Self::Info => (NotifyKind::Info, "Info", "Background task started"),
            Self::Success => (NotifyKind::Success, "Success", "Operation completed"),
            Self::Warn => (NotifyKind::Warn, "Warning", "Check the current selection"),
        }
    }
}

/// Fixture bridge into production UI and runtime channels.
#[derive(Clone)]
struct FixtureBridge {
    /// Sender for UI-thread events.
    tx_ui: UiDeliveryTx,
    /// Sender for runtime/server control events.
    tx_ctrl: UnboundedSender<ControlMsg>,
    /// Runtime state used after eframe provides its egui context.
    fixture_runtime: FixtureRuntime,
}

/// Required permissions granted for deterministic ready fixtures.
fn granted_permissions() -> PermissionsStatus {
    PermissionsStatus {
        accessibility: PermissionState::Granted,
        input_monitoring: PermissionState::Granted,
        screen_recording: PermissionState::Denied,
    }
}

/// Stable healthy runtime snapshot for main-window fixtures.
fn ready_health() -> RuntimeHealth {
    let mut health = RuntimeHealth {
        permissions: granted_permissions(),
        input: Default::default(),
        ..RuntimeHealth::default()
    };
    health.run_config(PathBuf::from("/Users/example/.hotki/config.luau"));
    health
}

impl FixtureBridge {
    /// Apply a typed fixture through Hotki's existing event lanes.
    fn apply(&self, fixture: HotkiFixture, params: &FixtureParams) -> FixtureResult {
        self.apply_fixture(fixture, params)
            .inspect(|_response| {
                self.fixture_runtime.request_repaint();
            })
            .map_err(|error| FixtureError::new("hotki_fixture", error))
    }

    /// Dispatch one typed fixture onto the lane that owns the affected state.
    fn apply_fixture(
        &self,
        fixture: HotkiFixture,
        params: &FixtureParams,
    ) -> Result<FixtureResponse, String> {
        match fixture {
            HotkiFixture::NotificationSingle => return self.show_single_notification(params),
            HotkiFixture::HudDefault => self.show_default_hud()?,
            HotkiFixture::SelectorMatches => self.show_matching_selector()?,
            HotkiFixture::BasicDefault | HotkiFixture::MainReadyEmpty => {
                self.clear_transient_ui()?;
                self.set_runtime_health(ready_health())?;
                self.show_main_window()?;
            }
            HotkiFixture::MainPopulated => {
                self.clear_transient_ui()?;
                self.fix_activity_time()?;
                self.set_runtime_health(ready_health())?;
                self.send_ui_message(MsgToUI::Notify {
                    kind: NotifyKind::Info,
                    title: "Earlier activity".to_string(),
                    text: "This row should follow the newest activity.".to_string(),
                })?;
                self.send_ui_message(MsgToUI::Notify {
                    kind: NotifyKind::Success,
                    title: "Config reloaded".to_string(),
                    text: "The new configuration is active.".to_string(),
                })?;
                self.show_main_window()?;
            }
            HotkiFixture::MainPermissionRequired => {
                self.clear_transient_ui()?;
                let mut health = RuntimeHealth {
                    permissions: PermissionsStatus {
                        accessibility: PermissionState::Denied,
                        input_monitoring: PermissionState::Denied,
                        screen_recording: PermissionState::Unknown,
                    },
                    ..RuntimeHealth::default()
                };
                health.block_on_permissions();
                self.set_runtime_health(health)?;
                self.show_main_window()?;
            }
            HotkiFixture::MainInvalidConfig => {
                self.clear_transient_ui()?;
                self.fix_activity_time()?;
                self.set_runtime_health(RuntimeHealth {
                    state: RuntimeState::ConfigRejected {
                        active: Some(PathBuf::from("/Users/example/.hotki/previous.luau")),
                        candidate: PathBuf::from(
                            "/Users/example/.hotki/config-with-a-very-long-name-that-wraps.luau",
                        ),
                        message: "Configuration validation failed".to_string(),
                    },
                    permissions: granted_permissions(),
                    input: Default::default(),
                })?;
                self.send_ui_message(MsgToUI::Notify {
                    kind: NotifyKind::Error,
                    title: "Configuration error".to_string(),
                    text: "Could not load /Users/example/.hotki/config-with-a-very-long-name-that-wraps.luau: unexpected token near the end of the imported module.".to_string(),
                })?;
                self.show_main_window()?;
            }
            HotkiFixture::MainSecureInputBlocked => {
                self.apply_secure_input_fixture(SecureInputState::Active)?;
            }
            HotkiFixture::MainSecureInputRecovered => {
                self.apply_secure_input_fixture(SecureInputState::Inactive)?;
            }
            HotkiFixture::Logs => {
                self.clear_transient_ui()?;
                logs::clear();
                logs::push_server(
                    "INFO".to_string(),
                    "hotki".to_string(),
                    "configuration loaded".to_string(),
                );
                logs::push_server(
                    "DEBUG".to_string(),
                    "server".to_string(),
                    "waiting for key events".to_string(),
                );
                self.send_ui_command(UiCommand::ShowLogs)?;
            }
            HotkiFixture::TrayAbout => {
                self.clear_transient_ui()?;
                self.send_ui_command(UiCommand::ShowAbout)?;
            }
            HotkiFixture::Permissions => {
                self.clear_transient_ui()?;
                self.send_ui_command(UiCommand::ShowPermissionsHelp)?;
            }
            HotkiFixture::PermissionsAllGranted => {
                self.clear_transient_ui()?;
                self.set_permission_override(true, true)?;
                self.send_ui_command(UiCommand::ShowPermissionsHelp)?;
            }
            HotkiFixture::PermissionsNoneGranted => {
                self.clear_transient_ui()?;
                self.set_permission_override(false, false)?;
                self.send_ui_command(UiCommand::ShowPermissionsHelp)?;
            }
            HotkiFixture::PermissionsMixed => {
                self.clear_transient_ui()?;
                self.set_permission_override(true, false)?;
                self.send_ui_command(UiCommand::ShowPermissionsHelp)?;
            }
            HotkiFixture::PermissionsHiddenMissing => {
                self.clear_transient_ui()?;
                self.send_ui_command(UiCommand::HidePermissionsHelp)?;
                self.set_permission_override(false, false)?;
            }
            HotkiFixture::PermissionsHiddenRecovered => {
                self.clear_transient_ui()?;
                self.send_ui_command(UiCommand::HidePermissionsHelp)?;
                self.set_permission_override(true, true)?;
            }
            HotkiFixture::Notifications => {
                self.clear_transient_ui()?;
                self.set_runtime_health(ready_health())?;
                self.reconfigure_notifications(NotifyPos::Right, DisplaysSnapshot::default())?;
                self.send_ui_message(MsgToUI::Notify {
                    kind: NotifyKind::Info,
                    title: "Eguidev".to_string(),
                    text: "Deterministic notification fixture".to_string(),
                })?;
                self.show_main_window()?;
            }
            HotkiFixture::NotificationVariants => {
                self.clear_transient_ui()?;
                self.send_notification_variants(NotifyPos::Right)?;
            }
            HotkiFixture::NotificationLeftVariants => {
                self.clear_transient_ui()?;
                self.send_notification_variants(NotifyPos::Left)?;
            }
            HotkiFixture::NotificationTruncated => {
                self.clear_transient_ui()?;
                self.send_truncated_notification()?;
            }
            HotkiFixture::Hud => {
                self.clear_transient_ui()?;
                self.send_control(ControlMsg::Reload)?;
                self.inject_key("cmd+shift+0")?;
            }
            HotkiFixture::HudDemo => {
                self.inject_key("d")?;
            }
            HotkiFixture::HudTall => {
                self.clear_transient_ui()?;
                self.send_tall_hud()?;
            }
            HotkiFixture::HudPressed => {
                self.clear_transient_ui()?;
                self.send_pressed_hud()?;
            }
            HotkiFixture::HudMini => {
                self.clear_transient_ui()?;
                self.send_fixture_hud(Mode::Mini, "Mini", Vec::new())?;
            }
            HotkiFixture::Selector => {
                self.clear_transient_ui()?;
                self.inject_key("s")?;
            }
            HotkiFixture::SelectorQuery => {
                self.inject_key("b")?;
            }
            HotkiFixture::SelectorConfirmed => {
                self.inject_key("return")?;
                self.show_main_window()?;
            }
            HotkiFixture::SelectorCanceled => {
                self.inject_key("escape")?;
                self.show_main_window()?;
            }
        }
        Ok(FixtureResponse::new())
    }

    /// Present one deterministic Secure Input state in the main window.
    fn apply_secure_input_fixture(&self, secure_input: SecureInputState) -> Result<(), String> {
        self.clear_transient_ui()?;
        let blocked = secure_input == SecureInputState::Active;
        let input = fixture_input_health(secure_input, blocked);
        let mut health = ready_health();
        health.input = InputProjection::from(&input);
        self.set_runtime_health(health)?;
        self.send_ui_command(UiCommand::SetInputHealth(input))?;
        self.show_main_window()
    }

    /// Create one visible notification for each practical display kind.
    fn send_notification_variants(&self, pos: NotifyPos) -> Result<(), String> {
        self.reconfigure_notifications(pos, DisplaysSnapshot::default())?;
        for (kind, title, text) in [
            (
                NotifyKind::Info,
                "Information With A Long Title That Wraps Inside The Card",
                "This notification body is ordinary wrapped prose that should remain fully visible \
                 inside the measured card.",
            ),
            (NotifyKind::Warn, "Warning", "Warning notification fixture"),
            (
                NotifyKind::Error,
                "Error",
                "Error notification fixture: \
                 /Users/example/hotki/long-unbroken-path-that-must-wrap-inside-the-card-without-being-clipped",
            ),
            (
                NotifyKind::Success,
                "Success",
                "Success notification fixture",
            ),
        ] {
            self.send_ui_message(MsgToUI::Notify {
                kind,
                title: title.to_string(),
                text: text.to_string(),
            })?;
        }
        Ok(())
    }

    /// Show one notification of the `kind` param that stays until the next
    /// fixture, named by its kind, and wait for its card.
    fn show_single_notification(&self, params: &FixtureParams) -> Result<FixtureResponse, String> {
        let shot = SingleNotification::from_name(params.text("kind"))?;
        self.clear_transient_ui()?;
        let mut config = Style::default().notify;
        config.timeout = SINGLE_NOTIFICATION_TIMEOUT_SECS;
        self.send_ui_command(UiCommand::SetNotificationPresentationOverride(Some(
            Box::new(NotificationPresentation {
                config,
                displays: DisplaysSnapshot::default(),
            }),
        )))?;
        let name = shot.viewport_name();
        let (kind, title, text) = shot.content();
        self.send_ui_command(UiCommand::NamedNotice {
            name: name.clone(),
            kind,
            title: title.to_string(),
            text: text.to_string(),
        })?;
        let viewport = ViewportSel::name(name.clone())
            .map_err(|error| format!("invalid notification viewport name: {error}"))?;
        Ok(FixtureResponse::new()
            .ready(FixtureTargetSpec::visible(format!("{name}.body")).in_viewport(viewport)))
    }

    /// Render the HUD of a root menu with three submenus and the default style.
    fn show_default_hud(&self) -> Result<(), String> {
        self.clear_transient_ui()?;
        let rows = [("h", "Hotki"), ("n", "Notifications"), ("m", "Media")]
            .into_iter()
            .map(|(chord, desc)| {
                Ok(HudRow {
                    chord: Chord::parse(chord)
                        .ok_or_else(|| format!("invalid default HUD chord {chord}"))?,
                    desc: desc.to_string(),
                    is_mode: true,
                    stay: false,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        self.send_fixture_hud(Mode::Hud, "Main", rows)
    }

    /// Render the selector after the query `cal`, with the default style.
    fn show_matching_selector(&self) -> Result<(), String> {
        self.clear_transient_ui()?;
        let items = ["Calendar", "Callsheet", "Calculator"]
            .into_iter()
            .map(|label| SelectorItemSnapshot {
                label: label.to_string(),
                sublabel: Some(format!("demo://{}", label.to_lowercase())),
                label_match_indices: vec![0, 1, 2],
            })
            .collect::<Vec<_>>();
        let total_matches = items.len();
        self.send_ui_command(UiCommand::SetSelectorPresentationOverride(Some(Box::new(
            SelectorPresentation {
                style: Style::default().selector,
                snapshot: SelectorSnapshot {
                    title: "Selector Demo".to_string(),
                    placeholder: "Search demo items...".to_string(),
                    query: "cal".to_string(),
                    items,
                    selected: 0,
                    total_matches,
                },
                displays: DisplaysSnapshot::default(),
            },
        ))))
    }

    /// Create one notification with a deliberately over-height body.
    fn send_truncated_notification(&self) -> Result<(), String> {
        self.reconfigure_notifications(NotifyPos::Right, short_display_snapshot())?;
        self.send_ui_message(MsgToUI::Notify {
            kind: NotifyKind::Warn,
            title: "Tall Notification".to_string(),
            text: "This notification body is intentionally long. ".repeat(80),
        })
    }

    /// Render one deterministic HUD variant through the production UI message
    /// path.
    fn send_fixture_hud(&self, mode: Mode, title: &str, rows: Vec<HudRow>) -> Result<(), String> {
        let mut style = Style::default();
        style.hud.mode = mode;
        self.send_ui_command(UiCommand::SetHudPresentationOverride(Some(Box::new(
            HudPresentation {
                hud: Box::new(HudState {
                    visible: true,
                    rows,
                    depth: 1,
                    breadcrumbs: vec![title.to_string()],
                    style,
                    capture: false,
                }),
                displays: DisplaysSnapshot::default(),
            },
        ))))
    }

    /// Reconfigure notification placement through the production HUD update
    /// path.
    fn reconfigure_notifications(
        &self,
        pos: NotifyPos,
        displays: DisplaysSnapshot,
    ) -> Result<(), String> {
        let mut config = Style::default().notify;
        config.pos = pos;
        self.send_ui_command(UiCommand::SetNotificationPresentationOverride(Some(
            Box::new(NotificationPresentation { config, displays }),
        )))
    }

    /// Render a tall HUD through the same UI update path used by the runtime.
    fn send_tall_hud(&self) -> Result<(), String> {
        self.send_ui_command(UiCommand::SetHudPresentationOverride(Some(Box::new(
            HudPresentation {
                hud: Box::new(HudState {
                    visible: true,
                    rows: tall_hud_rows()?,
                    depth: 1,
                    breadcrumbs: vec!["Tall HUD".to_string()],
                    style: Style::default(),
                    capture: false,
                }),
                displays: tall_hud_display_snapshot(),
            },
        ))))
    }

    /// Render one pressed stay row through the production UI message path.
    fn send_pressed_hud(&self) -> Result<(), String> {
        let chord = Chord::parse("p").ok_or_else(|| "invalid pressed HUD chord".to_string())?;
        self.send_fixture_hud(
            Mode::Hud,
            "Pressed HUD",
            vec![HudRow {
                chord: chord.clone(),
                desc: "Pressed stay command".to_string(),
                is_mode: false,
                stay: true,
            }],
        )?;
        self.send_ui_message(MsgToUI::HudKeyState {
            chord,
            pressed: true,
        })
    }

    /// Clear UI-local transient state before applying a fixture.
    fn clear_transient_ui(&self) -> Result<(), String> {
        self.send_ui_message(MsgToUI::SelectorHide)?;
        self.send_ui_command(UiCommand::SetSelectorPresentationOverride(None))?;
        self.send_ui_command(UiCommand::SetActivityTimeOverride(None))?;
        self.send_ui_message(MsgToUI::ClearNotifications)?;
        self.send_ui_command(UiCommand::SetPermissionStatusOverride(None))?;
        self.send_ui_command(UiCommand::SetNotificationPresentationOverride(None))?;
        self.send_ui_command(UiCommand::SetHudPresentationOverride(None))?;
        self.send_ui_command(UiCommand::SetRuntimeHealthOverride(None))?;
        self.send_ui_command(UiCommand::SetInputHealth(InputHealth::default()))?;
        self.send_ui_command(UiCommand::HideAbout)?;
        self.send_ui_command(UiCommand::HideLogs)?;
        self.send_ui_message(MsgToUI::ShowMainWindow(Toggle::Off))
    }

    /// Show one fixed time on the activity rows, so that a capture does not
    /// change with the clock.
    fn fix_activity_time(&self) -> Result<(), String> {
        self.send_ui_command(UiCommand::SetActivityTimeOverride(Some(
            FIXTURE_ACTIVITY_TIME.to_string(),
        )))
    }

    /// Open the main window through the same event consumed by normal actions.
    fn show_main_window(&self) -> Result<(), String> {
        self.send_ui_message(MsgToUI::ShowMainWindow(Toggle::On))
    }

    /// Replace the complete runtime snapshot through the production UI lane.
    fn set_runtime_health(&self, health: RuntimeHealth) -> Result<(), String> {
        self.send_ui_command(UiCommand::SetRuntimeHealthOverride(Some(Box::new(health))))
    }

    /// Override permission status for deterministic fixtures.
    fn set_permission_override(
        &self,
        accessibility: bool,
        input_monitoring: bool,
    ) -> Result<(), String> {
        self.send_ui_command(UiCommand::SetPermissionStatusOverride(Some(
            PermissionsStatus {
                accessibility: PermissionState::from(accessibility),
                input_monitoring: PermissionState::from(input_monitoring),
                screen_recording: PermissionState::Unknown,
            },
        )))
    }

    /// Send a local UI command through the production UI channel.
    fn send_ui_command(&self, command: UiCommand) -> Result<(), String> {
        self.tx_ui
            .send(UiEvent::Command(command))
            .map(|_| ())
            .map_err(|err| format!("failed to send UI command: {err}"))
    }

    /// Send a protocol UI message through the production UI channel.
    fn send_ui_message(&self, message: MsgToUI) -> Result<(), String> {
        self.tx_ui
            .send(UiEvent::Message(message))
            .map(|_| ())
            .map_err(|err| format!("failed to send UI message: {err}"))
    }

    /// Inject a complete key press through the runtime/server lane.
    fn inject_key(&self, ident: &str) -> Result<(), String> {
        self.send_control(ControlMsg::InjectKey {
            ident: ident.to_string(),
            report_errors: true,
        })
    }

    /// Send a runtime control message.
    fn send_control(&self, message: ControlMsg) -> Result<(), String> {
        self.tx_ctrl
            .send(message)
            .map_err(|err| format!("failed to send runtime control: {err}"))
    }
}

/// Deterministic physical-input health for Secure Input presentation fixtures.
fn fixture_input_health(secure_input: SecureInputState, blocked: bool) -> InputHealth {
    InputHealth {
        tap_mode: TapMode::Physical,
        tap_lifecycle: TapLifecycle::Running,
        secure_input,
        secure_input_owner: (secure_input == SecureInputState::Active).then(|| SecureInputOwner {
            pid: 42,
            app_name: "Terminal".to_string(),
        }),
        blocked,
        registered_hotkeys: 3,
        physical_event_count: 12,
        physical_event_age_ms: Some(250),
        observed_at_ms: Some(1_000),
        server_pid: 7,
        ..InputHealth::default()
    }
}

/// Rows used by the tall HUD fixture.
fn tall_hud_rows() -> Result<Vec<HudRow>, String> {
    (0..22)
        .map(|index| {
            Ok(HudRow {
                chord: Chord::parse(tall_hud_chord(index))
                    .ok_or_else(|| format!("invalid tall HUD chord {index}"))?,
                desc: format!("Tall HUD command {index:02} with enough text to measure"),
                is_mode: index % 4 == 0,
                stay: false,
            })
        })
        .collect()
}

/// Deterministic chord list for the tall HUD fixture.
fn tall_hud_chord(index: usize) -> &'static str {
    const CHORDS: &[&str] = &[
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
        "s", "t", "u", "v",
    ];
    CHORDS[index % CHORDS.len()]
}

#[cfg(feature = "devtools")]
/// Attach the native eguidev runtime when requested by the hidden devtools
/// flag.
fn attach_runtime(devmcp: DevMcp, enable_runtime: bool) -> DevMcp {
    if enable_runtime {
        eguidev_runtime::attach(devmcp)
    } else {
        devmcp
    }
}

#[cfg(not(feature = "devtools"))]
/// Return the inert handle after the runtime request was validated during
/// preparation.
fn attach_runtime(devmcp: DevMcp, enable_runtime: bool) -> DevMcp {
    debug_assert!(!enable_runtime);
    devmcp
}

/// Render root-viewport readiness anchors for scripts and fixture checks.
pub fn render_app_anchors(
    devmcp: &DevMcp,
    ctx: &Context,
    runtime_health: &RuntimeHealth,
    server_bindings: &[String],
    notification_stack: &[NotificationStackAlias],
    about_panel_visible: bool,
) {
    if !devmcp.is_enabled() {
        return;
    }
    let _guard = FrameGuard::new(devmcp, ctx);
    egui::Area::new(egui::Id::unique("hotki.devtools.anchors"))
        .fixed_pos(egui::Pos2::ZERO)
        .show(ctx, |ui| {
            value_anchor(ui, "app.ready", WidgetValue::Bool(true));
            value_anchor(
                ui,
                "app.about.opened",
                WidgetValue::Bool(about_panel_visible),
            );
            value_anchor(
                ui,
                "app.server.connected",
                WidgetValue::Bool(runtime_health.server_connected()),
            );
            value_anchor(
                ui,
                "app.runtime.phase",
                WidgetValue::Text(runtime_health.phase().label().to_string()),
            );
            value_anchor(
                ui,
                "app.runtime.permissions.accessibility",
                WidgetValue::Text(
                    diagnostics::permission_label(runtime_health.permissions.accessibility)
                        .to_string(),
                ),
            );
            value_anchor(
                ui,
                "app.runtime.permissions.input_monitoring",
                WidgetValue::Text(
                    diagnostics::permission_label(runtime_health.permissions.input_monitoring)
                        .to_string(),
                ),
            );
            value_anchor(
                ui,
                "app.runtime.retry",
                WidgetValue::Text(runtime_health.retry().label().to_string()),
            );
            value_anchor(
                ui,
                "app.input.blocked",
                WidgetValue::Bool(runtime_health.input.blocked),
            );
            value_anchor(
                ui,
                "app.input.secure_input",
                WidgetValue::Text(
                    diagnostics::secure_input_label(runtime_health.input.secure_input).to_string(),
                ),
            );
            value_anchor(
                ui,
                "app.server.bindings.loaded",
                WidgetValue::Bool(!server_bindings.is_empty()),
            );
            value_anchor(
                ui,
                "app.server.bindings",
                WidgetValue::Text(server_bindings.join(",")),
            );
            render_stack_metadata(ui, notification_stack);
        });
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn fixture_catalog_round_trips_stable_names() {
        let specs = fixture_specs();
        let expected_names = HOTKI_FIXTURES
            .iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        let actual_names = specs
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(actual_names, expected_names);

        let mut seen = HashSet::new();
        for definition in HOTKI_FIXTURES {
            assert!(seen.insert(definition.name));
            assert_eq!(resolve_fixture(definition.name), Ok(definition.kind));
        }
        assert_eq!(specs.len(), seen.len());
        let error = resolve_fixture("hotki.unknown").expect_err("unknown fixture");
        assert_eq!(error.code, "unknown_fixture");
    }
}
