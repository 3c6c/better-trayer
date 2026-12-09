# better-trayer

Universal, lightweight Linux system tray replacement written in Rust. Works with **Polybar, i3bar, xmobar, Waybar, dwm**, and other X11 / Wayland (`wlr-layer-shell`) status bars.

## Features

- **Normal everyday tray strip** (`Visible` icons) + **collapsible overflow drawer** (`Collapsed` icons under one toggle chevron) + **`Hidden` mute state** (never terminates background apps).
- **Dual protocol support:** X11 `XEmbed` (`_NET_SYSTEM_TRAY_S0` with `XRes` PID identity for anonymous tray windows) + D-Bus `StatusNotifierItem` (`org.kde.StatusNotifierWatcher` / `StatusNotifierHost` + `com.canonical.dbusmenu`).
- **In-place Customize list:** Compact icon grid day-to-day; click **Customize** at the bottom to filter, move running apps between Bar / Drawer / Hidden in one click, add detected inactive tray apps, or add custom commands.
- **CPU-only event-driven renderer** (`tiny-skia` + `cosmic-text`): ~0% idle CPU, zero GTK/Qt/GPU dependencies, automatic theme sync with `~/.local/state/thm/colors.json`.

## Build & Install

```bash
cargo build --release
install -Dm755 target/release/better-trayer ~/.local/bin/better-trayer
```

## Configuration

Auto-created at `~/.config/better-trayer/config.toml` on first run (hot-reload via `better-trayer reload` or `SIGHUP`):

```toml
[bar]
mode = "strip"          # "strip" | "button"
edge = "top"            # "top" | "bottom"
align = "right"         # "right" | "left"
monitor = "primary"     # "primary" or output name (e.g. "eDP-1")
height = 26
offset_x = 0
offset_y = 0
icon_size = 16
strut = false

[drawer]
grid_columns = 4
cell_size = 36
max_height = 420

[theme]
colors_file = "~/.local/state/thm/colors.json"

[apps]
default_visibility = "visible"

[[app]]
id = "copyq"
visibility = "collapsed"

[[app]]
id = "desk-buddy"
visibility = "collapsed"

[[app]]
id = "ktts"
visibility = "collapsed"
```

## Universal Bar Setup

> **picom note:** all windows set proper `_NET_WM_WINDOW_TYPE` values (`DOCK` / `POPUP_MENU` / `TOOLTIP`) and an explicit `_NET_WM_WINDOW_OPACITY = 1.0`, so picom's `inactive-opacity` / fading rules never dim the strip or popups. The strip canvas is fully transparent outside its cells, so it will not paint over neighboring bar modules.
>
> **Live adoption:** apps only send their tray dock request once at startup, so `better-trayer` scans the running window tree for existing `XEmbed` tray icons on launch and adopts them (e.g. `ktts`, `copyq`, `nm-applet`, `desk-buddy` keep working without being restarted). If another client steals the tray selection (e.g. a restarting bar), `better-trayer` re-acquires it instead of exiting.

### Polybar (auto-resizing right spacer)
Remove `tray` from `modules-right` and add:

```ini
[module/tray-spacer]
type = custom/script
exec = better-trayer spacer --format polybar
tail = true
```

Start `better-trayer` in your session startup (or `better-trayer --replace` when migrating from an active bar tray).

### xmobar + XMonad
In `xmobar`:
```haskell
Run Com "better-trayer" ["spacer", "--format", "xmobar"] "traypad" 0
```
Or use `XMonad.Util.Hacks.trayAbovePanelEventHook` / `trayPaddingXmobarEventHook (className =? "BetterTrayer")`.

### i3bar
Disable i3bar's built-in tray (`tray_output none` in `bar { ... }`) and run `better-trayer`.

### Waybar (Wayland `wlr-layer-shell` compositors: Hyprland, Sway, River, Niri, KDE)
Remove `"tray"` from Waybar's `modules-right` and launch `better-trayer`.

### Bar-Button Mode (Any Bar, No Strip Overlay)
Set `mode = "button"` in `[bar]` and bind any bar click module to `better-trayer toggle`.

## CLI Commands

- `better-trayer [--replace] [--backend auto|x11|wayland] [--config <path>]`
- `better-trayer toggle | open | close`
- `better-trayer status [--format plain|json]`
- `better-trayer spacer --format polybar|xmobar|plain|json`
- `better-trayer list`
- `better-trayer set <app-id> visible|collapsed|hidden`
- `better-trayer reload`
