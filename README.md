# better-trayer

Lightweight Linux system tray manager written in Rust. Your everyday icons stay on the bar, and the rest go into a collapsible drawer. Works with **Polybar, i3bar, xmobar, dwm, Waybar** and other X11 or Wayland (`wlr-layer-shell`) bars.

- **Three icon states:** `visible` (on the bar), `collapsed` (in the drawer behind one chevron), `hidden` (muted). Hiding an icon never kills the app.
- **Both tray protocols:** X11 `XEmbed` (`_NET_SYSTEM_TRAY_S0`) and D-Bus `StatusNotifierItem` with `dbusmenu` context menus.
- **Customize in place:** click **Customize** at the bottom of the drawer to move apps between Bar, Drawer and Hidden, add inactive tray apps, or add custom commands.
- **Light on resources:** CPU-only, event-driven rendering. Idle CPU is about 0%, and it needs no GTK, Qt or GPU.

---

## Quick start (about 2 minutes)

### 1. Requirements

| Need | Why |
|---|---|
| Rust **1.89+** (`rustup update`) | Building the crate (edition 2024) |
| `libxkbcommon` | Linked at runtime (`xkbcommon` on Arch, `libxkbcommon0` on Debian/Ubuntu, `libxkbcommon` on Fedora) |
| A D-Bus session bus | Needed for `StatusNotifierItem` apps; without it you only get XEmbed |
| X11, **or** a Wayland compositor with `zwlr_layer_shell_v1` | Hyprland, Sway, River, Niri, KDE, Wayfire, LabWC. GNOME/Mutter is **not** supported |

### 2. Build and install

```bash
cargo build --release
install -Dm755 target/release/better-trayer ~/.local/bin/better-trayer
```

Check that `~/.local/bin` is on your `PATH`: `which better-trayer`.

### 3. Run it

```bash
better-trayer &            # start the daemon
better-trayer status       # should print: width=… visible=… collapsed=… hidden=… open=false
```

Then add `better-trayer &` to your session startup (`.xinitrc`, i3/sway `exec`, Hyprland `exec-once`, and so on). Next, set up your bar using the [Bar setup](#bar-setup) section below.

### 4. Which mode will I get? (X11)

The daemon picks a mode by itself, so you rarely need flags:

| Situation | What happens |
|---|---|
| Your bar already has a tray (Polybar `tray`, i3bar, trayer, …) | **Embedded mode** (default): better-trayer docks *one chevron icon* into your bar's tray. Click it to open the drawer. Your bar keeps hosting XEmbed icons, and SNI apps also show up in the drawer. |
| No tray is running, or you pass `--replace` | **Host mode**: better-trayer owns the tray itself, draws its own strip on the bar edge, and adopts XEmbed icons that are already running. |

At startup it waits up to about 10 s for a bar tray to appear, so start order in your session does not matter. On Wayland it always draws its own layer-shell strip.

---

## Configuration

The config file is `~/.config/better-trayer/config.toml` (or `$XDG_CONFIG_HOME/…`). It is created with defaults on first run. To apply changes, run `better-trayer reload` or `pkill -HUP better-trayer`. Changes you make in the **Customize** view are written back to this file.

```toml
[bar]
mode = "strip"          # "strip" | "button"
edge = "top"            # "top" | "bottom"
align = "right"         # "right" | "left"
monitor = "primary"     # "primary" or an output name such as "eDP-1"
height = 26             # 16–96
offset_x = 0
offset_y = 0
icon_size = 16          # 12–64
strut = false           # reserve screen space (_NET_WM_STRUT_PARTIAL)

[drawer]
grid_columns = 4        # 1–10
cell_size = 36          # 20–96
max_height = 420        # 160–1200
# font_family = "Inter"
# font_size = 12.0      # 8–24

[theme]
colors_file = "~/.local/state/thm/colors.json"   # optional JSON palette
# accent = "#3ea7d0"    # per-token overrides win over colors_file

[apps]
default_visibility = "visible"   # for apps that have no [[app]] rule

[[app]]
id = "copyq"
visibility = "collapsed"

[[app]]                          # custom launcher shown in the drawer
id = "my-tool"
name = "My Tool"
command = ["my-tool", "--tray"]
icon = "utilities-terminal"
```

- Values outside the ranges shown are clamped, not rejected.
- **App ids** are the `WM_CLASS`, SNI `Id` or binary name, lowercased, keeping only `a-z 0-9 - _ .`. To see the exact ids, run `better-trayer list`.
- Theme tokens: `bg surface border fg muted accent accent_bright on_accent green yellow red`. They are resolved in this order: `config.toml` override, then `colors_file`, then built-in default.

## Bar setup

### Polybar
**Easiest:** keep `tray` in `modules-right` and start `better-trayer`. It runs in embedded mode, so no other changes are needed.

**Own strip instead:** remove `tray`, add a spacer so Polybar reserves room, and run `better-trayer --replace`:

```ini
[module/tray-spacer]
type = custom/script
exec = better-trayer spacer --format polybar
tail = true
```

### i3bar
Embedded mode works with i3bar's tray as it is. To use the own strip instead, set `tray_output none` in `bar { … }` and run `better-trayer --replace`.

### xmobar + XMonad
```haskell
Run Com "better-trayer" ["spacer", "--format", "xmobar"] "traypad" 0
```
Or use `XMonad.Util.Hacks.trayPaddingXmobarEventHook (className =? "BetterTrayer")`.

### Waybar (Hyprland, Sway, River, Niri, KDE, …)
Remove `"tray"` from `modules-right` and launch `better-trayer`.

### Any bar: button mode
Set `mode = "button"` in `[bar]`. Then bind any clickable bar module to `better-trayer toggle`.

### picom
Every window sets `WM_CLASS = "better-trayer", "BetterTrayer"`, a proper `_NET_WM_WINDOW_TYPE` and an opacity of 1.0. Fading still makes the drawer feel slow, so exclude it:

```conf
fade-exclude            = [ "class_g = 'BetterTrayer'" ];
shadow-exclude          = [ "class_g = 'BetterTrayer'" ];
blur-background-exclude = [ "class_g = 'BetterTrayer'" ];
```

## CLI reference

| Command | Effect |
|---|---|
| `better-trayer [--replace] [--backend auto\|x11\|wayland] [--config <path>]` | Start the daemon |
| `better-trayer toggle \| open \| close` | Control the drawer |
| `better-trayer status [--format plain\|json]` | Show the current state |
| `better-trayer spacer --format polybar\|xmobar\|plain\|json` | Stream the strip width (for bar spacers) |
| `better-trayer list` | List apps as `id  visibility  running/stopped  name` |
| `better-trayer set <app-id> visible\|collapsed\|hidden` | Move an app |
| `better-trayer reload` | Re-read `config.toml` |

All subcommands except the daemon talk to the running daemon over a Unix socket.

---

## Troubleshooting

### Start with logs
Logging defaults to `warn`. To see more, run in the foreground with:

```bash
pkill better-trayer
RUST_LOG=better_trayer=debug better-trayer            # or =trace, or RUST_LOG=info
RUST_LOG=better_trayer=debug better-trayer 2>&1 | tee /tmp/bt.log
```

Useful checks:

```bash
better-trayer status --format json          # is the daemon alive and what does it think?
better-trayer list                          # app ids and states
xdotool search --class BetterTrayer          # X11: are our windows mapped?
busctl --user status org.kde.StatusNotifierWatcher   # who owns the SNI watcher
ls -l "$XDG_RUNTIME_DIR"/better-trayer.*    # socket + lock
```

### Common errors

| Error / symptom | Cause | Fix |
|---|---|---|
| `failed to connect to IPC socket …/better-trayer.sock` | The daemon is not running, or it was started with a different `XDG_RUNTIME_DIR` | Start `better-trayer`. Make sure the CLI and daemon see the same `XDG_RUNTIME_DIR`. Without it, both use `/tmp/better-trayer-<uid>/`. |
| `another better-trayer daemon is already running (lock: …)` | A second instance was started | `pkill better-trayer` first, or just use the one that is running. |
| `neither WAYLAND_DISPLAY nor DISPLAY is set` | Started from a TTY, cron, or a systemd unit without the graphical environment | Start it from your session, or run `systemctl --user import-environment DISPLAY WAYLAND_DISPLAY`. You can also force `--backend x11`. |
| `connecting to X11 display` | Wrong or missing `DISPLAY`, or no X authorization | `echo $DISPLAY`, then try `xdpyinfo`. |
| `Wayland compositor does not advertise zwlr_layer_shell_v1` | The compositor has no layer-shell (GNOME) | Use a supported compositor, or `--backend x11` under XWayland (only XEmbed apps will show). |
| `failed to parse config …/config.toml` | TOML syntax error, unknown enum value, or `invalid app key` | Fix the line named in the error. To start fresh, move the file aside and restart, and the defaults are regenerated. |
| `refusing to overwrite dangling symlink at …` | `config.toml` is a symlink (dotfiles manager) whose target is missing | Create the target file, or remove the broken link. |
| `refusing to use runtime directory … not owned by uid` / `non-directory runtime path` | `XDG_RUNTIME_DIR` points somewhere unsafe | Fix the session's `XDG_RUNTIME_DIR` (normally `/run/user/$UID`). |
| `refusing to remove non-socket file at …better-trayer.sock` | A regular file sits where the socket should be | Delete that file and restart. |
| Warning: `SNI D-Bus service unavailable; continuing with XEmbed only` | No session bus | Make sure `DBUS_SESSION_BUS_ADDRESS` is set (start the WM via `dbus-run-session` or systemd user session). |
| Only a chevron appears and no strip is drawn | Embedded mode: a bar tray already exists | This is expected. If you want the own strip, run `better-trayer --replace` and remove the bar's tray. |
| SNI apps (e.g. `blueman`, `nm-applet --indicator`) are missing | Another watcher (`snixembed`, `xembedsniproxy`, Waybar tray) owns `org.kde.StatusNotifierWatcher` | better-trayer then attaches as a host, which is fine. If the items still do not show, stop the proxy and restart the app. |
| App icon shows up twice | The app exposes both XEmbed and SNI | The SNI entry should shadow the XEmbed one. Run `better-trayer list`, and set the duplicate id to `hidden`. |
| Drawer does not close on an outside click (X11) | Warning: `XInput2 unavailable` | Install or enable the XInput extension. Escape and the chevron still close it. |
| Warning: `tray selection now owned by another client` | Another tray started with `--replace`-like behavior | Run only one tray owner. better-trayer re-acquires or re-docks by itself. |
| Drawer looks washed out or slow to open | picom fading or opacity rules | Add the picom exclusions [above](#picom). |
| Theme colors are ignored | `colors.json` is missing or invalid; look for `failed to parse theme colors JSON` / `ignoring invalid hex color` warnings | Use `#rrggbb` or `#rrggbbaa` values in a flat JSON object, or set the tokens in `[theme]`. |
| Strip overlaps other bar modules | No space reserved for it | Use the `spacer` module (Polybar/xmobar), `strut = true`, or `offset_x`. |

### Reset everything

```bash
pkill better-trayer
mv ~/.config/better-trayer/config.toml{,.bak}
rm -f ~/.local/state/better-trayer/known_apps.toml
better-trayer &
```

---

## For engineers

### Layout

```
src/
  main.rs            CLI (clap): no subcommand = daemon, otherwise IPC client
  daemon/            single-threaded tokio select loop: display, SNI, IPC, signals, timers
  platform/          backend detection + x11.rs (host/embedded) + wayland.rs (layer-shell)
  protocol/          xembed.rs (tray selection, docking, adoption), sni.rs (watcher/host), dbusmenu.rs
  ui/                contract.rs (types), layout.rs (pure geometry), render.rs (tiny-skia), input.rs
  model/             AppKey normalization, visibility, merged app list (XEmbed + SNI + configured)
  config/            config.toml, known_apps.toml, theme resolution, atomic writes
  ipc/               newline-delimited JSON over a 0600 Unix socket, single-instance flock
  icons/, discovery/ icon theme lookup / scanning installed tray-capable apps
tests/               x11_xembed.rs (Xvfb), dbus_sni.rs (isolated bus)
```

### Design decisions

- **Event-driven, single thread.** One `current_thread` tokio runtime selects over the display fd, SNI events, IPC, signals and one-shot timers. There is no frame loop or polling. Redraws happen only when state, hover, input or assets change. This keeps idle CPU near 0% and avoids locking.
- **CPU rendering (`tiny-skia` + `cosmic-text`)** instead of GTK/Qt/GL. It needs no toolkit runtime, behaves the same on X11 and Wayland, and stays small. The trade-off is that every widget is drawn by hand in `ui/render.rs`.
- **Live XEmbed children are never drawn over.** In Strip and Grid views, XEmbed icons are real child windows at integer physical coordinates. The app paints them and receives clicks directly. Customize views park those windows and draw cached raster icons instead.
- **Embedded mode by default on X11.** Taking `_NET_SYSTEM_TRAY_S0` away from a bar breaks its layout and steals other icons. Docking one chevron as a normal tray client coexists with every bar. Host mode is opt-in (`--replace`) or used as a fallback.
- **Adoption scan in host mode.** Apps dock only once, when they start. Host mode walks the window tree (budget: 8192 windows) to capture icons that are already running, so apps do not need restarting.
- **Hidden ≠ killed.** Visibility is purely presentational. No UI action terminates a process.
- **SNI watcher or host.** If nothing owns `org.kde.StatusNotifierWatcher`, better-trayer provides it. Otherwise it registers only as a host, so it never fights KDE, Waybar or snixembed.
- **Stable app identity.** `AppKey` normalizes `WM_CLASS`, SNI `Id` and binary names to one lowercase key. For anonymous XEmbed windows, the PID is resolved through `XRes` so config rules still match.
- **Safe persistence.** Config and state are written atomically (temp file, `fsync`, rename). Dangling symlinks are refused instead of overwritten. The runtime directory must be owned by the user and `0700`, and the socket is `0600`. IPC lines are capped at 64 KiB with a 5 s read timeout.
- **Config is lenient.** Out-of-range numbers are clamped so a typo never stops the tray. Invalid enums and app keys still fail loudly with the file path.

### Develop and test

```bash
cargo build
cargo clippy --all-targets          # pedantic lints are enabled in Cargo.toml
cargo test                          # unit tests + integration tests (skip if deps missing)

# X11 integration test needs Xvfb (it starts its own on :97)
cargo test --test x11_xembed

# SNI/dbusmenu integration test needs an isolated session bus
BETTER_TRAYER_TEST_DBUS=1 dbus-run-session -- cargo test --test dbus_sni
```

Run a dev build next to your real tray without touching it:

```bash
pkill better-trayer
RUST_LOG=better_trayer=debug cargo run -- --config /tmp/bt-dev.toml
cargo run -- status --format json   # in another terminal
```

To test host mode in isolation, run `Xephyr :2 -screen 1280x720 &` and then `DISPLAY=:2 cargo run -- --replace`.

### Debugging tips

- **Rendering or layout bugs:** `ui/layout.rs` is pure geometry, so reproduce the bug there with a unit test before touching `render.rs`.
- **Icons not adopted or docked:** run with `RUST_LOG=better_trayer::protocol::xembed=trace,better_trayer::platform=debug` and compare against `xwininfo -root -tree | grep -i <app>`.
- **SNI issues:** watch the bus with `dbus-monitor --session "interface='org.kde.StatusNotifierWatcher'"` and inspect an item with `busctl --user introspect <service> /StatusNotifierItem`.
- **Repaint loops or high CPU:** `RUST_LOG=better_trayer::daemon=trace` shows which event wakes the loop. Unchanged icon slots should never be re-applied.
- **IPC by hand:** `echo '{"cmd":"status"}' | socat - UNIX-CONNECT:$XDG_RUNTIME_DIR/better-trayer.sock`. The wire format is one JSON object per line, tagged by `cmd` in snake_case (see `IpcRequest` in `src/ipc/mod.rs`).
