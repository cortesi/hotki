--!strict

-- The main window in each state, the logs, and Permissions. `edev smoke` runs
-- these pages as checks.
local gallery = require("edev/gallery")

-- One state of the main window, captured at its default size.
local function main_window(page: {
    id: string,
    title: string,
    caption: string,
    tags: { string }?,
    fixture: string,
    marker: string,
}): gallery.Page
    return {
        id = page.id,
        group = "Main window",
        title = page.title,
        caption = page.caption,
        tags = page.tags,
        fixture = page.fixture,
        marker = page.marker,
        target = { viewport = "main" },
    }
end

return gallery.pages({
    main_window({
        id = "main-ready",
        title = "Ready",
        caption = "Hotki runs and has no recent activity.",
        tags = { "empty" },
        fixture = "hotki.main.ready_empty",
        marker = "main.activity.empty",
    }),
    main_window({
        id = "main-populated",
        title = "Recent activity",
        caption = "Two notifications in recent activity, newest first.",
        fixture = "hotki.main.populated",
        marker = "main.activity.1.title",
    }),
    main_window({
        id = "main-permission-required",
        title = "Permission required",
        caption = "Hotki waits for Accessibility and Input Monitoring.",
        tags = { "error" },
        fixture = "hotki.main.permission_required",
        marker = "main.notice.title",
    }),
    main_window({
        id = "main-invalid-config",
        title = "Invalid configuration",
        caption = "Hotki rejected a configuration and keeps the previous one.",
        tags = { "error" },
        fixture = "hotki.main.invalid_config",
        marker = "main.activity.0.title",
    }),
    main_window({
        id = "main-secure-input",
        title = "Secure Input",
        caption = "Another app holds Secure Input, so physical hotkeys pause.",
        tags = { "error" },
        fixture = "hotki.main.secure_input_blocked",
        marker = "main.notice.title",
    }),
    {
        id = "logs",
        group = "Logs",
        title = "Logs",
        caption = "The diagnostic log window with two server entries.",
        fixture = "hotki.logs",
        marker = "logs.1.message",
        target = { viewport = "logs" },
        resize = false,
    },
    {
        id = "permissions-mixed",
        group = "Permissions",
        title = "One permission missing",
        caption = "Accessibility is granted and Input Monitoring is not.",
        tags = { "error" },
        fixture = "hotki.permissions.mixed",
        marker = "permissions.input_monitoring.status",
        target = { viewport = "permissions" },
        resize = false,
    },
    {
        id = "permissions-granted",
        group = "Permissions",
        title = "All permissions granted",
        caption = "Both required permissions are granted.",
        fixture = "hotki.permissions.all_granted",
        marker = "permissions.accessibility.status",
        target = { viewport = "permissions" },
        resize = false,
    },
})
