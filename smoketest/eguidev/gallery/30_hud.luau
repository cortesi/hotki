--!strict

-- The HUD variants of the fixtures, captured at their own size. `edev smoke`
-- runs these pages as checks.
local gallery = require("edev/gallery")

return gallery.pages({
    {
        id = "hud-pressed",
        group = "HUD",
        title = "Pressed stay binding",
        caption = "A stay binding highlights its row while its key is down.",
        fixture = "hotki.hud.pressed",
        marker = "hud.row.0.desc",
        target = { viewport = "hud" },
        resize = false,
    },
    {
        id = "hud-mini",
        group = "HUD",
        title = "Mini HUD",
        caption = "The mini style shows only the title of the mode.",
        fixture = "hotki.hud.mini",
        marker = "hud.mini.title",
        target = { viewport = "hud" },
        resize = false,
    },
    {
        id = "hud-tall",
        group = "HUD",
        title = "Tall HUD",
        caption = "Twenty-two rows that fit the display without clipping.",
        fixture = "hotki.hud.tall",
        marker = "hud.row.21.desc",
        target = { viewport = "hud" },
        resize = false,
    },
})
