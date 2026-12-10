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

> **picom note:** all windows set proper `_NET_WM_WINDOW_TYPE` values (`DOCK` / `POPUP_MENU` / `TOOLTIP`) and an explicit `_NET_WM_WINDOW_OPACITY = 1.0`, so picom's `inactive-opacity` never dims the strip or popups. picom still fades popups in/out on open/close (~400 ms with `fading = true`), which makes clicks feel laggy and the drawer look washed out; every window carries `WM_CLASS = "better-trayer", "BetterTrayer"`, so exclude it in `picom.conf` (note `class_g` is the *second* string):
>
> ```conf
> fade-exclude = [ "class_g = 'BetterTrayer'" ];
> shadow-exclude = [ "class_g = 'BetterTrayer'" ];
> blur-background-exclude = [ "class_g = 'BetterTrayer'" ];
> ```
>
> The strip canvas is fully transparent outside its cells, so it will not paint over neighboring bar modules.
>
> **Bar-friendly default (embedded icon mode):** if a tray owner already exists (Polybar/i3bar tray module, trayer, ...), `better-trayer` does **not** draw its own strip. It docks a single chevron icon into that tray — exactly like `desk-buddy` or `copyq` — and pops the drawer from it. Your bar keeps hosting `XEmbed` icons (`copyq`, `ktts`, `nm-applet`, ...) with zero overlap; `StatusNotifierItem` apps (e.g. `blueman-applet`) additionally appear inside the drawer via D-Bus. If the bar restarts, the icon re-docks automatically.
>
> **Host mode** (`--replace`, or when no other tray is running): `better-trayer` owns `_NET_SYSTEM_TRAY_S0` itself, draws a strip on the bar edge, and adopts already-running `XEmbed` icons by scanning the window tree (apps only dock once, so adoption captures them without restarts). If another client steals the selection, it re-acquires instead of exiting.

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
