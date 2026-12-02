--!strict

-- The README screenshots: the HUD, the selector, and one notification of each
-- kind, with the embedded default style. `.edev.toml` exports each page as a
-- PNG to `assets/screenshots/`. `edev smoke` runs these pages as checks.
local gallery = require("edev/gallery")

-- One notification card of `kind`, captured in its own transparent window.
local function notification(kind: string, file: string, label: string): gallery.Page
    return {
        id = "notification-" .. file,
        group = "README",
        title = label .. " notification",
        caption = "One " .. string.lower(label) .. " notification, exported as `notify_" .. file .. ".png`.",
        tags = { "readme", "notification" },
        fixture = "hotki.notifications.single",
        params = { kind = kind },
        marker = "notification." .. kind .. ".title",
        target = { viewport = "notification." .. kind },
        resize = false,
    }
end

return gallery.pages({
    {
        id = "hud",
        group = "README",
        title = "HUD",
        caption = "The HUD of a root menu with three submenus, exported as `hud.png`.",
        tags = { "readme", "hud" },
        fixture = "hotki.hud.default",
        marker = "hud.panel",
        target = { viewport = "hud" },
        resize = false,
        check = function()
            eguidev.widget("hud.row.0.desc"):expect({ value_text = "Hotki" })
        end,
    },
    {
        id = "selector",
        group = "README",
        title = "Selector",
        caption = "The selector after the query `cal`, exported as `selector.png`.",
        tags = { "readme", "selector" },
        fixture = "hotki.selector.matches",
        marker = "selector.panel",
        target = { viewport = "selector" },
        resize = false,
        check = function()
            eguidev.widget("selector.item.0.label"):expect({ value_text = "Calendar" })
        end,
    },
    notification("success", "success", "Success"),
    notification("info", "info", "Info"),
    notification("warn", "warning", "Warning"),
    notification("error", "error", "Error"),
})
