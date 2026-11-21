-- written by headless start --hyprland: nothing animated, no wallpaper, no Xwayland, two layouts
hl.monitor({ output = "", mode = "1920x1080@60", position = "auto", scale = "@SCALE@" })
hl.config({
    misc = { force_default_wallpaper = 0, disable_hyprland_logo = true },
    animations = { enabled = false },
    input = { kb_layout = "us,de" },
})
hl.config({ debug = { enable_stdout_logs = true, disable_logs = false } })
hl.config({ xwayland = { enabled = false } })
